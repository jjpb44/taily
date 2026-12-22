//! Winit keyboard/mouse events -> `taily_core::input::InputEvent`.
//!
//! # Keymap limitation
//!
//! Keys are mapped from `winit::keyboard::KeyCode` (physical key, layout
//! independent) to X11 keycodes using the standard evdev+8 Xorg keymap for
//! the common key set (letters, digits, punctuation, modifiers, arrows,
//! navigation, F1-F12, numpad). Produce text with `InputEvent::Text` for
//! layout-correct characters; `InputEvent::Key` is for physical/raw keys.
//! Exotic keys (media keys, Intl* variants, F13+) are unmapped and skipped.
//! An xkbcommon-backed mapper is the phase-2 upgrade.

use taily_core::input::InputEvent;
#[cfg(feature = "gui")]
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta};
#[cfg(feature = "gui")]
use winit::keyboard::{KeyCode, PhysicalKey};

/// Map a physical key to an X11 keycode (evdev keycode + 8), or `None` when
/// unmapped.
#[cfg(feature = "gui")]
pub fn map_keycode(code: KeyCode) -> Option<u32> {
    let kc = match code {
        // Row: Escape, digits, punctuation, backspace, tab
        KeyCode::Escape => 9,
        KeyCode::Digit1 => 10,
        KeyCode::Digit2 => 11,
        KeyCode::Digit3 => 12,
        KeyCode::Digit4 => 13,
        KeyCode::Digit5 => 14,
        KeyCode::Digit6 => 15,
        KeyCode::Digit7 => 16,
        KeyCode::Digit8 => 17,
        KeyCode::Digit9 => 18,
        KeyCode::Digit0 => 19,
        KeyCode::Minus => 20,
        KeyCode::Equal => 21,
        KeyCode::Backspace => 22,
        KeyCode::Tab => 23,
        // QWERTY row
        KeyCode::KeyQ => 24,
        KeyCode::KeyW => 25,
        KeyCode::KeyE => 26,
        KeyCode::KeyR => 27,
        KeyCode::KeyT => 28,
        KeyCode::KeyY => 29,
        KeyCode::KeyU => 30,
        KeyCode::KeyI => 31,
        KeyCode::KeyO => 32,
        KeyCode::KeyP => 33,
        KeyCode::BracketLeft => 34,
        KeyCode::BracketRight => 35,
        KeyCode::Enter => 36,
        KeyCode::ControlLeft => 37,
        // Home row
        KeyCode::KeyA => 38,
        KeyCode::KeyS => 39,
        KeyCode::KeyD => 40,
        KeyCode::KeyF => 41,
        KeyCode::KeyG => 42,
        KeyCode::KeyH => 43,
        KeyCode::KeyJ => 44,
        KeyCode::KeyK => 45,
        KeyCode::KeyL => 46,
        KeyCode::Semicolon => 47,
        KeyCode::Quote => 48,
        KeyCode::Backquote => 49,
        KeyCode::ShiftLeft => 50,
        KeyCode::Backslash => 51,
        // Bottom row
        KeyCode::KeyZ => 52,
        KeyCode::KeyX => 53,
        KeyCode::KeyC => 54,
        KeyCode::KeyV => 55,
        KeyCode::KeyB => 56,
        KeyCode::KeyN => 57,
        KeyCode::KeyM => 58,
        KeyCode::Comma => 59,
        KeyCode::Period => 60,
        KeyCode::Slash => 61,
        KeyCode::ShiftRight => 62,
        KeyCode::NumpadMultiply => 63,
        KeyCode::AltLeft => 64,
        KeyCode::Space => 65,
        KeyCode::CapsLock => 66,
        // Function keys
        KeyCode::F1 => 67,
        KeyCode::F2 => 68,
        KeyCode::F3 => 69,
        KeyCode::F4 => 70,
        KeyCode::F5 => 71,
        KeyCode::F6 => 72,
        KeyCode::F7 => 73,
        KeyCode::F8 => 74,
        KeyCode::F9 => 75,
        KeyCode::F10 => 76,
        KeyCode::F11 => 95,
        KeyCode::F12 => 96,
        // Numpad
        KeyCode::NumLock => 77,
        KeyCode::Numpad7 => 79,
        KeyCode::Numpad8 => 80,
        KeyCode::Numpad9 => 81,
        KeyCode::NumpadSubtract => 82,
        KeyCode::Numpad4 => 83,
        KeyCode::Numpad5 => 84,
        KeyCode::Numpad6 => 85,
        KeyCode::NumpadAdd => 86,
        KeyCode::Numpad1 => 87,
        KeyCode::Numpad2 => 88,
        KeyCode::Numpad3 => 89,
        KeyCode::Numpad0 => 90,
        KeyCode::NumpadDecimal => 91,
        KeyCode::NumpadEnter => 104,
        KeyCode::ControlRight => 105,
        KeyCode::NumpadDivide => 106,
        KeyCode::AltRight => 108,
        // Navigation
        KeyCode::Home => 110,
        KeyCode::ArrowUp => 111,
        KeyCode::PageUp => 112,
        KeyCode::ArrowLeft => 113,
        KeyCode::ArrowRight => 114,
        KeyCode::End => 115,
        KeyCode::ArrowDown => 116,
        KeyCode::PageDown => 117,
        KeyCode::Insert => 118,
        KeyCode::Delete => 119,
        KeyCode::SuperLeft => 133,
        KeyCode::SuperRight => 134,
        KeyCode::ContextMenu => 135,
        _ => return None,
    };
    Some(kc)
}

