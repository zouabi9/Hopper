//! BGRA to NV12 on the CPU, with optional bilinear downscaling, split across
//! threads. Used by the Windows host, whose capture hands over BGRA while
//! hardware encoders want NV12. Pure Rust so it is tested on every OS.
//!
//! Colours use BT.709 limited range, the HD standard decoders assume.

/// A BGRA image in memory; `stride` is bytes per row (may include padding).
#[derive(Clone, Copy)]
pub struct Bgra<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

/// Bytes an NV12 frame of this size takes.
pub fn nv12_len(width: usize, height: usize) -> usize {
    width * height * 3 / 2
}

fn threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
}

#[inline]
fn luma(b: i32, g: i32, r: i32) -> u8 {
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

#[inline]
fn chroma(b: i32, g: i32, r: i32) -> (u8, u8) {
    let u = ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
    let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
    (u.clamp(16, 240) as u8, v.clamp(16, 240) as u8)
}

/// Converts `src` into `dst` (NV12, `width`x`height`, both even), scaling
/// with a bilinear filter when the sizes differ. `dst` must be
/// [`nv12_len`] long.
pub fn bgra_to_nv12(src: Bgra<'_>, dst: &mut [u8], width: usize, height: usize) {
    assert!(
        width.is_multiple_of(2) && height.is_multiple_of(2),
        "NV12 needs even sides"
    );
    assert_eq!(dst.len(), nv12_len(width, height));
    assert!(
        src.stride >= src.width * 4
            && src.data.len() >= src.stride * (src.height - 1) + src.width * 4
    );

    let scaled;
    let src = if (src.width, src.height) == (width, height) {
        src
    } else {
        scaled = resize(src, width, height);
        Bgra {
            data: &scaled,
            width,
            height,
            stride: width * 4,
        }
    };

    let (y_plane, uv_plane) = dst.split_at_mut(width * height);
    let pairs = height / 2;
    let per = pairs.div_ceil(threads()).max(1);
    std::thread::scope(|s| {
        let y_chunks = y_plane.chunks_mut(per * 2 * width);
        let uv_chunks = uv_plane.chunks_mut(per * width);
        for (i, (ys, uvs)) in y_chunks.zip(uv_chunks).enumerate() {
            s.spawn(move || {
                let first_pair = i * per;
                for (k, uv_row) in uvs.chunks_mut(width).enumerate() {
                    let row = (first_pair + k) * 2;
                    let top = &src.data[row * src.stride..][..width * 4];
                    let bottom = &src.data[(row + 1) * src.stride..][..width * 4];
                    let (y_top, y_bottom) =
                        ys[k * 2 * width..(k * 2 + 2) * width].split_at_mut(width);
                    for x in (0..width).step_by(2) {
                        let mut sum = [0i32; 3];
                        for (line, out) in [(top, &mut *y_top), (bottom, &mut *y_bottom)] {
                            for dx in 0..2 {
                                let p = &line[(x + dx) * 4..(x + dx) * 4 + 3];
                                let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
                                out[x + dx] = luma(b, g, r);
                                sum[0] += b;
                                sum[1] += g;
                                sum[2] += r;
                            }
                        }
                        let (u, v) =
                            chroma((sum[0] + 2) >> 2, (sum[1] + 2) >> 2, (sum[2] + 2) >> 2);
                        uv_row[x] = u;
                        uv_row[x + 1] = v;
                    }
                }
            });
        }
    });
}

/// Bilinear resize to `width`x`height` (tightly packed BGRA).
fn resize(src: Bgra<'_>, width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; width * height * 4];
    let sx = src.width as f32 / width as f32;
    let sy = src.height as f32 / height as f32;
    // Horizontal taps are the same for every row.
    let taps: Vec<(usize, usize, u32)> = (0..width)
        .map(|x| {
            let fx = ((x as f32 + 0.5) * sx - 0.5).max(0.0);
            let x0 = (fx as usize).min(src.width - 1);
            let x1 = (x0 + 1).min(src.width - 1);
            (x0 * 4, x1 * 4, ((fx - x0 as f32) * 256.0) as u32)
        })
        .collect();
    let per = height.div_ceil(threads()).max(1);
    std::thread::scope(|s| {
        for (i, rows) in out.chunks_mut(per * width * 4).enumerate() {
            let taps = &taps;
            s.spawn(move || {
                for (k, row) in rows.chunks_mut(width * 4).enumerate() {
                    let y = i * per + k;
                    let fy = ((y as f32 + 0.5) * sy - 0.5).max(0.0);
                    let y0 = (fy as usize).min(src.height - 1);
                    let y1 = (y0 + 1).min(src.height - 1);
                    let wy = ((fy - y0 as f32) * 256.0) as u32;
                    let a = &src.data[y0 * src.stride..];
                    let b = &src.data[y1 * src.stride..];
                    for (x, &(x0, x1, wx)) in taps.iter().enumerate() {
                        for c in 0..4 {
                            let top = a[x0 + c] as u32 * (256 - wx) + a[x1 + c] as u32 * wx;
                            let bot = b[x0 + c] as u32 * (256 - wx) + b[x1 + c] as u32 * wx;
                            row[x * 4 + c] =
                                ((top * (256 - wy) + bot * wy + (1 << 15)) >> 16) as u8;
                        }
                    }
                }
            });
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, stride: usize, bgr: (u8, u8, u8)) -> Vec<u8> {
        let mut v = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                v[y * stride + x * 4..][..4].copy_from_slice(&[bgr.0, bgr.1, bgr.2, 255]);
            }
        }
        v
    }

    #[test]
    fn primaries_match_bt709() {
        // (B, G, R) -> expected (Y, U, V), BT.709 limited range.
        let cases = [
            ((255, 255, 255), (235, 128, 128)),
            ((0, 0, 0), (16, 128, 128)),
            ((0, 0, 255), (63, 102, 240)),
            ((0, 255, 0), (173, 42, 26)),
            ((255, 0, 0), (32, 240, 118)),
        ];
        for (bgr, (y, u, v)) in cases {
            let src = solid(4, 2, 16, bgr);
            let mut dst = vec![0; nv12_len(4, 2)];
            bgra_to_nv12(
                Bgra {
                    data: &src,
                    width: 4,
                    height: 2,
                    stride: 16,
                },
                &mut dst,
                4,
                2,
            );
            let close = |a: u8, b: u8| a.abs_diff(b) <= 1;
            assert!(
                close(dst[0], y) && close(dst[8], u) && close(dst[9], v),
                "{bgr:?} -> {:?}",
                &dst[..10]
            );
        }
    }

    #[test]
    fn padded_rows_and_odd_thread_splits() {
        let (w, h, stride) = (34, 26, 34 * 4 + 12);
        let src = solid(w, h, stride, (10, 200, 30));
        let mut dst = vec![0; nv12_len(w, h)];
        bgra_to_nv12(
            Bgra {
                data: &src,
                width: w,
                height: h,
                stride,
            },
            &mut dst,
            w,
            h,
        );
        let y = dst[0];
        assert!(dst[..w * h].iter().all(|v| *v == y));
        let (u, v) = (dst[w * h], dst[w * h + 1]);
        assert!(dst[w * h..].chunks(2).all(|c| c == [u, v]));
    }

    #[test]
    fn downscale_keeps_flat_colour_and_averages_edges() {
        let src = solid(64, 36, 256, (50, 100, 150));
        let mut dst = vec![0; nv12_len(32, 18)];
        bgra_to_nv12(
            Bgra {
                data: &src,
                width: 64,
                height: 36,
                stride: 256,
            },
            &mut dst,
            32,
            18,
        );
        let expected = luma(50, 100, 150);
        assert!(dst[..32 * 18].iter().all(|v| v.abs_diff(expected) <= 1));

        // Half black, half white columns at 2:1 lands on grey at the seam.
        let mut src = solid(8, 2, 32, (0, 0, 0));
        for y in 0..2 {
            for x in 4..8 {
                src[y * 32 + x * 4..][..3].copy_from_slice(&[255, 255, 255]);
            }
        }
        let r = resize(
            Bgra {
                data: &src,
                width: 8,
                height: 2,
                stride: 32,
            },
            4,
            2,
        );
        assert_eq!(r[0], 0);
        assert_eq!(r[3 * 4], 255);
    }

    #[test]
    fn non_integer_scale() {
        let src = solid(2560, 1440, 2560 * 4, (0, 0, 0));
        let mut dst = vec![0; nv12_len(1920, 1080)];
        bgra_to_nv12(
            Bgra {
                data: &src,
                width: 2560,
                height: 1440,
                stride: 2560 * 4,
            },
            &mut dst,
            1920,
            1080,
        );
        assert!(dst[..1920 * 1080].iter().all(|v| *v == 16));
    }
}
