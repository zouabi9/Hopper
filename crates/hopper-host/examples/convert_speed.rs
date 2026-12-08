//! Times BGRA -> NV12 conversion: `cargo run --release -p hopper-host --example convert_speed`.
use hopper_host::convert::{Bgra, bgra_to_nv12, nv12_len};
use std::time::Instant;

fn main() {
    for (sw, sh, dw, dh) in [
        (1920, 1080, 1920, 1080),
        (2560, 1440, 1920, 1080),
        (2560, 1440, 2560, 1440),
        (3840, 2160, 1920, 1080),
    ] {
        let src: Vec<u8> = (0..sw * sh * 4).map(|i| (i * 7) as u8).collect();
        let mut dst = vec![0u8; nv12_len(dw, dh)];
        let n = 60;
        let t = Instant::now();
        for _ in 0..n {
            bgra_to_nv12(
                Bgra {
                    data: &src,
                    width: sw,
                    height: sh,
                    stride: sw * 4,
                },
                &mut dst,
                dw,
                dh,
            );
        }
        println!(
            "{sw}x{sh} -> {dw}x{dh}: {:.2} ms/frame",
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
    }
}
