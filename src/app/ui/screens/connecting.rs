use crate::app::AppState;
use crate::app::ui::header::show_header_row;
use crate::app::ui::theme::Theme;
use crate::i18n::{I18n, arg_string};
use crate::{App, InputCommand, StreamKind};
use anyhow::Result;
use fluent_bundle::FluentArgs;

pub(crate) fn show(ctx: &egui::Context, app: &App) {
    let theme = Theme::dark();
    let i18n = I18n::new(app.settings.locale);
    let mut frame = egui::Frame::central_panel(&ctx.style());
    frame.fill = theme.background;
    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        show_header_row(ui, app, theme, &i18n, None);
        ui.separator();
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            ui.spinner();
            match &app.state {
                AppState::StartingStream { target, .. } => {
                    ui.colored_label(theme.text, field(&i18n, "connecting-target", &target.label));
                    ui.colored_label(theme.text, i18n.text("connecting-session-preparing"));
                    ui.colored_label(
                        theme.text,
                        field(&i18n, "connecting-starting", &target.label),
                    );
                }
                AppState::Connecting { session, .. } => {
                    let wait_seconds = session.wait_estimate.map(|(total, fetched_at)| {
                        total.saturating_sub(fetched_at.elapsed().as_secs())
                    });
                    ui.colored_label(
                        theme.text,
                        field(&i18n, "connecting-target", &session.label),
                    );
                    ui.colored_label(
                        theme.text,
                        field(&i18n, "connecting-session", &session.stream.session_id),
                    );
                    let status = crate::app::describe_stream_state(
                        &i18n,
                        session.stream.state,
                        wait_seconds,
                    );
                    ui.colored_label(theme.text, field(&i18n, "connecting-status", &status));
                }
                _ => {}
            }
            ui.add_space(16.0);
            controls_banner(ui, app, theme, &i18n);
            ui.add_space(12.0);
            ui.colored_label(theme.text, i18n.text("connecting-cancel"));
        });
    });
}

/// Big "how to control the stream" banner shown while the session starts
/// (0.5.47): the combo that opens the quick menu right now, what the PS
/// button does (captured or native), and that SELECT alone goes to the game.
/// Drawn here because in-stream hints are not visible once the decoder
/// presents frames directly.
fn controls_banner(ui: &mut egui::Ui, app: &App, theme: Theme, i18n: &I18n) {
    let combo = app.settings.menu_combo();
    egui::Frame::NONE
        .fill(egui::Color32::from_rgb(0x1c, 0x1f, 0x24))
        .stroke(egui::Stroke::new(2.0_f32, theme.accent))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(20, 12))
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(i18n.text_with(
                        "banner-menu-combo",
                        crate::app::ui::widgets::menu_combo_args(combo),
                    ))
                    .size(26.0)
                    .strong()
                    .color(theme.text_bright),
                );
                ui.add_space(6.0);
                let ps_key = if app.settings.ps_button_capture {
                    "banner-ps-captured"
                } else {
                    "banner-ps-native"
                };
                ui.label(
                    egui::RichText::new(i18n.text(ps_key))
                        .size(17.0)
                        .color(theme.text_bright),
                );
                ui.label(
                    egui::RichText::new(i18n.text("banner-select-game"))
                        .size(15.0)
                        .color(theme.text),
                );
            });
        });
}

fn field(i18n: &I18n, key: &'static str, value: &str) -> String {
    let mut args = FluentArgs::new();
    args.set("value", arg_string(value));
    i18n.text_with(key, args)
}

impl App {
    pub(crate) async fn handle_connecting_input(&mut self, command: InputCommand) -> Result<()> {
        match command {
            InputCommand::Back => {
                let state =
                    std::mem::replace(&mut self.state, AppState::ModeSelect { selected: 0 });
                match state {
                    AppState::StartingStream { target, job } => {
                        if let Some(job) = job {
                            job.abort();
                        }
                        self.set_state(return_screen(target.kind, target.return_selected));
                    }
                    AppState::Connecting { session, .. } => {
                        let return_to = return_screen(session.kind, session.return_selected);
                        let session_id = session.stream.session_id.clone();
                        eprintln!("Cancelling connecting session {session_id}...");
                        match session.stream.stop().await {
                            Ok(response) => {
                                eprintln!("Cancelled session {session_id}: {response}");
                            }
                            Err(error) => {
                                eprintln!("Failed to cancel session {session_id}: {error:#}");
                            }
                        }
                        self.set_state(return_to);
                    }
                    state => self.state = state,
                }
            }
            InputCommand::MoveUp
            | InputCommand::MoveDown
            | InputCommand::MoveLeft
            | InputCommand::MoveRight
            | InputCommand::Confirm => {}
        }

        Ok(())
    }
}

fn return_screen(kind: StreamKind, selected: usize) -> AppState {
    match kind {
        StreamKind::Cloud => AppState::TitleList { selected },
        StreamKind::Home => AppState::ConsoleList { selected },
    }
}