/// All `KeyCode`s covered by the static table (for `taily keys` and tests).
#[cfg(feature = "gui")]
pub const SUPPORTED_KEYS: &[KeyCode] = &[
    KeyCode::Escape,
    KeyCode::Digit1,
    KeyCode::Digit2,
    KeyCode::Digit3,
    KeyCode::Digit4,
    KeyCode::Digit5,
    KeyCode::Digit6,
    KeyCode::Digit7,
    KeyCode::Digit8,
    KeyCode::Digit9,
    KeyCode::Digit0,
    KeyCode::Minus,
    KeyCode::Equal,
    KeyCode::Backspace,
    KeyCode::Tab,
    KeyCode::KeyQ,
    KeyCode::KeyW,
    KeyCode::KeyE,
    KeyCode::KeyR,
    KeyCode::KeyT,
    KeyCode::KeyY,
    KeyCode::KeyU,
    KeyCode::KeyI,
    KeyCode::KeyO,
    KeyCode::KeyP,
    KeyCode::BracketLeft,
    KeyCode::BracketRight,
    KeyCode::Enter,
    KeyCode::ControlLeft,
    KeyCode::KeyA,
    KeyCode::KeyS,
    KeyCode::KeyD,
    KeyCode::KeyF,
    KeyCode::KeyG,
    KeyCode::KeyH,
    KeyCode::KeyJ,
    KeyCode::KeyK,
    KeyCode::KeyL,
    KeyCode::Semicolon,
    KeyCode::Quote,
    KeyCode::Backquote,
    KeyCode::ShiftLeft,
    KeyCode::Backslash,
    KeyCode::KeyZ,
    KeyCode::KeyX,
    KeyCode::KeyC,
    KeyCode::KeyV,
    KeyCode::KeyB,
    KeyCode::KeyN,
    KeyCode::KeyM,
    KeyCode::Comma,
    KeyCode::Period,
    KeyCode::Slash,
    KeyCode::ShiftRight,
    KeyCode::AltLeft,
    KeyCode::Space,
    KeyCode::CapsLock,
    KeyCode::F1,
    KeyCode::F2,
    KeyCode::F3,
    KeyCode::F4,
    KeyCode::F5,
    KeyCode::F6,
    KeyCode::F7,
    KeyCode::F8,
    KeyCode::F9,
    KeyCode::F10,
    KeyCode::F11,
    KeyCode::F12,
    KeyCode::NumLock,
    KeyCode::Numpad0,
    KeyCode::Numpad1,
    KeyCode::Numpad2,
    KeyCode::Numpad3,
    KeyCode::Numpad4,
    KeyCode::Numpad5,
    KeyCode::Numpad6,
    KeyCode::Numpad7,
    KeyCode::Numpad8,
    KeyCode::Numpad9,
    KeyCode::NumpadAdd,
    KeyCode::NumpadSubtract,
    KeyCode::NumpadMultiply,
    KeyCode::NumpadDivide,
    KeyCode::NumpadDecimal,
    KeyCode::NumpadEnter,
    KeyCode::ControlRight,
    KeyCode::AltRight,
    KeyCode::Home,
    KeyCode::End,
    KeyCode::PageUp,
    KeyCode::PageDown,
    KeyCode::Insert,
    KeyCode::Delete,
    KeyCode::ArrowUp,
    KeyCode::ArrowDown,
    KeyCode::ArrowLeft,
    KeyCode::ArrowRight,
    KeyCode::SuperLeft,
    KeyCode::SuperRight,
    KeyCode::ContextMenu,
];

