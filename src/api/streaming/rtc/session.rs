use crate::api::streaming::rtc::media::{AudioReceiver, VideoReceiver};
use crate::api::streaming::rtc::transport::RtcTransport;
use crate::streaming::input::{GamepadFrame, PointerEvent};
use crate::streaming::video::{DecoderConfig, DirectVideoOutput};
use anyhow::{Context, Result};
use crate::api::streaming::rtc::peer::FeedbackPeer as RTCPeerConnection;
use rtc::peer_connection::event::{RTCDataChannelEvent, RTCPeerConnectionEvent, RTCTrackEvent};
use rtc::peer_connection::message::RTCMessage;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::state::RTCPeerConnectionState;
use rtc::peer_connection::transport::RTCIceCandidateInit;
use rtc::rtp_transceiver::rtp_sender::RtpCodecKind;
use rtc::sansio::Protocol;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// 0.5.23: set while the picture is frozen waiting for an IDR; the next
/// keyframe request skips the storm cooldown (pipeline::keyframe).
pub(crate) static KEYFRAME_URGENT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// 0.5.25: when the last IDR arrived (set by the video RTP stream).
pub(crate) static LAST_IDR_AT: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
/// 0.5.25: requests younger than this after an IDR are held (the console
/// answers them ~1.08 s late); see pipeline::keyframe.
pub(crate) const KEYFRAME_AFTER_IDR_HOLDOFF_MS: u128 =
    crate::pipeline::keyframe::AFTER_IDR_HOLDOFF_MS;

pub(crate) fn last_idr_age_ms() -> Option<u128> {
    LAST_IDR_AT
        .lock()
        .ok()
        .and_then(|at| *at)
        .map(|at| at.elapsed().as_millis())
}
const INITIAL_VIDEO_GRACE: Duration = Duration::from_millis(500);
const INITIAL_VIDEO_KEYFRAME_INTERVAL: Duration = Duration::from_millis(500);

pub(crate) struct RtcSessionConfig {
    pub stun_server: &'static str,
    pub route_probe: &'static str,
    pub audio_sample_rate: u32,
    pub audio_payload_type: u8,
    pub decoder: DecoderConfig,
}

/// Provider-specific hooks invoked by the reusable RTC session.
pub(crate) trait RtcSessionBackend {
    fn handle_channel_open(
        &mut self,
        peer: &mut RTCPeerConnection,
        channel_id: rtc::data_channel::RTCDataChannelId,
    );
    fn handle_channel_message(
        &mut self,
        peer: &mut RTCPeerConnection,
        channel_id: rtc::data_channel::RTCDataChannelId,
        data: &[u8],
    );
    /// `force` bypasses the provider's send-rate floor (pulse press/release
    /// edges must reach the wire, a throttled frame is dropped, not queued).
    fn send_gamepad_frame(
        &mut self,
        peer: &mut RTCPeerConnection,
        frame: GamepadFrame,
        force: bool,
    ) -> bool;
    fn send_pointer_event(&mut self, peer: &mut RTCPeerConnection, event: PointerEvent);
    /// Provider hook to force a console-side stream/encoder reconfiguration.
    fn server_video_size(&self) -> Option<(u32, u32)>;
    /// Optional provider-specific HUD suffix (handshake/input state etc.).
    fn debug_state(&self) -> String {
        String::new()
    }
}

pub(crate) struct RtcSession<B: RtcSessionBackend> {
    pub(crate) peer: RTCPeerConnection,
    pub(crate) transport: RtcTransport,
    pub(crate) backend: B,
    pub connection_state: RTCPeerConnectionState,
    pub(crate) video: VideoReceiver,
    pub(crate) audio: AudioReceiver,
    keyframe_gate: crate::pipeline::keyframe::KeyframeGate,
    initial_video_watchdog_started_at: Option<Instant>,
    last_initial_video_keyframe_request: Option<Instant>,
    pub status: String,
}

