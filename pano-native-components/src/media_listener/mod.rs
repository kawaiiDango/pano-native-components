#[cfg(target_os = "linux")]
mod linux_mpris;

#[cfg(target_os = "windows")]
mod windows_smtc;

#[cfg(target_os = "linux")]
pub use linux_mpris::listener;

#[cfg(target_os = "windows")]
pub use windows_smtc::listener;

#[derive(Debug)]
pub struct ShutdownListenerError {}

impl std::error::Error for ShutdownListenerError {}

impl std::fmt::Display for ShutdownListenerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "event loop is shutting down")
    }
}
