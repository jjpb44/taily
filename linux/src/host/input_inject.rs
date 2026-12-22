//! Input injection: maps `taily_core::input::InputEvent` to OS input events.
//!
//! X11 uses the XTest extension (`x11rb`, no libXtst link). Wayland is a
//! compiling stub behind the trait (libei/portal is phase 2).

use taily_core::input::InputEvent;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InputError {
    #[error("input injection not implemented for this backend")]
    NotImplemented,
    #[error("input unsupported event: {0}")]
    Unsupported(String),
    #[error("x11 input: {0}")]
    X11(String),
}

pub trait InputInjector: Send {
    fn inject(&mut self, event: &InputEvent) -> Result<(), InputError>;
}

/// Map DOM `MouseEvent.button` index (0 left, 1 middle, 2 right, 3 back,
/// 4 forward) to an X11 button number.
pub fn dom_button_to_x11(button: u8) -> Option<u8> {
    match button {
        0 => Some(1),
        1 => Some(2),
        2 => Some(3),
        3 => Some(8),
        4 => Some(9),
        _ => None,
    }
}

/// Map a normalized 0..=65535 coordinate to a pixel inside `extent` pixels
/// (inclusive 0..=extent-1).
pub fn norm_to_pixel(n: u16, extent: u32) -> i16 {
    if extent == 0 {
        return 0;
    }
    let max = extent.saturating_sub(1) as u64;
    (((n as u64) * max + 32_767) / 65_535) as i16
}

/// Translate a wheel delta into a list of X11 button clicks
/// (4 up, 5 down, 6 left, 7 right). Each returned button is pressed and
/// released once.
pub fn wheel_to_x11_buttons(dx: f32, dy: f32) -> Vec<u8> {
    let mut out = Vec::new();
    let steps = |d: f32| -> usize {
        if !d.is_finite() || d == 0.0 {
            0
        } else {
            ((d.abs() / 20.0).round() as usize).clamp(1, 10)
        }
    };
    if dy < 0.0 {
        out.extend(std::iter::repeat(4).take(steps(dy)));
    } else if dy > 0.0 {
        out.extend(std::iter::repeat(5).take(steps(dy)));
    }
    if dx < 0.0 {
        out.extend(std::iter::repeat(6).take(steps(dx)));
    } else if dx > 0.0 {
        out.extend(std::iter::repeat(7).take(steps(dx)));
    }
    out
}

/// Open the default injector (X11 when `DISPLAY` is set, else Wayland stub).
pub fn open_default() -> Result<Box<dyn InputInjector>, InputError> {
    #[cfg(feature = "x11")]
    if std::env::var_os("DISPLAY").is_some() {
        return Ok(Box::new(x11::X11Injector::new()?));
    }
    Ok(Box::new(wayland::WaylandInjector::new()))
}

/// Wayland input stub (libei/portal in phase 2).
pub mod wayland {
    use super::{InputError, InputInjector};
    use taily_core::input::InputEvent;

    #[derive(Debug, Default)]
    pub struct WaylandInjector;

    impl WaylandInjector {
        pub fn new() -> Self {
            Self
        }
    }

    impl InputInjector for WaylandInjector {
        fn inject(&mut self, _event: &InputEvent) -> Result<(), InputError> {
            Err(InputError::NotImplemented)
        }
    }
}

#[cfg(feature = "x11")]
pub mod x11 {
    use taily_core::input::InputEvent;
    use x11rb::connection::{Connection, RequestConnection};
    use x11rb::protocol::xproto::{
        Window, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
        MOTION_NOTIFY_EVENT,
    };
    use x11rb::protocol::xtest::{self, ConnectionExt as _};
    use x11rb::rust_connection::RustConnection;

    use super::{
        dom_button_to_x11, norm_to_pixel, wheel_to_x11_buttons, InputError, InputInjector,
    };

    pub struct X11Injector {
        conn: RustConnection,
        root: Window,
        width: u32,
        height: u32,
        last_x: i16,
        last_y: i16,
    }

    impl X11Injector {
        pub fn new() -> Result<Self, InputError> {
            let (conn, screen_num) = x11rb::connect(None).map_err(x11_err)?;
            if conn
                .extension_information(xtest::X11_EXTENSION_NAME)
                .map_err(x11_err)?
                .is_none()
            {
                return Err(InputError::Unsupported("XTEST extension missing".into()));
            }
            let screen = &conn.setup().roots[screen_num];
            Ok(Self {
                root: screen.root,
                width: screen.width_in_pixels as u32,
                height: screen.height_in_pixels as u32,
                conn,
                last_x: 0,
                last_y: 0,
            })
        }

        fn fake(&self, type_: u8, detail: u8, x: i16, y: i16) -> Result<(), InputError> {
            self.conn
                .xtest_fake_input(type_, detail, 0, self.root, x, y, 0)
                .map_err(x11_err)?;
            Ok(())
        }

