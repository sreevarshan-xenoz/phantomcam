//! Compares the ports with OpenCV Zoo's output (tools/reference.py).
//! Needs the files from tools/fetch-assets.sh: `cargo test -- --ignored`.

use phantom_core::Frame;
use phantom_vision::{HandDetector, HandLandmarker, HandTracker, PersonSegmenter};
use serde_json::Value;
use std::path::{Path, PathBuf};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn image(name: &str) -> Frame {
    let bytes = std::fs::read(root().join("fixtures/images").join(name)).unwrap();
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let rgba = decoder.decode().unwrap();
    let (w, h) = decoder.dimensions().unwrap();
    Frame::new(1, std::time::Instant::now(), w as u32, h as u32, rgba).unwrap()
}

fn reference() -> Value {
    let text = std::fs::read_to_string(root().join("fixtures/reference/opencv_zoo.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn num(v: &Value) -> f32 {
    v.as_f64().unwrap() as f32
}

#[test]
#[ignore = "needs tools/fetch-assets.sh"]
fn hands_match_upstream() {
    let (frame, expected) = (image("pointing_up.jpg"), reference());
    let palms = HandDetector::open(&root().join("models")).unwrap().run(&frame).unwrap();
    assert_eq!(palms.len(), expected["palm"].as_array().unwrap().len());
    let palm = &expected["palm"][0];
    let actual = palms[0].bbox.iter().chain(palms[0].landmarks.as_flattened());
    let worst = actual
        .enumerate()
        .map(|(i, a)| (a - num(&palm[i])).abs())
        .fold(0.0, f32::max);
    println!(
        "palm: worst coordinate error {worst:.2}px, score {} vs {}",
        palms[0].score, palm[18]
    );
    assert!(worst < 1.0);
    assert!((palms[0].score - num(&palm[18])).abs() < 0.02);

    let hand = HandLandmarker::open(&root().join("models"))
        .unwrap()
        .run(&frame, &palms[0])
        .unwrap()
        .unwrap();
    let errors = hand.landmarks.iter().enumerate().map(|(i, p)| {
        let e = &expected["hand_landmarks"][i];
        (p[0] - num(&e[0])).hypot(p[1] - num(&e[1]))
    });
    let worst = errors.fold(0.0, f32::max);
    println!(
        "landmarks: worst error {worst:.2}px in a {}x{} image",
        frame.width, frame.height
    );
    assert!(worst < 5.0);
    assert!((hand.confidence - num(&expected["hand_confidence"])).abs() < 0.02);
    assert!((hand.right - num(&expected["handedness"])).abs() < 0.05);
}

#[test]
#[ignore = "needs tools/fetch-assets.sh"]
fn segmentation_matches_upstream() {
    let expected = reference();
    let mask = PersonSegmenter::open(&root().join("models"))
        .unwrap()
        .run(&image("portrait.jpg"))
        .unwrap();
    let mut total = 0.0;
    for y in 0..24 {
        for x in 0..24 {
            total += (mask.values[(y * 8 + 4) * 192 + x * 8 + 4] - num(&expected["seg_grid"][y][x])).abs();
        }
    }
    let person = mask.values.iter().filter(|&&v| v > 0.5).count() as f32 / mask.values.len() as f32;
    println!(
        "mask: mean error {:.5}, person {person:.4} vs {}",
        total / 576.0,
        expected["seg_foreground_fraction"]
    );
    assert!(total / 576.0 < 0.01);
    assert!((person - num(&expected["seg_foreground_fraction"])).abs() < 0.01);
}

#[test]
#[ignore = "needs tools/fetch-assets.sh"]
fn blank_frame_has_no_hands() {
    let frame = Frame::new(1, std::time::Instant::now(), 64, 48, vec![0; 64 * 48 * 4]).unwrap();
    assert!(
        HandDetector::open(&root().join("models"))
            .unwrap()
            .run(&frame)
            .unwrap()
            .is_empty()
    );
}

#[test]
#[ignore = "needs tools/fetch-assets.sh"]
fn following_a_hand_agrees_with_finding_it() {
    let mut frame = image("pointing_up.jpg");
    let mut tracker = HandTracker::open(&root().join("models")).unwrap();
    let found = tracker.update(&frame).unwrap().unwrap();
    for _ in 0..10 {
        let followed = tracker.update(&frame).unwrap().unwrap();
        for (a, b) in found.landmarks.iter().zip(followed.landmarks) {
            // The hand is about 200 px tall in this image.
            assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 12.0, "{a:?} {b:?}");
        }
    }
    frame.rgba.fill(0);
    assert!(tracker.update(&frame).unwrap().is_none());
}