/// Human-readable keymap coverage summary (`taily keys`).
#[cfg(feature = "gui")]
pub fn keymap_summary() -> String {
    format!(
        "keymap: {} physical keys -> X11 keycodes (evdev+8)\n\
         covered: letters a-z, digits 0-9, punctuation, Space/Tab/Enter/Backspace/Esc,\n\
                  Shift/Ctrl/Alt/Super, CapsLock, F1-F12, arrows, Home/End/PageUp/PageDown/\n\
                  Insert/Delete, numpad, ContextMenu\n\
         not covered (skipped): media keys, Intl* variants, F13+, PrintScreen/Pause\n\
         text: printable keys also emit InputEvent::Text (layout-correct)\n\
         mouse: absolute normalized position, buttons, wheel (LineDelta x20 pixels)\n",
        SUPPORTED_KEYS.len()
    )
}

/// Translate one winit key event into zero or more `InputEvent`s.
#[cfg(feature = "gui")]
pub fn keyboard_event_to_input(event: &KeyEvent) -> Vec<InputEvent> {
    let mut out = Vec::new();
    let PhysicalKey::Code(code) = event.physical_key else {
        return out;
    };
    let Some(x11_code) = map_keycode(code) else {
        return out;
    };
    let down = event.state == ElementState::Pressed;
    out.push(InputEvent::Key {
        code: x11_code,
        down,
    });
    if down && !event.repeat {
        if let Some(text) = event.text.as_ref() {
            // Only printable, non-control text: control keys arrive as Key events.
            if text.chars().any(|c| !c.is_control()) {
                out.push(InputEvent::Text(text.to_string()));
            }
        }
    }
    out
}

/// DOM `MouseEvent.button` index for a winit mouse button.
#[cfg(feature = "gui")]
pub fn mouse_button_to_dom(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        MouseButton::Back => Some(3),
        MouseButton::Forward => Some(4),
        MouseButton::Other(_) => None,
    }
}

/// Translate a winit scroll delta into the pixel-scale wheel delta the host
/// expects (one line = 20 pixels, matching `host::input_inject`).
#[cfg(feature = "gui")]
pub fn wheel_to_input_delta(delta: MouseScrollDelta) -> (f32, f32) {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => (x * 20.0, y * 20.0),
        MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
    }
}

/// Normalize a cursor position inside a window to 0..=65535 coordinates.
pub fn normalize_cursor(pos: (f64, f64), window: (u32, u32)) -> (u16, u16) {
    let norm = |v: f64, extent: u32| -> u16 {
        if extent <= 1 {
            return 0;
        }
        let frac = (v / (extent.saturating_sub(1)) as f64).clamp(0.0, 1.0);
        (frac * 65535.0).round() as u16
    };
    (norm(pos.0, window.0), norm(pos.1, window.1))
}

/// Tracks the local cursor so relative deltas can be computed while the
/// wire event stays absolute-normalized (`InputEvent::MouseMove`).
#[derive(Debug, Default, Clone)]
pub struct MouseMapper {
    last: Option<(f64, f64)>,
}

