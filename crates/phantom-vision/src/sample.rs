use phantom_core::Frame;

/// Bilinear RGB sample in 0..=255, with pixel centres on integer coordinates.
/// Pixels outside the frame are black.
pub fn bilinear(frame: &Frame, x: f32, y: f32) -> [f32; 3] {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let mut out = [0.0; 3];
    for (dx, dy, weight) in [
        (0, 0, (1.0 - fx) * (1.0 - fy)),
        (1, 0, fx * (1.0 - fy)),
        (0, 1, (1.0 - fx) * fy),
        (1, 1, fx * fy),
    ] {
        let (px, py) = (x0 as i64 + dx, y0 as i64 + dy);
        if px >= 0 && py >= 0 && px < frame.width as i64 && py < frame.height as i64 {
            let i = (py as usize * frame.width as usize + px as usize) * 4;
            for c in 0..3 {
                out[c] += frame.rgba[i + c] as f32 * weight;
            }
        }
    }
    out
}

/// Samples output pixel (x, y) of `frame` stretched to `width` x `height`.
pub fn resized(frame: &Frame, x: u32, y: u32, width: u32, height: u32) -> [f32; 3] {
    let map =
        |p: u32, to: u32, from: u32| ((p as f32 + 0.5) * from as f32 / to as f32 - 0.5).clamp(0.0, (from - 1) as f32);
    bilinear(frame, map(x, width, frame.width), map(y, height, frame.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_and_pads() {
        let rgba = vec![0, 0, 0, 255, 100, 200, 40, 255];
        let f = Frame::new(0, std::time::Instant::now(), 2, 1, rgba).unwrap();
        assert_eq!(bilinear(&f, 0.5, 0.0), [50.0, 100.0, 20.0]);
        assert_eq!(bilinear(&f, 5.0, 0.0), [0.0; 3]);
        assert_eq!(resized(&f, 3, 0, 4, 1), [100.0, 200.0, 40.0]);
    }
}
