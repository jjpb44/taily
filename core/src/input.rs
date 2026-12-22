//! Binary input / host event framing.
//!
//! Shared opcodes mirror upstream TailRemote (`upstream/web/input-sender.js`)
//! byte-for-byte so Taily can interoperate with an upstream host/viewer.
//! Opcodes 0x20+ are Taily extensions (TV D-pad); upstream-incompatible by
//! design. See `docs/ADR-001-protocol-wire.md`.
//!
//! All multi-byte integers are little-endian (upstream uses `DataView` with
//! `littleEndian = true`).

use thiserror::Error;

// Client -> host opcodes (upstream).
pub const OP_MOUSE_MOVE: u8 = 0x01;
pub const OP_MOUSE_DOWN: u8 = 0x02;
pub const OP_MOUSE_UP: u8 = 0x03;
pub const OP_WHEEL: u8 = 0x04;
pub const OP_KEY_DOWN: u8 = 0x05;
pub const OP_KEY_UP: u8 = 0x06;
pub const OP_TEXT: u8 = 0x07;
pub const OP_MAGNIFY: u8 = 0x08;

// Host -> client opcodes (upstream).
pub const OP_CURSOR_EMBEDDED: u8 = 0x10;
pub const OP_CURSOR_SHAPE: u8 = 0x11;
pub const OP_CLIPBOARD_TEXT: u8 = 0x12;
pub const OP_CLIPBOARD_FILE: u8 = 0x13;
pub const OP_SAS_RESULT: u8 = 0x14;
pub const OP_CLIPBOARD_RICH: u8 = 0x15;
pub const OP_HOST_UPDATE_STATE: u8 = 0x16;

// Taily extension opcodes (TV D-pad).
pub const OP_DPAD_DIR: u8 = 0x20;
pub const OP_DPAD_SELECT: u8 = 0x21;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CodecError {
    #[error("unexpected end of input")]
    Truncated,
    #[error("unknown opcode 0x{0:02x}")]
    UnknownOpcode(u8),
    #[error("invalid UTF-8")]
    InvalidUtf8,
    #[error("payload too long for wire field")]
    TooLong,
    #[error("invalid value")]
    InvalidValue,
}

/// TV D-pad direction (extension).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DpadDir {
    Up = 0,
    Down = 1,
    Left = 2,
    Right = 3,
    Center = 4,
}

impl DpadDir {
    fn from_u8(v: u8) -> Result<Self, CodecError> {
        match v {
            0 => Ok(Self::Up),
            1 => Ok(Self::Down),
            2 => Ok(Self::Left),
            3 => Ok(Self::Right),
            4 => Ok(Self::Center),
            _ => Err(CodecError::InvalidValue),
        }
    }
}

/// Client -> host events.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    MouseMove { x: u16, y: u16 },
    MouseButton { btn: u8, down: bool },
    Wheel { dx: f32, dy: f32 },
    Key { code: u32, down: bool },
    Text(String),
    Magnify { delta: f32 },
    DpadDir(DpadDir),
    DpadSelect { down: bool },
}