impl<B: RtcSessionBackend> RtcSession<B> {
    pub async fn new(
        mut peer: RTCPeerConnection,
        backend: B,
        config: RtcSessionConfig,
        direct_output: Arc<DirectVideoOutput>,
    ) -> Result<Self> {
        let transport =
            RtcTransport::bind(&mut peer, config.stun_server, config.route_probe).await?;
        let mut video = VideoReceiver::new(config.decoder, direct_output)?;
        // Fresh session: clear the per-session metrics and the slip anchor so the first
        // CSV rows cannot report the previous session's values.
        crate::streaming::video::metrics::reset_session_metrics();
        // Initialize the RAM-buffered metrics CSV log for this session.
        // It outlives the session so the flush at end sees all rows.
        crate::streaming::video::metrics::init_csv_log();
        // Perf-plan stage 0 probe: log the clocks the app is really running
        // at while streaming (the 444 MHz profile is currently compiled out).
        #[cfg(target_os = "vita")]
        unsafe {
            eprintln!(
                "clocks at session start: arm={} bus={} gpu={} gpu_xbar={} wireless={}",
                vitasdk_sys::scePowerGetArmClockFrequency(),
                vitasdk_sys::scePowerGetBusClockFrequency(),
                vitasdk_sys::scePowerGetGpuClockFrequency(),
                vitasdk_sys::scePowerGetGpuXbarClockFrequency(),
                vitasdk_sys::scePowerGetUsingWireless(),
            );
        }
        video.reset_lag_anchor();

        Ok(Self {
            peer,
            transport,
            backend,
            connection_state: RTCPeerConnectionState::New,
            video,
            audio: AudioReceiver::new(config.audio_sample_rate, config.audio_payload_type),
            keyframe_gate: crate::pipeline::keyframe::KeyframeGate::new(
                crate::pipeline::keyframe::HOLDOFF_AT_START.load(Ordering::Relaxed),
            ),
            initial_video_watchdog_started_at: None,
            last_initial_video_keyframe_request: None,
            status: "Negotiating WebRTC connection".to_owned(),
        })
    }

    pub fn create_offer(&mut self) -> Result<RTCSessionDescription> {
        let offer = self
            .peer
            .create_offer(None)
            .context("failed to create rtc offer")?;
        self.peer
            .set_local_description(offer.clone())
            .context("failed to set local rtc description")?;
        Ok(offer)
    }

    pub fn set_remote_answer(&mut self, sdp: impl Into<String>) -> Result<()> {
        let answer = RTCSessionDescription::answer(sdp.into());
        self.peer
            .set_remote_description(answer?)
            .context("failed to set remote rtc answer")
    }

    pub fn close(&mut self) -> Result<()> {
        self.peer
            .close()
            .context("failed to close rtc peer connection")
    }

    pub fn add_remote_candidate(&mut self, candidate: RTCIceCandidateInit) -> Result<()> {
        self.peer
            .add_remote_candidate(candidate)
            .context("failed to add remote ICE candidate")
    }

    pub async fn pump(&mut self) -> Result<Vec<RTCIceCandidateInit>> {
        self.transport.flush(&mut self.peer).await;
        self.transport.receive(&mut self.peer);
        let gathered_candidates = self.handle_peer_events();
        let mut keyframe_requested = self.handle_peer_messages();
        self.video.drain_decoder(&mut keyframe_requested);

        let now = Instant::now();
        // rtc-rs is sans-I/O, so its expired internal timer must be advanced by our pump.
        if let Some(deadline) = self.peer.poll_timeout()
            && now >= deadline
        {
            let _ = self.peer.handle_timeout(now);
        }
        if self.initial_video_keyframe_due(now) {
            eprintln!("No initial video RTP after WebRTC connected; requesting a keyframe");
            keyframe_requested = true;
        }
        // 0.5.16: a decoder drain waits for an IDR (see streaming::video::drain).
        if crate::streaming::video::drain::DRAIN_KEYFRAME_REQUEST.swap(false, Ordering::Relaxed) {
            keyframe_requested = true;
            // 0.5.28: a pending drain is latency on screen; its re-asks (every
            // 300 ms) skip the 2 s storm cooldown like a freeze's do.
            KEYFRAME_URGENT.store(true, Ordering::Relaxed);
        }
        self.request_keyframe(keyframe_requested, now);
        // REMB-only feedback experiment: RTCP stays otherwise silent (no RR/SR),
        // but browsers continuously refresh the console's bandwidth estimate and
        // stay smooth; every prior REMB test was confounded by NACK/loss loops.
        self.video.send_twcc(&mut self.peer, now);
        self.video.send_rr(&mut self.peer, now);
        self.video.send_nack(&mut self.peer, now);
        if let Some(status) = self.video.status(now) {
            let debug_state = self.backend.debug_state();
            self.status = if let Some((width, height)) = self.backend.server_video_size() {
                format!("srv:{width}x{height} {status} {debug_state}")
            } else {
                format!("srv:? {status} {debug_state}")
            };
            eprintln!("{}", self.status);
        }

        Ok(gathered_candidates)
    }

