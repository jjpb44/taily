//! Controller side of the Linux peer: decode remote video and send local input
//! back to the host.

pub mod decode;
pub mod input_send;
pub mod watch;
#[cfg(feature = "gui")]
pub mod window;
