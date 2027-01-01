// Vision: the Shot mapping, the size rule and the JPEG encoding (`capture.rs`).

use proptest::prelude::*;

use crate::atlas::capture::*;

fn shot(origin: (f64, f64), scale: f64) -> Shot {
    Shot {
        jpeg: vec![],
        bare: None,
        px_w: 1000,
        px_h: 500,
        origin_x: origin.0,
        origin_y: origin.1,
        scale,
        window: None,
        cropped: false,
        capture_ms: 0,
        encode_ms: 0,
    }
}

#[test]
fn a_pixel_is_origin_plus_pixel_over_scale() {
    let s = shot((100.0, 50.0), 2.0);
    assert_eq!(s.to_point(0.0, 0.0), (100.0, 50.0));
    assert_eq!(s.to_point(400.0, 200.0), (300.0, 150.0));
    // A display to the left of the primary has a negative origin.
    let s = shot((-1440.0, -200.0), 0.5);
    assert_eq!(s.to_point(100.0, 100.0), (-1240.0, 0.0));
}

#[test]
fn a_pixel_rect_is_a_point_rect() {
    let r = shot((10.0, 20.0), 2.0).rect_to_points(100.0, 40.0, 60.0, 30.0);
    assert_eq!((r.x, r.y, r.w, r.h), (60.0, 40.0, 30.0, 15.0));
}

#[test]
fn bounds_cover_the_image() {
    let b = shot((10.0, 20.0), 2.0).bounds();
    assert_eq!((b.x, b.y, b.w, b.h), (10.0, 20.0, 500.0, 250.0));
}

proptest! {
    #[test]
    fn pixel_and_point_round_trip(ox in -5000.0f64..5000.0, oy in -5000.0f64..5000.0, scale in 0.1f64..2.0, px in 0.0f64..1280.0, py in 0.0f64..1280.0) {
        let s = shot((ox, oy), scale);
        let (x, y) = s.to_point(px, py);
        let (bx, by) = s.to_pixel(x, y);
        prop_assert!((bx - px).abs() < 1e-6 && (by - py).abs() < 1e-6);
    }

    #[test]
    fn fit_size_never_exceeds_the_cap_and_never_panics(w in -10.0f64..20000.0, h in -10.0f64..20000.0) {
        let (pw, ph, scale) = fit_size(w, h);
        prop_assert!(pw >= 1 && ph >= 1 && pw <= MAX_EDGE && ph <= MAX_EDGE);
        prop_assert!(scale > 0.0 && scale <= MAX_SCALE);
    }
}

#[test]
fn a_big_window_is_scaled_to_the_long_edge() {
    // The long edge is 1152 px: a smaller image is a smaller message and a faster first token, and UI
    // text stays legible at 0.4 px per point and up.
    assert_eq!(MAX_EDGE, 1152);
    let (w, h, scale) = fit_size(2880.0, 1800.0);
    assert_eq!((w, h), (1152, 720));
    assert!((scale - 1152.0 / 2880.0).abs() < 1e-9);
    // The area cap binds for a squarer window than the edge cap alone would allow.
    let (w, h, _) = fit_size(2000.0, 1800.0);
    assert!(u64::from(w) * u64::from(h) <= 1_150_000, "{w}x{h}");
    // A wide strip is held by the edge cap.
    let (w, h, _) = fit_size(4000.0, 400.0);
    assert_eq!((w, h), (1152, 115));
}

#[test]
fn the_screen_floor_still_keeps_a_16_inch_laptop_whole_and_crops_a_1080p_display() {
    // At a 1152 px edge a 1728-point display is 0.667 px per point, so a floor of 0.70 would crop
    // 16" MacBooks to the target window. `MIN_SCREEN_SCALE` follows the edge: 1152 / 1728 stays
    // whole, 1152 / 1920 (0.6) is still too small to read whole.
    let floor = std::hint::black_box(MIN_SCREEN_SCALE);
    assert!(floor <= 1152.0 / 1728.0, "{floor}");
    assert!(floor > 1152.0 / 1920.0, "{floor}");
}

#[test]
fn a_small_window_is_sent_at_two_pixels_per_point() {
    let (w, h, scale) = fit_size(230.0, 350.0);
    assert_eq!((w, h, scale), (460, 700, 2.0));
}

#[test]
fn a_degenerate_region_is_one_pixel() {
    assert_eq!(fit_size(0.0, 0.0), (1, 1, 1.0));
    assert_eq!(fit_size(f64::NAN, 10.0), (1, 1, 1.0));
    assert_eq!(fit_size(-5.0, 10.0).0, 1);
}

