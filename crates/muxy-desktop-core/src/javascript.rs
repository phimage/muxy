use std::sync::mpsc;

#[derive(Debug)]
pub struct Call {
    pub request: String,
    pub reply: mpsc::SyncSender<String>,
}

#[derive(Debug)]
pub enum Event {
    Call(Call),
    Error(String),
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "javascript/macos.rs")]
#[cfg_attr(target_os = "linux", path = "javascript/linux.rs")]
mod api;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "javascript/jsc.rs"]
mod engine;
#[cfg(all(windows, target_env = "msvc"))]
#[path = "javascript/quickjs.rs"]
mod engine;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, target_env = "msvc")
))]
mod script;
#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, target_env = "msvc")
)))]
#[path = "javascript/unsupported.rs"]
mod script;
pub use script::{CAPABILITY, Script, is_async_function_body, probe};
