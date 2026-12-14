use crate::api::streaming::rtc::peer;
use crate::api::streaming::rtc::peer::FeedbackPeer as RTCPeerConnection;
use crate::api_xbox::streaming::control::channel::{
    CHAT_CHANNEL, CONTROL_CHANNEL, INPUT_CHANNEL, MESSAGE_CHANNEL,
};
use crate::api_xbox::streaming::rtc::protocol::{ChannelIds, XboxRtcProtocol};
use crate::api_xbox::streaming::rtc::{AUDIO_PAYLOAD_TYPE, STUN_SERVER};
use anyhow::{Context, Result};
use rtc::peer_connection::configuration::media_engine::{
    MIME_TYPE_H264, MIME_TYPE_OPUS, MIME_TYPE_RTX, MediaEngine,
};
use rtc::peer_connection::transport::RTCIceServer;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpHeaderExtensionCapability,
    RtpCodecKind,
};

/// Inbound header-extension URIs offered since 2a (2026-10-30). The old note
/// here — "the extension is no longer offered since the console never
/// annotates toward us at useful density" — was refuted by the chrome dumps:
/// the same console annotates Chrome's negotiated extmaps densely enough for
/// 506-1290 TWCC feedback/session. Pre-2a we negotiated NO extensions at all,
/// so annotation was structurally impossible (and extract_extmap_id's
/// unwrap_or(0) masked "never negotiated" as "id 0"). Answer ids are stored
/// per-URI in rtp.rs; never hardcoded (rtc assigns ids from registration
/// order — the old vt census hardcoding id 7 could never match).
pub(super) const TWCC_URI: &str =
    "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01";
pub(super) const ABS_SEND_TIME_URI: &str =
    "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time";
pub(super) const VIDEO_TIMING_URI: &str =
    "http://www.webrtc.org/experiments/rtp-hdrext/video-timing";

pub(super) fn create(video_fps: u32) -> Result<(RTCPeerConnection, XboxRtcProtocol)> {
    let mut media_engine = MediaEngine::default();
    register_vita_codecs(&mut media_engine, video_fps).context("failed to register Vita codecs")?;

    let (peer_connection, ids) = peer::create(
        media_engine,
        vec![RTCIceServer {
            urls: vec![format!("stun:{STUN_SERVER}")],
            username: String::new(),
            credential: String::new(),
        }],
        &[
            CHAT_CHANNEL,
            CONTROL_CHANNEL,
            INPUT_CHANNEL,
            MESSAGE_CHANNEL,
        ],
    )?;

    // `ids[0]` (chat) is created for protocol compatibility with the remote peer, but its id
    // is never needed locally.
    let channel_ids = ChannelIds {
        control: ids[1],
        input: ids[2],
        message: ids[3],
    };

    Ok((
        peer_connection,
        XboxRtcProtocol::new(channel_ids, video_fps),
    ))
}

