//! Service-neutral input state produced by the Vita UI.
//!
//! Each streaming backend is responsible for translating these values to its
//! own wire protocol.

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GamepadFrame {
    pub gamepad_index: u8,
    pub nexus: f32,
    pub menu: f32,
    pub view: f32,
    pub a: f32,
    pub b: f32,
    pub x: f32,
    pub y: f32,
    pub dpad_up: f32,
    pub dpad_down: f32,
    pub dpad_left: f32,
    pub dpad_right: f32,
    pub left_shoulder: f32,
    pub right_shoulder: f32,
    pub left_thumb: f32,
    pub right_thumb: f32,
    pub left_thumb_x_axis: f32,
    pub left_thumb_y_axis: f32,
    pub right_thumb_x_axis: f32,
    pub right_thumb_y_axis: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
}

impl GamepadFrame {
    /// True when no button is pressed and every axis is inside a small
    /// deadzone. Used to re-arm input after the pause menu closes: the resume
    /// button is still held, so input stays blocked until the pad is neutral.
    pub fn is_neutral(&self) -> bool {
        let buttons = [
            self.nexus,
            self.menu,
            self.view,
            self.a,
            self.b,
            self.x,
            self.y,
            self.dpad_up,
            self.dpad_down,
            self.dpad_left,
            self.dpad_right,
            self.left_shoulder,
            self.right_shoulder,
            self.left_thumb,
            self.right_thumb,
            self.left_trigger,
            self.right_trigger,
        ];
        buttons.iter().all(|v| *v == 0.0)
            && self.left_thumb_x_axis.abs() < 0.05
            && self.left_thumb_y_axis.abs() < 0.05
            && self.right_thumb_x_axis.abs() < 0.05
            && self.right_thumb_y_axis.abs() < 0.05
    }
}

/// SELECT + START quick-menu combo (0.5.47), applied to every sample that is
/// about to be sent to the console. SELECT alone is never touched, however
/// long it is held. When SELECT (View) and START (Menu) are down together the
/// combo fires (returns `true`) and both are withheld from that sample and
/// every following one until both are released (`latched`), so START never
/// reaches the game when SELECT was pressed first.
///
/// `enabled` = SELECT + START is the active combo. A latch set by another
/// combo (SELECT + PS) withholds the same way.
pub fn apply_menu_combo(frame: &mut GamepadFrame, enabled: bool, latched: &mut bool) -> bool {
    let select = frame.view > 0.0;
    let start = frame.menu > 0.0;
    if *latched {
        if !select && !start {
            *latched = false;
        } else {
            frame.view = 0.0;
            frame.menu = 0.0;
            return false;
        }
    }
    if enabled && select && start {
        *latched = true;
        frame.view = 0.0;
        frame.menu = 0.0;
        return true;
    }
    false
}

#[cfg(test)]
mod menu_combo_tests {
    use super::*;

    fn frame(view: bool, menu: bool) -> GamepadFrame {
        GamepadFrame {
            view: f32::from(view),
            menu: f32::from(menu),
            a: 1.0,
            ..Default::default()
        }
    }

    #[test]
    fn select_alone_always_reaches_the_game() {
        let mut latched = false;
        for _ in 0..10_000 {
            let mut f = frame(true, false);
            assert!(!apply_menu_combo(&mut f, true, &mut latched));
            assert_eq!(f.view, 1.0, "a long SELECT hold stays View");
        }
        assert!(!latched);
    }

    #[test]
    fn start_alone_reaches_the_game() {
        let mut latched = false;
        let mut f = frame(false, true);
        assert!(!apply_menu_combo(&mut f, true, &mut latched));
        assert_eq!(f.menu, 1.0);
    }

    #[test]
    fn select_then_start_fires_once_and_withholds_until_release() {
        let mut latched = false;
        let mut f = frame(true, false);
        assert!(!apply_menu_combo(&mut f, true, &mut latched));
        assert_eq!(f.view, 1.0);

        let mut f = frame(true, true);
        assert!(apply_menu_combo(&mut f, true, &mut latched), "fires on the START edge");
        assert_eq!((f.view, f.menu), (0.0, 0.0), "START never reaches the game");
        assert_eq!(f.a, 1.0, "other buttons untouched");

        for held in [(true, true), (false, true), (true, false)] {
            let mut f = frame(held.0, held.1);
            assert!(!apply_menu_combo(&mut f, true, &mut latched), "fires once per press");
            assert_eq!((f.view, f.menu), (0.0, 0.0), "withheld while either is held");
        }

        let mut f = frame(false, false);
        assert!(!apply_menu_combo(&mut f, true, &mut latched));
        assert!(!latched, "released -> re-armed");

        let mut f = frame(true, false);
        apply_menu_combo(&mut f, true, &mut latched);
        assert_eq!(f.view, 1.0, "SELECT works again after the combo");
    }

    #[test]
    fn disabled_combo_passes_both_buttons() {
        let mut latched = false;
        let mut f = frame(true, true);
        assert!(!apply_menu_combo(&mut f, false, &mut latched));
        assert_eq!((f.view, f.menu), (1.0, 1.0));
    }

    #[test]
    fn external_latch_withholds_select() {
        // SELECT + PS fired elsewhere and set the latch.
        let mut latched = true;
        let mut f = frame(true, false);
        assert!(!apply_menu_combo(&mut f, false, &mut latched));
        assert_eq!(f.view, 0.0);
    }
}

#[derive(Debug, Clone, Default)]
pub struct PointerEvent {
    pub contact_major: u16,
    pub contact_minor: u16,
    pub pressure: u8,
    pub twist: u16,
    pub x: u32,
    pub y: u32,
    pub event_type: u8,
}