#[test]
fn the_permission_error_names_the_settings_path() {
    let t = CaptureError::NoPermission.say();
    assert!(t.contains("System Settings") && t.contains("Screen"), "{t}");
    assert!(CaptureError::Failed("boom".into()).say().contains("boom"));
}

#[test]
fn bgra_becomes_a_jpeg_of_the_output_size() {
    // 4x2 frame with a stride wider than the row; left half red, right half blue (BGRA bytes).
    let mut frame = vec![0u8; 20 * 2];
    for row in 0..2 {
        for x in 0..4 {
            let p = row * 20 + x * 4;
            let (b, g, r) = if x < 2 { (0, 0, 255) } else { (255, 0, 0) };
            frame[p..p + 4].copy_from_slice(&[b, g, r, 255]);
        }
    }
    let jpeg = encode_bgra(&frame, 4, 2, 20, 8, 4).unwrap();
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "a JPEG starts with SOI");
    let img = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
        .unwrap()
        .to_rgb8();
    assert_eq!((img.width(), img.height()), (8, 4));
    let (l, r) = (img.get_pixel(1, 2), img.get_pixel(6, 2));
    assert!(l[0] > 200 && l[2] < 60, "left is red: {l:?}");
    assert!(r[2] > 200 && r[0] < 60, "right is blue: {r:?}");
}

#[test]
fn a_frame_that_does_not_fit_its_bytes_is_an_error_not_a_panic() {
    assert!(encode_bgra(&[0; 8], 4, 2, 16, 4, 2).is_err());
    assert!(encode_bgra(&[], 0, 0, 0, 1, 1).is_err());
    assert!(
        encode_bgra(&[0; 64], 4, 2, 8, 4, 2).is_err(),
        "stride smaller than a row"
    );
}

// ---- what a screenshot shows: the whole display, or the target window on a display too large for it
// The whole display is the default (it is what the user sees), but `fit_size` of a 2560x1440 display
// is 0.5 px per point: UI text is ~5 px and a pixel click lands within 2 pt. Below `MIN_SCREEN_SCALE`
// the target window is captured instead (`capture_region`).

fn rect(x: f64, y: f64, w: f64, h: f64) -> crate::atlas::model::Rect {
    crate::atlas::model::Rect { x, y, w, h }
}

#[test]
fn a_laptop_display_is_captured_whole_even_with_a_window() {
    // MacBook Pro 14" default scaled resolution: 1152 / 1512 = 0.76 px per point.
    let display = rect(0.0, 0.0, 1512.0, 982.0);
    let window = rect(200.0, 120.0, 900.0, 600.0);
    assert_eq!(capture_region(display, Some(window)), display);
    assert_eq!(capture_region(display, None), display);
}

#[test]
fn a_big_display_with_a_target_window_captures_the_window() {
    // 2560 x 1440 is 0.5 px per point, 1920 x 1080 is 0.67, an ultrawide 0.37: all under the floor.
    let window = rect(300.0, 200.0, 1100.0, 800.0);
    for (w, h) in [
        (2560.0, 1440.0),
        (1920.0, 1080.0),
        (3440.0, 1440.0),
        (3840.0, 2160.0),
    ] {
        let display = rect(0.0, 0.0, w, h);
        assert_eq!(
            capture_region(display, Some(window)),
            window,
            "{w}x{h} is too large to read at one picture"
        );
    }
}

#[test]
fn a_big_display_with_no_target_window_is_captured_whole() {
    // Nothing to crop to: the whole display, never a failure and never an empty region.
    let display = rect(0.0, 0.0, 2560.0, 1440.0);
    assert_eq!(capture_region(display, None), display);
}

#[test]
fn a_16_inch_laptop_with_no_window_is_captured_whole() {
    let display = rect(0.0, 0.0, 1728.0, 1117.0);
    assert_eq!(capture_region(display, None), display);
}

#[test]
fn the_region_keeps_the_global_coordinates_of_a_display_that_is_not_the_main_one() {
    // A second display to the left has a negative origin; the window sits on it. Both answers are in
    // global points, unchanged (the mapping of a shot's pixels depends on it).
    let display = rect(-2560.0, -200.0, 2560.0, 1440.0);
    let window = rect(-2000.0, 0.0, 1000.0, 700.0);
    assert_eq!(capture_region(display, Some(window)), window);
    assert_eq!(capture_region(display, None), display);
    let small = rect(-1512.0, 0.0, 1512.0, 982.0);
    assert_eq!(
        capture_region(small, Some(rect(-1000.0, 50.0, 500.0, 400.0))),
        small
    );
}

