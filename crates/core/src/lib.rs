//! File transfer engine: discovery, pairing, encryption, integrity checks and resume.
#[cfg(windows)]
pub mod bluetooth;
#[cfg(not(windows))]
#[path = "sys/no_bluetooth.rs"]
pub mod bluetooth;
pub mod config;
pub mod engine;
pub mod fsutil;
pub mod net;
pub mod secure;
#[cfg(windows)]
pub mod single;
#[cfg_attr(windows, path = "sys/windows.rs")]
#[cfg_attr(not(windows), path = "sys/unix.rs")]
mod sys;
pub mod transfer;
#[cfg(windows)]
pub mod wifi_direct;

pub use engine::{Engine, Options, PeerView, Prompt, Target};
pub use transfer::{Direction, Source, Status, Transfer};