impl InputEvent {
    pub fn encode(&self) -> Result<Vec<u8>, CodecError> {
        let mut out = Vec::new();
        match self {
            // [op][mods][x u16][y u16][seq u32] — mods=0, seq=0 (caller manages pacing in transport).
            InputEvent::MouseMove { x, y } => {
                out.extend_from_slice(&[OP_MOUSE_MOVE, 0]);
                out.extend_from_slice(&x.to_le_bytes());
                out.extend_from_slice(&y.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
            }
            // [op][mods][button][x u16][y u16][seq u32] — coordinates zeroed.
            InputEvent::MouseButton { btn, down } => {
                out.extend_from_slice(&[if *down { OP_MOUSE_DOWN } else { OP_MOUSE_UP }, 0, *btn]);
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
            }
            // [op][mods][flags][x u16][y u16][dx f32][dy f32] — flags=1 pixel, no coords.
            InputEvent::Wheel { dx, dy } => {
                out.extend_from_slice(&[OP_WHEEL, 0, 1]);
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&dx.to_le_bytes());
                out.extend_from_slice(&dy.to_le_bytes());
            }
            // [op][mods][repeat][len][utf8] — upstream sends a string; Taily sends
            // the u32 key code as 4 LE bytes in the same length-prefixed field.
            InputEvent::Key { code, down } => {
                out.extend_from_slice(&[
                    if *down { OP_KEY_DOWN } else { OP_KEY_UP },
                    0,
                    0,
                    4,
                ]);
                out.extend_from_slice(&code.to_le_bytes());
            }
            // [op][len u16][utf8]
            InputEvent::Text(s) => {
                let bytes = s.as_bytes();
                let len = u16::try_from(bytes.len()).map_err(|_| CodecError::TooLong)?;
                out.push(OP_TEXT);
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(bytes);
            }
            // [op][phase=1 change][hasPos=0][x u16][y u16][amount f32]
            InputEvent::Magnify { delta } => {
                out.extend_from_slice(&[OP_MAGNIFY, 1, 0]);
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&delta.to_le_bytes());
            }
            InputEvent::DpadDir(dir) => {
                out.extend_from_slice(&[OP_DPAD_DIR, *dir as u8]);
            }
            InputEvent::DpadSelect { down } => {
                out.extend_from_slice(&[OP_DPAD_SELECT, u8::from(*down)]);
            }
        }
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self, CodecError> {
        let mut r = Reader::new(buf);
        let op = r.u8()?;
        let ev = match op {
            OP_MOUSE_MOVE => {
                let _mods = r.u8()?;
                let x = r.u16()?;
                let y = r.u16()?;
                let _seq = r.u32()?;
                InputEvent::MouseMove { x, y }
            }
            OP_MOUSE_DOWN | OP_MOUSE_UP => {
                let _mods = r.u8()?;
                let btn = r.u8()?;
                let _x = r.u16()?;
                let _y = r.u16()?;
                let _seq = r.u32()?;
                InputEvent::MouseButton {
                    btn,
                    down: op == OP_MOUSE_DOWN,
                }
            }
            OP_WHEEL => {
                let _mods = r.u8()?;
                let _flags = r.u8()?;
                let _x = r.u16()?;
                let _y = r.u16()?;
                let dx = r.f32()?;
                let dy = r.f32()?;
                InputEvent::Wheel { dx, dy }
            }
            OP_KEY_DOWN | OP_KEY_UP => {
                let _mods = r.u8()?;
                let _repeat = r.u8()?;
                let len = r.u8()? as usize;
                let bytes = r.bytes(len)?;
                if bytes.len() != 4 {
                    return Err(CodecError::InvalidValue);
                }
                let code = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                InputEvent::Key {
                    code,
                    down: op == OP_KEY_DOWN,
                }
            }
            OP_TEXT => {
                let len = r.u16()? as usize;
                let bytes = r.bytes(len)?;
                let s = String::from_utf8(bytes.to_vec()).map_err(|_| CodecError::InvalidUtf8)?;
                InputEvent::Text(s)
            }
            OP_MAGNIFY => {
                let _phase = r.u8()?;
                let _has_pos = r.u8()?;
                let _x = r.u16()?;
                let _y = r.u16()?;
                let delta = r.f32()?;
                InputEvent::Magnify { delta }
            }
            OP_DPAD_DIR => InputEvent::DpadDir(DpadDir::from_u8(r.u8()?)?),
            OP_DPAD_SELECT => InputEvent::DpadSelect { down: r.u8()? != 0 },
            _ => return Err(CodecError::UnknownOpcode(op)),
        };
        if r.remaining() != 0 {
            return Err(CodecError::InvalidValue);
        }
        Ok(ev)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardFile {
    pub size: u64,
    pub token: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HostUpdateState {
    Idle = 0,
    Checking = 1,
    Available = 2,
    Downloading = 3,
    Verifying = 4,
    Installing = 5,
    Error = 6,
}

impl HostUpdateState {
    fn from_u8(v: u8) -> Result<Self, CodecError> {
        match v {
            0 => Ok(Self::Idle),
            1 => Ok(Self::Checking),
            2 => Ok(Self::Available),
            3 => Ok(Self::Downloading),
            4 => Ok(Self::Verifying),
            5 => Ok(Self::Installing),
            6 => Ok(Self::Error),
            _ => Err(CodecError::InvalidValue),
        }
    }
}

/// Host -> client events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    CursorEmbedded(bool),
    CursorShape(String),
    ClipboardText(String),
    ClipboardFile(Vec<ClipboardFile>),
    SasResult(bool),
    ClipboardRich,
    HostUpdateState {
        state: HostUpdateState,
        /// 0..=100 percent, or `None` when upstream sends 255.
        progress_pct: Option<u8>,
        available: String,
        error: String,
        notes: String,
    },
}

impl HostEvent {
    pub fn encode(&self) -> Result<Vec<u8>, CodecError> {
        let mut out = Vec::new();
        match self {
            HostEvent::CursorEmbedded(v) => out.extend_from_slice(&[OP_CURSOR_EMBEDDED, u8::from(*v)]),
            HostEvent::CursorShape(name) => {
                let bytes = name.as_bytes();
                let len = u8::try_from(bytes.len()).map_err(|_| CodecError::TooLong)?;
                out.extend_from_slice(&[OP_CURSOR_SHAPE, len]);
                out.extend_from_slice(bytes);
            }
            HostEvent::ClipboardText(text) => {
                let bytes = text.as_bytes();
                let len = u32::try_from(bytes.len()).map_err(|_| CodecError::TooLong)?;
                out.push(OP_CLIPBOARD_TEXT);
                out.push(0); // flags: inline text
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(bytes);
            }
            HostEvent::ClipboardFile(files) => {
                let count = u16::try_from(files.len()).map_err(|_| CodecError::TooLong)?;
                out.push(OP_CLIPBOARD_FILE);
                out.extend_from_slice(&count.to_le_bytes());
                for f in files {
                    let lo = (f.size & 0xffff_ffff) as u32;
                    let hi = (f.size >> 32) as u32;
                    out.extend_from_slice(&lo.to_le_bytes());
                    out.extend_from_slice(&hi.to_le_bytes());
                    let token = f.token.as_bytes();
                    let tlen = u16::try_from(token.len()).map_err(|_| CodecError::TooLong)?;
                    out.extend_from_slice(&tlen.to_le_bytes());
                    out.extend_from_slice(token);
                    let name = f.name.as_bytes();
                    let nlen = u16::try_from(name.len()).map_err(|_| CodecError::TooLong)?;
                    out.extend_from_slice(&nlen.to_le_bytes());
                    out.extend_from_slice(name);
                }
            }
            HostEvent::SasResult(ok) => out.extend_from_slice(&[OP_SAS_RESULT, u8::from(*ok)]),
            HostEvent::ClipboardRich => out.push(OP_CLIPBOARD_RICH),
            HostEvent::HostUpdateState {
                state,
                progress_pct,
                available,
                error,
                notes,
            } => {
                out.extend_from_slice(&[
                    OP_HOST_UPDATE_STATE,
                    *state as u8,
                    progress_pct.unwrap_or(255),
                ]);
                push_u16_str(&mut out, available)?;
                push_u16_str(&mut out, error)?;
                push_u16_str(&mut out, notes)?;
            }
        }
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self, CodecError> {
        let mut r = Reader::new(buf);
        let op = r.u8()?;
        let ev = match op {
            OP_CURSOR_EMBEDDED => HostEvent::CursorEmbedded(r.u8()? != 0),
            OP_CURSOR_SHAPE => {
                let len = r.u8()? as usize;
                let s = r.utf8(len)?;
                HostEvent::CursorShape(s)
            }
            OP_CLIPBOARD_TEXT => {
                let flags = r.u8()?;
                let len = r.u32()? as usize;
                if flags & 1 != 0 {
                    HostEvent::ClipboardText(String::new())
                } else {
                    HostEvent::ClipboardText(r.utf8(len)?)
                }
            }
            OP_CLIPBOARD_FILE => {
                let count = r.u16()? as usize;
                let mut files = Vec::with_capacity(count.min(32));
                for _ in 0..count.min(32) {
                    let lo = r.u32()? as u64;
                    let hi = r.u32()? as u64;
                    let size = (hi << 32) | lo;
                    let tlen = r.u16()? as usize;
                    let token = r.utf8(tlen)?;
                    let nlen = r.u16()? as usize;
                    let name = r.utf8(nlen)?;
                    files.push(ClipboardFile { size, token, name });
                }
                HostEvent::ClipboardFile(files)
            }
            OP_SAS_RESULT => HostEvent::SasResult(r.u8()? != 0),
            OP_CLIPBOARD_RICH => HostEvent::ClipboardRich,
            OP_HOST_UPDATE_STATE => {
                let state = HostUpdateState::from_u8(r.u8()?)?;
                let pct = r.u8()?;
                let progress_pct = if pct <= 100 { Some(pct) } else { None };
                let available = r.u16_str()?;
                let error = r.u16_str()?;
                let notes = r.u16_str()?;
                HostEvent::HostUpdateState {
                    state,
                    progress_pct,
                    available,
                    error,
                    notes,
                }
            }
            _ => return Err(CodecError::UnknownOpcode(op)),
        };
        if r.remaining() != 0 {
            return Err(CodecError::InvalidValue);
        }
        Ok(ev)
    }
}

fn push_u16_str(out: &mut Vec<u8>, s: &str) -> Result<(), CodecError> {
    let bytes = s.as_bytes();
    let len = u16::try_from(bytes.len()).map_err(|_| CodecError::TooLong)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self.pos.checked_add(n).ok_or(CodecError::Truncated)?;
        if end > self.buf.len() {
            return Err(CodecError::Truncated);
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, CodecError> {
        let b = self.bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, CodecError> {
        let b = self.bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn f32(&mut self) -> Result<f32, CodecError> {
        let b = self.bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn utf8(&mut self, n: usize) -> Result<String, CodecError> {
        let b = self.bytes(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| CodecError::InvalidUtf8)
    }

    fn u16_str(&mut self) -> Result<String, CodecError> {
        let len = self.u16()? as usize;
        self.utf8(len)
    }
}