// The window crop is clipped to the display, and a 16" laptop with a window open still gets the whole
// display. `intersect` (in `capture.rs`) gives the overlap, `None` when it is under 1 pt wide or high.

#[test]
fn a_16_inch_laptop_with_a_window_is_captured_whole() {
    // A 1728 x 1117 display is above the floor: the whole display, window or not.
    let display = rect(0.0, 0.0, 1728.0, 1117.0);
    for window in [
        rect(100.0, 80.0, 900.0, 700.0),
        rect(0.0, 0.0, 1728.0, 1117.0),
        rect(1500.0, 900.0, 600.0, 500.0),
    ] {
        assert_eq!(capture_region(display, Some(window)), display, "{window:?}");
    }
}

#[test]
fn a_window_sticking_out_of_a_big_display_is_clipped_to_it() {
    // A window can reach past the display (dragged half off the edge): the crop must not ask for
    // pixels the display does not have.
    let display = rect(0.0, 0.0, 2560.0, 1440.0);
    let cases = [
        // Sticks out at the right and the bottom.
        (
            rect(2000.0, 1000.0, 1100.0, 800.0),
            rect(2000.0, 1000.0, 560.0, 440.0),
        ),
        // Sticks out at the left and the top (negative origin on this display).
        (
            rect(-300.0, -100.0, 1000.0, 700.0),
            rect(0.0, 0.0, 700.0, 600.0),
        ),
        // Bigger than the display on every side.
        (rect(-50.0, -50.0, 3000.0, 2000.0), display),
        // Inside: unchanged.
        (
            rect(300.0, 200.0, 1100.0, 800.0),
            rect(300.0, 200.0, 1100.0, 800.0),
        ),
    ];
    for (window, want) in cases {
        assert_eq!(capture_region(display, Some(window)), want, "{window:?}");
    }
}

#[test]
fn a_window_on_another_display_falls_back_to_the_whole_display() {
    // The window shares no area with the display being captured (it is on the other monitor): nothing
    // to crop to, so the display, never an empty or off-screen region.
    let display = rect(0.0, 0.0, 2560.0, 1440.0);
    assert_eq!(
        capture_region(display, Some(rect(3000.0, 100.0, 800.0, 600.0))),
        display
    );
    assert_eq!(
        capture_region(display, Some(rect(-900.0, 100.0, 800.0, 600.0))),
        display
    );
    // Touching along an edge is no overlap either.
    assert_eq!(
        capture_region(display, Some(rect(2560.0, 0.0, 800.0, 600.0))),
        display
    );
}

#[test]
fn a_clipped_window_keeps_the_global_origin_of_a_display_that_is_not_the_main_one() {
    let display = rect(-2560.0, -200.0, 2560.0, 1440.0);
    let window = rect(-300.0, 900.0, 800.0, 600.0);
    assert_eq!(
        capture_region(display, Some(window)),
        rect(-300.0, 900.0, 300.0, 340.0)
    );
}

#[test]
fn intersect_is_the_overlap_and_none_for_a_sliver() {
    let d = rect(0.0, 0.0, 100.0, 100.0);
    let got = intersect(&rect(50.0, -10.0, 100.0, 40.0), &d).expect("overlap");
    assert_eq!((got.x, got.y, got.w, got.h), (50.0, 0.0, 50.0, 30.0));
    // Symmetric.
    let back = intersect(&d, &rect(50.0, -10.0, 100.0, 40.0)).expect("overlap");
    assert_eq!(got, back);
    // One inside the other: the inner one.
    assert_eq!(
        intersect(&rect(10.0, 10.0, 20.0, 20.0), &d),
        Some(rect(10.0, 10.0, 20.0, 20.0))
    );
    assert_eq!(intersect(&d, &d), Some(d));
    // Disjoint, touching, and a sliver under one point on either axis.
    assert_eq!(intersect(&rect(200.0, 0.0, 10.0, 10.0), &d), None);
    assert_eq!(intersect(&rect(100.0, 0.0, 10.0, 10.0), &d), None);
    assert_eq!(intersect(&rect(99.5, 0.0, 10.0, 10.0), &d), None);
    assert_eq!(intersect(&rect(0.0, 99.5, 10.0, 10.0), &d), None);
    // Exactly one point is enough.
    assert_eq!(
        intersect(&rect(99.0, 0.0, 10.0, 10.0), &d),
        Some(rect(99.0, 0.0, 1.0, 10.0))
    );
    // Negative coordinates: -60..-10 against -100..-30 overlap on -60..-30, 30 points each way.
    assert_eq!(
        intersect(
            &rect(-60.0, -60.0, 50.0, 50.0),
            &rect(-100.0, -100.0, 70.0, 70.0)
        ),
        Some(rect(-60.0, -60.0, 30.0, 30.0))
    );
}