    fn initial_video_keyframe_due(&mut self, now: Instant) -> bool {
        if self.video.received_packet {
            self.initial_video_watchdog_started_at = None;
            self.last_initial_video_keyframe_request = None;
            return false;
        }
        if self.connection_state != RTCPeerConnectionState::Connected {
            self.initial_video_watchdog_started_at = None;
            self.last_initial_video_keyframe_request = None;
            return false;
        }

        let connected_at = *self.initial_video_watchdog_started_at.get_or_insert(now);
        if now.duration_since(connected_at) < INITIAL_VIDEO_GRACE {
            return false;
        }
        if self
            .last_initial_video_keyframe_request
            .is_some_and(|requested_at| {
                now.duration_since(requested_at) < INITIAL_VIDEO_KEYFRAME_INTERVAL
            })
        {
            return false;
        }

        self.last_initial_video_keyframe_request = Some(now);
        true
    }

    fn handle_peer_events(&mut self) -> Vec<RTCIceCandidateInit> {
        let mut gathered_candidates = Vec::new();
        while let Some(event) = self.peer.poll_event() {
            match event {
                RTCPeerConnectionEvent::OnConnectionStateChangeEvent(state) => {
                    self.connection_state = state;
                    self.status = format!("WebRTC connection: {state:?}");
                }
                RTCPeerConnectionEvent::OnIceCandidateEvent(ice_event) => {
                    if let Ok(candidate) = ice_event.candidate.to_json() {
                        gathered_candidates.push(candidate);
                    }
                }
                RTCPeerConnectionEvent::OnIceCandidateErrorEvent(error) => {
                    eprintln!(
                        "ICE candidate error from {} ({}:{}): {} {}",
                        error.url, error.address, error.port, error.error_code, error.error_text
                    );
                }
                RTCPeerConnectionEvent::OnTrack(RTCTrackEvent::OnOpen(init)) => {
                    let track_kind = self
                        .peer
                        .rtp_receiver(init.receiver_id)
                        .map(|receiver| receiver.track().kind());
                    match track_kind {
                        Some(RtpCodecKind::Video) => {
                            self.video.open(init.track_id, init.receiver_id, init.ssrc);
                            self.status = "Receiving video track".to_owned();
                        }
                        Some(RtpCodecKind::Audio) => {
                            self.audio.open(init.track_id);
                            self.status = "Receiving audio track".to_owned();
                        }
                        _ => {}
                    }
                }
                RTCPeerConnectionEvent::OnDataChannel(RTCDataChannelEvent::OnOpen(channel_id)) => {
                    self.backend.handle_channel_open(&mut self.peer, channel_id);
                }
                _ => {}
            }
        }
        gathered_candidates
    }

    fn handle_peer_messages(&mut self) -> bool {
        let mut keyframe_requested = false;
        while let Some(message) = self.peer.poll_read() {
            match message {
                RTCMessage::RtpPacket(track_id, packet) => {
                    if self.video.handles(&track_id) {
                        self.video.receive(&mut self.peer, packet, &mut keyframe_requested);
                    } else if self.audio.handles(&track_id) {
                        self.audio.receive(packet);
                    }
                }
                RTCMessage::DataChannelMessage(channel_id, data_message) => {
                    self.backend.handle_channel_message(
                        &mut self.peer,
                        channel_id,
                        &data_message.data,
                    );
                }
                _ => {}
            }
        }
        keyframe_requested
    }

    fn request_keyframe(&mut self, requested: bool, now: Instant) {
        use crate::pipeline::keyframe::Verdict;
        use crate::streaming::video::metrics::METRICS;
        let urgent = KEYFRAME_URGENT.swap(false, Ordering::Relaxed);
        match self.keyframe_gate.poll(now, requested, urgent, last_idr_age_ms()) {
            Verdict::Held {
                newly: true,
                idr_age_ms,
            } => crate::streaming::video::drain::note(|| {
                format!("kf request held: last idr {idr_age_ms}ms ago")
            }),
            Verdict::Send { urgent_in_storm } => {
                if urgent_in_storm {
                    METRICS.kf_urgent.fetch_add(1, Ordering::Relaxed);
                }
                // Perf-plan stage 0 probe: keyframe requests actually sent.
                METRICS.kf_req.fetch_add(1, Ordering::Relaxed);
                // Only the RTCP PLI (0.5.10): the control channel's
                // `videoKeyframeRequested` sent alongside got some requests
                // answered twice (1.3-1.4 IDRs per request).
                self.video.request_keyframe(&mut self.peer);
            }
            _ => {}
        }
        if let Some(answer_ms) = self.keyframe_gate.take_learned() {
            crate::streaming::video::drain::note(|| {
                format!("kf holdoff learned: early request answered {answer_ms}ms late")
            });
        }
    }
}
