//! Windows host: Windows.Graphics.Capture frames, converted to NV12 and
//! hardware-encoded through a Media Foundation encoder (NVENC on NVIDIA
//! cards, Quick Sync on Intel, AMF on AMD).

pub mod mf;
pub mod stream;