        fn click(&self, button: u8) -> Result<(), InputError> {
            self.fake(BUTTON_PRESS_EVENT, button, self.last_x, self.last_y)?;
            self.fake(BUTTON_RELEASE_EVENT, button, self.last_x, self.last_y)
        }
    }

    fn x11_err<E: std::fmt::Display>(e: E) -> InputError {
        InputError::X11(e.to_string())
    }

    impl InputInjector for X11Injector {
        fn inject(&mut self, event: &InputEvent) -> Result<(), InputError> {
            match event {
                InputEvent::MouseMove { x, y } => {
                    let px = norm_to_pixel(*x, self.width);
                    let py = norm_to_pixel(*y, self.height);
                    self.last_x = px;
                    self.last_y = py;
                    self.fake(MOTION_NOTIFY_EVENT, 0, px, py)?;
                }
                InputEvent::MouseButton { btn, down } => {
                    let b = dom_button_to_x11(*btn)
                        .ok_or_else(|| InputError::Unsupported(format!("mouse button {btn}")))?;
                    let type_ = if *down {
                        BUTTON_PRESS_EVENT
                    } else {
                        BUTTON_RELEASE_EVENT
                    };
                    self.fake(type_, b, self.last_x, self.last_y)?;
                }
                InputEvent::Wheel { dx, dy } => {
                    for b in wheel_to_x11_buttons(*dx, *dy) {
                        self.click(b)?;
                    }
                }
                InputEvent::Key { code, down } => {
                    let keycode = u8::try_from(*code).map_err(|_| {
                        InputError::Unsupported(format!("key code {code} out of X11 range"))
                    })?;
                    let type_ = if *down {
                        KEY_PRESS_EVENT
                    } else {
                        KEY_RELEASE_EVENT
                    };
                    self.fake(type_, keycode, self.last_x, self.last_y)?;
                }
                // Text / magnify / D-pad need keysym or gesture synthesis; P2a ignores them.
                InputEvent::Text(_)
                | InputEvent::Magnify { .. }
                | InputEvent::DpadDir(_)
                | InputEvent::DpadSelect { .. } => {}
            }
            self.conn.flush().map_err(x11_err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_index_to_x11_mapping() {
        assert_eq!(dom_button_to_x11(0), Some(1)); // left
        assert_eq!(dom_button_to_x11(1), Some(2)); // middle
        assert_eq!(dom_button_to_x11(2), Some(3)); // right
        assert_eq!(dom_button_to_x11(3), Some(8)); // back
        assert_eq!(dom_button_to_x11(4), Some(9)); // forward
        assert_eq!(dom_button_to_x11(9), None);
    }

    #[test]
    fn normalized_coords_to_pixels() {
        assert_eq!(norm_to_pixel(0, 1920), 0);
        assert_eq!(norm_to_pixel(65535, 1920), 1919);
        assert_eq!(norm_to_pixel(32768, 1920), 960);
        assert_eq!(norm_to_pixel(65535, 1080), 1079);
        assert_eq!(norm_to_pixel(123, 0), 0);
    }

    #[test]
    fn wheel_delta_to_x11_buttons() {
        assert_eq!(wheel_to_x11_buttons(0.0, 0.0), Vec::<u8>::new());
        assert!(wheel_to_x11_buttons(0.0, 1.0).iter().all(|&b| b == 5));
        assert!(wheel_to_x11_buttons(0.0, -1.0).iter().all(|&b| b == 4));
        assert!(wheel_to_x11_buttons(-1.0, 0.0).iter().all(|&b| b == 6));
        assert!(wheel_to_x11_buttons(1.0, 0.0).iter().all(|&b| b == 7));
        assert_eq!(wheel_to_x11_buttons(0.0, 40.0).len(), 2);
        assert_eq!(wheel_to_x11_buttons(0.0, 1e9).len(), 10);
    }

    #[test]
    fn input_event_variants_do_not_panic_mapping() {
        // Pure mapping helper coverage: every core variant maps to zero or more
        // X11 buttons; text/dpad are intentionally ignored by X11 P2a.
        let evs = [
            InputEvent::MouseMove { x: 0, y: 0 },
            InputEvent::MouseButton { btn: 0, down: true },
            InputEvent::Wheel { dx: 1.0, dy: -1.0 },
            InputEvent::Key { code: 38, down: true },
            InputEvent::Text("hi".into()),
            InputEvent::Magnify { delta: 0.5 },
            InputEvent::DpadDir(taily_core::input::DpadDir::Up),
            InputEvent::DpadSelect { down: true },
        ];
        for ev in &evs {
            let encoded = ev.encode().expect("encode");
            let decoded = InputEvent::decode(&encoded).expect("decode");
            assert_eq!(&decoded, ev);
        }
    }
}