impl MouseMapper {
    pub fn new() -> Self {
        Self::default()
    }

    /// Last raw cursor position, if any.
    pub fn last(&self) -> Option<(f64, f64)> {
        self.last
    }

    /// Cursor moved: returns the normalized absolute `MouseMove` event and
    /// updates the local cursor. `None` if the window has no area yet.
    pub fn moved(&mut self, pos: (f64, f64), window: (u32, u32)) -> Option<InputEvent> {
        let delta = self.delta(pos);
        let _ = delta;
        if window.0 == 0 || window.1 == 0 {
            self.last = Some(pos);
            return None;
        }
        let (x, y) = normalize_cursor(pos, window);
        Some(InputEvent::MouseMove { x, y })
    }

    /// Raw pixel delta from the previous cursor position and updates it.
    pub fn delta(&mut self, pos: (f64, f64)) -> (f64, f64) {
        let d = match self.last {
            Some((lx, ly)) => (pos.0 - lx, pos.1 - ly),
            None => (0.0, 0.0),
        };
        self.last = Some(pos);
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "gui")]
    #[test]
    fn keymap_table_is_consistent() {
        assert_eq!(map_keycode(KeyCode::KeyA), Some(38));
        assert_eq!(map_keycode(KeyCode::KeyZ), Some(52));
        assert_eq!(map_keycode(KeyCode::Digit0), Some(19));
        assert_eq!(map_keycode(KeyCode::Digit1), Some(10));
        assert_eq!(map_keycode(KeyCode::Escape), Some(9));
        assert_eq!(map_keycode(KeyCode::Space), Some(65));
        assert_eq!(map_keycode(KeyCode::Enter), Some(36));
        assert_eq!(map_keycode(KeyCode::ArrowUp), Some(111));
        assert_eq!(map_keycode(KeyCode::F12), Some(96));
        assert_eq!(map_keycode(KeyCode::PrintScreen), None);
        // Every advertised key resolves and is unique.
        let mut seen = std::collections::HashSet::new();
        for &k in SUPPORTED_KEYS {
            let code = map_keycode(k).unwrap_or_else(|| panic!("{k:?} unmapped"));
            assert!(seen.insert(code), "duplicate X11 keycode {code} for {k:?}");
        }
    }

    #[cfg(feature = "gui")]
    #[test]
    fn mouse_buttons_and_wheel() {
        assert_eq!(mouse_button_to_dom(MouseButton::Left), Some(0));
        assert_eq!(mouse_button_to_dom(MouseButton::Middle), Some(1));
        assert_eq!(mouse_button_to_dom(MouseButton::Right), Some(2));
        assert_eq!(mouse_button_to_dom(MouseButton::Back), Some(3));
        assert_eq!(mouse_button_to_dom(MouseButton::Forward), Some(4));
        assert_eq!(mouse_button_to_dom(MouseButton::Other(7)), None);
        assert_eq!(
            wheel_to_input_delta(MouseScrollDelta::LineDelta(0.0, 1.0)),
            (0.0, 20.0)
        );
    }

    #[test]
    fn normalize_and_mouse_mapper() {
        assert_eq!(normalize_cursor((0.0, 0.0), (1920, 1080)), (0, 0));
        assert_eq!(normalize_cursor((1919.0, 1079.0), (1920, 1080)), (65535, 65535));
        assert_eq!(normalize_cursor((0.0, 0.0), (0, 0)), (0, 0));
        let mut m = MouseMapper::new();
        assert_eq!(m.delta((10.0, 10.0)), (0.0, 0.0));
        let ev = m.moved((100.0, 50.0), (200, 100)).expect("event");
        match ev {
            InputEvent::MouseMove { x, y } => {
                assert!(x > 30000 && x < 36000, "x normalized ~32768, got {x}");
                assert!(y > 30000 && y < 36000, "y normalized ~32768, got {y}");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert_eq!(m.last(), Some((100.0, 50.0)));
    }
}