proptest! {
    #[test]
    fn the_region_is_the_display_or_the_window_clipped_to_it_by_the_scale_rule(
        dw in 400.0f64..8000.0, dh in 300.0f64..5000.0,
        wx in -500.0f64..9000.0, wy in -500.0f64..6000.0, ww in 100.0f64..1500.0, wh in 100.0f64..1000.0,
        has_window in any::<bool>(),
    ) {
        let display = rect(0.0, 0.0, dw, dh);
        let window = rect(wx, wy, ww, wh);
        let got = capture_region(display, has_window.then_some(window));
        let (_, _, whole_scale) = fit_size(dw, dh);
        // The oracle, written out: the overlap of the two rectangles when it is at least a point
        // wide and high, else the display.
        let (x0, y0) = (wx.max(0.0), wy.max(0.0));
        let (x1, y1) = ((wx + ww).min(dw), (wy + wh).min(dh));
        let clipped = if x1 - x0 >= 1.0 && y1 - y0 >= 1.0 {
            rect(x0, y0, x1 - x0, y1 - y0)
        } else {
            display
        };
        if has_window && whole_scale < MIN_SCREEN_SCALE {
            prop_assert_eq!(got, clipped);
        } else {
            prop_assert_eq!(got, display);
        }
        // Whatever the answer, it never leaves the display.
        prop_assert!(got.x >= 0.0 && got.y >= 0.0 && got.x + got.w <= dw + 1e-9 && got.y + got.h <= dh + 1e-9);
    }
}

// ---- looks at the screen that give a place its name

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::atlas::model::{Node, Rect};

/// Reads one word, after `ms` milliseconds.
struct Slow {
    ms: u64,
    looks: AtomicU64,
}

impl Slow {
    fn eyes(ms: u64) -> (Eyes, Arc<Slow>) {
        let c = Arc::new(Slow {
            ms,
            looks: AtomicU64::new(0),
        });
        (Eyes::new(Some(c.clone())), c)
    }
}

impl Capturer for Slow {
    fn capture(&self, _: Option<i32>) -> Result<Shot, CaptureError> {
        Err(CaptureError::NoPermission)
    }

    fn words(&self, _: i32, _: Option<(f64, f64)>) -> Vec<Word> {
        self.looks.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(self.ms));
        vec![Word {
            text: "Save".into(),
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 30.0,
                h: 12.0,
            },
            line: 0,
        }]
    }
}

#[test]
fn a_look_in_time_is_answered() {
    let (eyes, _) = Slow::eyes(0);
    assert_eq!(eyes.words(1)[0].text, "Save");
    assert_eq!(eyes.words(1).len(), 1, "and the next one too");
    assert!(Eyes::default().words(1).is_empty());
}

/// `elements`: what the look at the elements answers after `ms`; the text is always "hunter2".
struct Look {
    ms: u64,
    elements: Option<Vec<Node>>,
    warmed: AtomicU64,
}

impl Capturer for Look {
    fn capture(&self, _: Option<i32>) -> Result<Shot, CaptureError> {
        Err(CaptureError::NoPermission)
    }

    fn elements_at(&self, _: i32, _: f64, _: f64) -> Option<Vec<Node>> {
        std::thread::sleep(Duration::from_millis(self.ms));
        self.elements.clone()
    }

    fn words(&self, _: i32, _: Option<(f64, f64)>) -> Vec<Word> {
        std::thread::sleep(Duration::from_millis(self.ms));
        vec![Word {
            text: "hunter2".into(),
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 50.0,
                h: 12.0,
            },
            line: 0,
        }]
    }

    fn warm(&self) {
        self.warmed.fetch_add(1, Ordering::SeqCst);
    }
}

