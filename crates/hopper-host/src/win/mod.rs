//! Windows host: Windows.Graphics.Capture frames, converted to NV12 and
//! hardware-encoded through a Media Foundation encoder (NVENC on NVIDIA
//! cards, Quick Sync on Intel, AMF on AMD).

pub mod audio;
pub mod input;
pub mod mf;
pub mod stream;

/// Keeps the process's COM multithreaded apartment alive until exit.
///
/// The encoder and capture threads each initialise COM and uninitialise it
/// when a session ends. If that tears the MTA down, the WinRT activation
/// factories that `windows-core` caches process-wide are released while the
/// cache still points at them, and the next session crashes inside them.
/// Holding one MTA reference for the whole run prevents that.
pub fn keep_mta_alive() {
    // SAFETY: plain COM call. The cookie is never passed to
    // CoDecrementMTAUsage, so the reference lasts until the process exits.
    if let Err(e) = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() } {
        log::warn!("CoIncrementMTAUsage: {e}");
    }
}