fn register_vita_codecs(media_engine: &mut MediaEngine, video_fps: u32) -> Result<()> {
    // Offer: H264 video + Opus audio; feedback = goog-remb, ccm fir, generic
    // nack + nack pli, transport-cc; one RTX pair (2a + S5a, 2026-10-31).
    // ARCHAEOLOGY (git -S + upstream, 2026-10-31): 03872f5's original note
    // said RTX/FEC/profiles/extensions proved INERT on the drift line; the
    // REGRESSIVE items were #21 (annotation gating — refuted by 2a) and #35
    // (browser-shape SDP mirror = cc35824: drop b=AS + mirror Chrome's
    // extmaps; upstream issue now 404s). Our 690f0c7 rewording had collapsed
    // that distinction. S5a adds nack+rtx ONLY: b=AS stays, single profile
    // stays, no FEC, no extra extension mirrors.
    // 2a also re-adds header extensions: the previous "No header extensions"
    // rationale rested on "the console never annotates toward us", which the
    // chrome dumps refute (same console, dense annotation once negotiated),
    // and on "#21 annotation gating" experiments made before any extension
    // was ever negotiated here. The absences had measurable cost: vt census
    // dead (vt_exit_count=0 every gate session), abs-send-time unparsed
    // (2b blocked), twcc annotation impossible (2c blocked).

    media_engine.register_codec(
        RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48_000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1;stereo=1".to_owned(),
                rtcp_feedback: vec![],
            },
            payload_type: AUDIO_PAYLOAD_TYPE,
        },
        RtpCodecKind::Audio,
    )?;

    // 2026-12-14: High profile offered FIRST (PT 100 + RTX 101), Main second.
    // The Xbox One refuses High (answers Main on 102 -- unchanged for it);
    // a server that encodes High (Series X|S, xCloud: unverified) can pick
    // it for ~10 % fewer bits at equal quality. The answer SDP
    // (last-answer.sdp) shows what won: 64.. = High, 4d.. = Main.
    for (payload_type, profile_level_id, rtx_payload_type) in [
        (HIGH_PT, high_profile_level_id(video_fps), HIGH_RTX_PT),
        (MAIN_PT, main_profile_level_id(video_fps), MAIN_RTX_PT),
    ] {
        media_engine.register_codec(
            RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90_000,
                    channels: 0,
                    sdp_fmtp_line: format!(
                        "level-asymmetry-allowed=0;packetization-mode=1;profile-level-id={profile_level_id}"
                    ),
                    rtcp_feedback: video_rtcp_feedback(),
                },
                payload_type,
            },
            RtpCodecKind::Video,
        )?;
        // RTX pair (S5a, 2026-10-31: PT 112 + apt=102 hardware-proved on
        // 0.2.5); the answer's apt map is parsed, never assumed.
        media_engine.register_codec(
            RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: MIME_TYPE_RTX.to_owned(),
                    clock_rate: 90_000,
                    channels: 0,
                    sdp_fmtp_line: format!("apt={payload_type}"),
                    rtcp_feedback: vec![],
                },
                payload_type: rtx_payload_type,
            },
            RtpCodecKind::Video,
        )?;
    }

    // 2a: inbound header extensions. Ids come back in the ANSWER and are
    // stored per-URI in worker.rs exchange_sdp — never hardcoded.
    for uri in [TWCC_URI, ABS_SEND_TIME_URI, VIDEO_TIMING_URI] {
        media_engine.register_header_extension(
            RTCRtpHeaderExtensionCapability { uri: uri.to_owned() },
            RtpCodecKind::Video,
            None,
        )?;
    }

    Ok(())
}

/// Video payload types (stable: transport.rs tags these for TWCC stamps).
pub(crate) const HIGH_PT: u8 = 100;
pub(crate) const HIGH_RTX_PT: u8 = 101;
pub(crate) const MAIN_PT: u8 = 102;
pub(crate) const MAIN_RTX_PT: u8 = 112;

fn video_rtcp_feedback() -> Vec<RTCPFeedback> {
    vec![
        RTCPFeedback { typ: "goog-remb".to_owned(), parameter: "".to_owned() },
        RTCPFeedback { typ: "ccm".to_owned(), parameter: "fir".to_owned() },
        RTCPFeedback { typ: "nack".to_owned(), parameter: "".to_owned() },
        RTCPFeedback { typ: "nack".to_owned(), parameter: "pli".to_owned() },
        RTCPFeedback { typ: "transport-cc".to_owned(), parameter: "".to_owned() },
    ]
}

/// High profile (profile_idc 100, no constraint flags), level 3.1 / 3.2.
fn high_profile_level_id(video_fps: u32) -> &'static str {
    if video_fps > 30 { "640020" } else { "64001f" }
}

/// Main profile, level 3.1 (30 fps) or 3.2 (60 fps). The Baseline option was
/// removed 2026-12-14: Main is always accepted by the console and compresses
/// ~10-15 % better.
fn main_profile_level_id(video_fps: u32) -> &'static str {
    if video_fps > 30 { "4de020" } else { "4de01f" }
}

#[cfg(test)]
mod tests {
    use super::{high_profile_level_id, main_profile_level_id};

    #[test]
    fn selects_profile_level_id() {
        assert_eq!(main_profile_level_id(30), "4de01f");
        assert_eq!(main_profile_level_id(60), "4de020");
        assert_eq!(high_profile_level_id(30), "64001f");
        assert_eq!(high_profile_level_id(60), "640020");
    }

    #[test]
    fn s5a_registers_nack_and_rtx_without_error() {
        use super::register_vita_codecs;
        use rtc::peer_connection::configuration::media_engine::MediaEngine;

        // This rtc build exposes no public codec introspection
        // (get_codecs_by_kind is private), so host-side we prove the
        // registration path ACCEPTS the S5a additions (video/rtx mime,
        // PT 112, generic-nack feedback entry). Offer/answer CONTENT is
        // verified from the device's last-offer/answer.sdp after flash
        // (the 2a handshake method): a=rtcp-fb:102 nack,
        // a=rtpmap:112 video/rtx, a=fmtp:112 apt=102 + console echo.
        let mut engine = MediaEngine::default();
        register_vita_codecs(&mut engine, 60).unwrap();
    }
}