fn look(ms: u64, elements: Option<Vec<Node>>) -> (Eyes, Arc<Look>) {
    let c = Arc::new(Look {
        ms,
        elements,
        warmed: AtomicU64::new(0),
    });
    (Eyes::new(Some(c.clone())), c)
}

#[test]
fn no_text_is_read_where_the_element_is_not_known() {
    // A password field may be there: one that was not read in time, and one that must not be read.
    assert!(look(0, Some(vec![]))
        .0
        .look_at(1, 5.0, 5.0, |_| true)
        .ok()
        .is_some());
    assert_eq!(look(0, None).0.look_at(1, 5.0, 5.0, |_| true).ok(), None);
    // The log tells why.
    let why = |ms, elements, is_it| {
        let eyes = look(ms, elements).0;
        eyes.look_at(1, 5.0, 5.0, |_| is_it).err()
    };
    assert_eq!(why(0, None, true), Some("not_allowed"));
    assert_eq!(why(200, Some(vec![]), true), Some("time"));
    assert_eq!(why(0, Some(vec![]), false), Some("differs"));
    assert_eq!(why(0, Some(vec![]), true), None);
    assert_eq!(
        look(200, Some(vec![]))
            .0
            .look_at(1, 5.0, 5.0, |_| true)
            .ok(),
        None
    );
}

#[test]
fn both_looks_at_a_point_share_one_time_limit() {
    struct Both;
    impl Capturer for Both {
        fn capture(&self, _: Option<i32>) -> Result<Shot, CaptureError> {
            Err(CaptureError::NoPermission)
        }
        fn elements_at(&self, _: i32, _: f64, _: f64) -> Option<Vec<Node>> {
            std::thread::sleep(Duration::from_millis(100));
            Some(vec![])
        }
        fn words(&self, _: i32, _: Option<(f64, f64)>) -> Vec<Word> {
            std::thread::sleep(Duration::from_millis(5_000));
            vec![]
        }
    }
    let mut took = (0..3).map(|_| {
        let eyes = Eyes::new(Some(Arc::new(Both)));
        let began = Instant::now();
        assert_eq!(eyes.look_at(1, 5.0, 5.0, |_| true).ok(), None);
        began.elapsed().as_millis()
    });
    // Once out of three: other tests run beside this one.
    assert!(took.any(|ms| (250..400).contains(&ms)));
}

#[test]
fn a_text_that_is_still_being_read_does_not_stop_the_look_at_an_element() {
    struct Hangs(Node);
    impl Capturer for Hangs {
        fn capture(&self, _: Option<i32>) -> Result<Shot, CaptureError> {
            Err(CaptureError::NoPermission)
        }
        fn elements_at(&self, _: i32, x: f64, _: f64) -> Option<Vec<Node>> {
            Some(if x > 100.0 {
                vec![self.0.clone()]
            } else {
                vec![]
            })
        }
        fn words(&self, _: i32, _: Option<(f64, f64)>) -> Vec<Word> {
            std::thread::sleep(Duration::from_millis(3_000));
            vec![]
        }
    }
    let button = crate::atlas::fakes::FakeDesktop::mail().snapshot(1).nodes[2].clone();
    let eyes = Eyes::new(Some(Arc::new(Hangs(button))));
    assert_eq!(eyes.look_at(1, 5.0, 5.0, |_| true).ok(), None);
    assert_eq!(
        eyes.look_at(1, 200.0, 5.0, |_| true)
            .ok()
            .map(|n| n.name)
            .as_deref(),
        Some("Reply")
    );
}

#[test]
fn the_reader_is_warmed_up_once() {
    let (eyes, c) = look(0, None);
    eyes.warm();
    eyes.clone().warm();
    let end = Instant::now() + Duration::from_secs(10);
    while c.warmed.load(Ordering::SeqCst) == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(c.warmed.load(Ordering::SeqCst), 1);
}

#[test]
fn a_look_that_takes_too_long_is_given_up_and_no_other_starts_beside_it() {
    let (eyes, c) = Slow::eyes(1_500);
    let began = Instant::now();
    assert!(eyes.words(1).is_empty());
    assert!(eyes.words(1).is_empty());
    assert!(began.elapsed() < Duration::from_millis(1_200));
    assert_eq!(c.looks.load(Ordering::SeqCst), 1);
    let end = Instant::now() + Duration::from_secs(10);
    while eyes.words(1).is_empty() && c.looks.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < end, "it looks again once that one ended");
        std::thread::sleep(Duration::from_millis(50));
    }
}
