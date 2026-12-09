//! Playing the host's sound through the default output device.

use std::sync::Arc;

use hopper_audio::{Playout, PlayoutStats};

use super::VideoSession;

/// Sound for one session. Dropping it stops playback.
pub struct AudioOut {
    playout: Arc<Playout>,
    #[cfg(any(windows, target_os = "macos"))]
    _stream: cpal::Stream,
    pub device: String,
}

impl AudioOut {
    pub fn stats(&self) -> PlayoutStats {
        self.playout.stats()
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub fn start(vs: &VideoSession) -> Result<AudioOut, String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let session = vs.session().ok_or("not connected")?;
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("no sound output device")?;
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "sound output".into());
    let supported = device
        .default_output_config()
        .map_err(|e| format!("{name}: {e}"))?;
    let config = supported.config();
    let (rate, channels) = (config.sample_rate, config.channels as usize);
    let playout = Arc::new(Playout::new(rate)?);
    {
        let playout = playout.clone();
        session.on_audio(Box::new(move |seq, _captured, opus| {
            playout.push(seq, opus)
        }));
    }
    let err = |e| log::warn!("audio output: {e}");
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => {
            let p = playout.clone();
            device.build_output_stream(
                config,
                move |out: &mut [f32], _| p.fill(out, channels),
                err,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            let p = playout.clone();
            let mut buf = Vec::new();
            device.build_output_stream(
                config,
                move |out: &mut [i16], _| {
                    buf.resize(out.len(), 0.0);
                    p.fill(&mut buf, channels);
                    for (o, v) in out.iter_mut().zip(&buf) {
                        *o = (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                    }
                },
                err,
                None,
            )
        }
        other => return Err(format!("{name}: unsupported sample format {other:?}")),
    }
    .map_err(|e| format!("{name}: {e}"))?;
    stream.play().map_err(|e| format!("{name}: {e}"))?;
    log::info!("playing host audio on {name} ({rate} Hz, {channels} ch)");
    Ok(AudioOut {
        playout,
        _stream: stream,
        device: name,
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn start(_vs: &VideoSession) -> Result<AudioOut, String> {
    Err("audio playback isn't built for this OS".into())
}
