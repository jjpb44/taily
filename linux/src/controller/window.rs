//! Minimal software viewer: `winit` window + `softbuffer` blit.
//!
//! Wayland/X11 agnostic through winit (both backends are dynamically loaded at
//! runtime). The latest decoded BGRA frame is shared through [`SharedFrame`]
//! and nearest-neighbour scaled to the window on every redraw. Local input is
//! translated to core `InputEvent`s and forwarded through the channel given to
//! [`run_viewer`].

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use softbuffer::{Context, Surface};
use taily_core::input::InputEvent;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use super::input_send::{
    keyboard_event_to_input, mouse_button_to_dom, wheel_to_input_delta, MouseMapper,
};
use crate::frame::Frame;

/// Latest decoded frame shared between the session thread and the UI thread.
#[derive(Debug, Default)]
pub struct SharedFrame {
    inner: Mutex<Option<Frame>>,
    generation: AtomicU64,
}

impl SharedFrame {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publish a new frame (drops the previous one).
    pub fn set(&self, frame: Frame) {
        *self.inner.lock().unwrap() = Some(frame);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn latest(&self) -> Option<Frame> {
        self.inner.lock().unwrap().clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
}

/// Run the viewer window on the calling (main) thread until the window closes.
pub fn run_viewer(
    frames: Arc<SharedFrame>,
    input_tx: mpsc::Sender<InputEvent>,
) -> Result<(), String> {
    let event_loop = EventLoop::new().map_err(|e| format!("event loop: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App {
        frames,
        input_tx,
        window: None,
        context: None,
        surface: None,
        mouse: MouseMapper::new(),
        sized_to_frame: false,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("event loop run: {e}"))
}

struct App {
    frames: Arc<SharedFrame>,
    input_tx: mpsc::Sender<InputEvent>,
    window: Option<Arc<Window>>,
    context: Option<Context<Arc<Window>>>,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    mouse: MouseMapper,
    sized_to_frame: bool,
}

impl App {
    fn send(&self, ev: InputEvent) {
        let _ = self.input_tx.send(ev);
    }

    fn redraw(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        let Some(w) = NonZeroU32::new(size.width) else {
            return;
        };
        let Some(h) = NonZeroU32::new(size.height) else {
            return;
        };
        if surface.resize(w, h).is_err() {
            return;
        }
        let frame = self.frames.latest();
        if let Some(src) = &frame {
            if !self.sized_to_frame {
                self.sized_to_frame = true;
                if src.width > 0 && src.height > 0 {
                    let _ = window.request_inner_size(PhysicalSize::new(src.width, src.height));
                }
            }
        }
        let Ok(mut buffer) = surface.buffer_mut() else {
            return;
        };
        let dw = size.width as usize;
        let dh = size.height as usize;
        if buffer.len() < dw * dh {
            return;
        }
        match &frame {
            Some(src) if src.width > 0 && src.height > 0 => {
                let sw = src.width as usize;
                let sh = src.height as usize;
                for y in 0..dh {
                    let sy = y * sh / dh;
                    let row = y * dw;
                    for x in 0..dw {
                        let sx = x * sw / dw;
                        let p = src.pixel(sx as u32, sy as u32);
                        // softbuffer pixel is 0x00RRGGBB; little-endian bytes
                        // of from_ne_bytes are B, G, R, 0.
                        buffer[row + x] = u32::from_ne_bytes([p[0], p[1], p[2], 0]);
                    }
                }
            }
            _ => buffer.fill(0),
        }
        let _ = buffer.present();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Taily")
            .with_inner_size(PhysicalSize::new(1280, 720));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("taily: window create failed: {e}");
                event_loop.exit();
                return;
            }
        };
        let context = match Context::new(window.clone()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("taily: softbuffer context failed: {e}");
                event_loop.exit();
                return;
            }
        };
        let surface = match Surface::new(&context, window.clone()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("taily: softbuffer surface failed: {e}");
                event_loop.exit();
                return;
            }
        };
        self.window = Some(window);
        self.context = Some(context);
        self.surface = Some(surface);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::Resized(_) => self.redraw(),
            WindowEvent::CursorMoved { position, .. } => {
                let win = self
                    .window
                    .as_ref()
                    .map(|w| {
                        let s = w.inner_size();
                        (s.width, s.height)
                    })
                    .unwrap_or((0, 0));
                if let Some(ev) = self.mouse.moved((position.x, position.y), win) {
                    self.send(ev);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(btn) = mouse_button_to_dom(button) {
                    self.send(InputEvent::MouseButton {
                        btn,
                        down: state == winit::event::ElementState::Pressed,
                    });
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = wheel_to_input_delta(delta);
                self.send(InputEvent::Wheel { dx, dy });
            }
            WindowEvent::KeyboardInput { event, .. } => {
                for ev in keyboard_event_to_input(&event) {
                    self.send(ev);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}
