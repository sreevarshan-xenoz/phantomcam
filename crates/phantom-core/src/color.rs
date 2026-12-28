//! YUYV conversions. BT.601 limited range, which is what UVC webcams send and
//! what consumers assume for untagged YUYV.

/// `stride` is the source row length in bytes. Returns `None` if `src` is too short.
pub fn yuyv_to_rgba(src: &[u8], width: u32, height: u32, stride: usize) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if !w.is_multiple_of(2) || h == 0 || stride < w * 2 || src.len() < stride * (h - 1) + w * 2 {
        return None;
    }
    let mut out = vec![0u8; w * h * 4];
    for (row, dst) in src.chunks(stride).zip(out.chunks_exact_mut(w * 4)) {
        for (p, d) in row[..w * 2]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<8>().0.iter_mut())
        {
            let (u, v) = (p[1] as i32 - 128, p[3] as i32 - 128);
            for (y, px) in [p[0], p[2]].into_iter().zip(d.as_chunks_mut::<4>().0.iter_mut()) {
                let c = 298 * (y as i32 - 16) + 128;
                px[0] = ((c + 409 * v) >> 8).clamp(0, 255) as u8;
                px[1] = ((c - 100 * u - 208 * v) >> 8).clamp(0, 255) as u8;
                px[2] = ((c + 516 * u) >> 8).clamp(0, 255) as u8;
                px[3] = 255;
            }
        }
    }
    Some(out)
}

/// Converts tightly packed RGBA into tightly packed YUYV. Returns `false`, leaving
/// `out` empty, if the width is odd or `rgba` is the wrong size: YUYV stores pixels in pairs.
#[must_use]
pub fn rgba_to_yuyv(rgba: &[u8], width: u32, height: u32, out: &mut Vec<u8>) -> bool {
    out.clear();
    if width == 0 || !width.is_multiple_of(2) || rgba.len() != width as usize * height as usize * 4 {
        return false;
    }
    out.resize(rgba.len() / 2, 0);
    for (s, d) in rgba
        .as_chunks::<8>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let px = |i: usize| (s[i] as i32, s[i + 1] as i32, s[i + 2] as i32);
        let ((r0, g0, b0), (r1, g1, b1)) = (px(0), px(4));
        let y = |r, g, b| (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
        let (r, g, b) = (r0 + r1, g0 + g1, b0 + b1);
        d[0] = y(r0, g0, b0);
        d[1] = (((-38 * r - 74 * g + 112 * b + 256) >> 9) + 128) as u8;
        d[2] = y(r1, g1, b1);
        d[3] = (((112 * r - 94 * g - 18 * b + 256) >> 9) + 128) as u8;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_colours_round_trip() {
        for c in [
            [0, 0, 0],
            [255, 255, 255],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [90, 140, 200],
        ] {
            let rgba = [c[0], c[1], c[2], 255].repeat(2);
            let mut yuyv = Vec::new();
            assert!(rgba_to_yuyv(&rgba, 2, 1, &mut yuyv));
            let back = yuyv_to_rgba(&yuyv, 2, 1, 4).unwrap();
            for i in 0..3 {
                assert!((back[i] as i32 - c[i] as i32).abs() <= 4, "{c:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn black_and_white_use_limited_range() {
        let mut out = Vec::new();
        assert!(rgba_to_yuyv(&[0, 0, 0, 255, 255, 255, 255, 255], 2, 1, &mut out));
        assert_eq!((out[0], out[2]), (16, 235));
    }

    #[test]
    fn padded_rows_are_skipped() {
        // Two 2px rows, 2 bytes of padding each; the last row may omit its padding.
        let src = [16, 128, 16, 128, 99, 99, 235, 128, 235, 128];
        let out = yuyv_to_rgba(&src, 2, 2, 6).unwrap();
        assert_eq!(out[..3], [0, 0, 0]);
        assert_eq!(out[8..11], [255, 255, 255]);
    }

    #[test]
    fn odd_width_yuyv_is_refused() {
        let mut out = vec![1];
        assert!(!rgba_to_yuyv(&[0; 24], 3, 2, &mut out));
        assert!(out.is_empty());
        assert!(!rgba_to_yuyv(&[0; 20], 2, 2, &mut out));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(yuyv_to_rgba(&[0; 7], 2, 2, 4).is_none());
        assert!(yuyv_to_rgba(&[0; 64], 3, 2, 6).is_none());
        assert!(yuyv_to_rgba(&[0; 64], 4, 2, 4).is_none());
        assert!(yuyv_to_rgba(&[], 2, 0, 4).is_none());
    }
}
