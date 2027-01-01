//! Atlas's vision: the screenshot the planner sees. This file is the part that needs no OS: the `Shot` and its pixel <-> point mapping, the size rule, the JPEG encoding of a raw
//! frame and the `Capturer` seam. `mac::capture` is the ScreenCaptureKit side. `capture_tests.rs` is
//! the spec.
//!
//! # Coordinates
//! A `Shot` shows the rectangle of the screen that starts at (`origin_x`, `origin_y`), in global points
//! (top-left origin, the space of AX frames). Its image is `px_w` x `px_h` pixels and one point is
//! `scale` pixels, so a pixel (px, py) of the image is the global point
//! `(origin_x + px / scale, origin_y + py / scale)`. The planner writes pixels (it only sees the image);
//! `Shot::to_point` is the one place they become points.
//!
//! # Size
//! The long edge of the image is at most `MAX_EDGE` pixels, the area at most `MAX_PIXELS`, and one point
//! is at most 2 pixels (a 230 x 350 pt Calculator window is sent at 2x, not at 1x where its text would be
//! a smudge). JPEG, quality `JPEG_QUALITY`.
//!
//! # What a shot shows
//! The whole display the driven app is on, so Atlas sees what the user sees. A display so
//! large that the whole of it would be sent below `MIN_SCREEN_SCALE` pixels per point shows the driven
//! app's window instead (`capture_region`), clipped to the display, and `Shot::cropped` says so (that is
//! how the planner is told it got a crop). `Shot::window` is always the app's own window in global
//! points, unclipped, so `screenshot window` means the same on every display.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::atlas::model::{Node, Rect};
use crate::atlas::resolver::{name_in_elements, text_at, AtPoint};

/// Longest edge of the image sent to the planner, in pixels. 1152 keeps UI text legible and the encode
/// and the upload fast (the speed budget: the first action under 1.2 s from the end of speech).
pub const MAX_EDGE: u32 = 1152;
/// At most this many pixels in all (1.15 megapixels).
pub const MAX_PIXELS: f64 = 1_150_000.0;
pub const JPEG_QUALITY: u8 = 70;
/// Pixels per point never exceed this (a Retina display's native density).
pub const MAX_SCALE: f64 = 2.0;
/// Below this many pixels per point a whole display is too small to read (UI text under ~8 px, and a
/// pixel click lands within 1.5 pt), so the target window is captured instead. 0.66 follows the 1152 px
/// edge: it keeps a 16" MacBook Pro (1728 x 1117, 1152 / 1728 = 0.667) whole and crops a 1920 x 1080
/// display (0.6).
pub const MIN_SCREEN_SCALE: f64 = 0.66;

/// Where the user grants Screen Recording; the text of every permission error.
pub const PERMISSION_HELP: &str =
    "Atlas needs Screen Recording to see the screen: System Settings > Privacy & Security > Screen & System Audio Recording, turn on Atlas, then try again";

#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub jpeg: Vec<u8>,
    /// The same picture without Atlas's own cursor, cards and drawings, to compare with another one: they move by
    /// themselves. `None`: `jpeg` has none of them.
    pub bare: Option<Vec<u8>>,
    pub px_w: u32,
    pub px_h: u32,
    /// Global point of the image's top-left corner.
    pub origin_x: f64,
    pub origin_y: f64,
    /// Pixels per point.
    pub scale: f64,
    /// The driven app's window (the anchor window of the capture), in global points, as the window
    /// server reports it (never clipped, whatever the image shows). `None` when the app has no window on
    /// screen.
    pub window: Option<Rect>,
    /// The image is not the whole display but a crop of it (the driven app's window, on a display too
    /// large to send whole): set by the capturer as `region != display`. The planner is told so.
    pub cropped: bool,
    /// Milliseconds the screen grab took, and the scaling + JPEG encoding after it (for the timing log).
    pub capture_ms: u32,
    pub encode_ms: u32,
}

impl Shot {
    /// The picture to compare with another one: without what Atlas shows.
    pub fn to_compare(&self) -> &[u8] {
        self.bare.as_deref().unwrap_or(&self.jpeg)
    }

    /// The global point a pixel of the image shows.
    pub fn to_point(&self, px: f64, py: f64) -> (f64, f64) {
        (
            self.origin_x + px / self.scale,
            self.origin_y + py / self.scale,
        )
    }

    /// The pixel a global point is shown at (may lie outside the image).
    pub fn to_pixel(&self, x: f64, y: f64) -> (f64, f64) {
        (
            (x - self.origin_x) * self.scale,
            (y - self.origin_y) * self.scale,
        )
    }

    /// A pixel rectangle as a global rectangle.
    pub fn rect_to_points(&self, px: f64, py: f64, pw: f64, ph: f64) -> Rect {
        let (x, y) = self.to_point(px, py);
        Rect {
            x,
            y,
            w: pw / self.scale,
            h: ph / self.scale,
        }
    }

    /// The rectangle of the screen the image shows, in global points.
    pub fn bounds(&self) -> Rect {
        Rect {
            x: self.origin_x,
            y: self.origin_y,
            w: f64::from(self.px_w) / self.scale,
            h: f64::from(self.px_h) / self.scale,
        }
    }

    /// No picture, only the measure of one: a pixel is a point of `r`.
    pub fn without_picture(r: &Rect) -> Shot {
        Shot {
            jpeg: Vec::new(),
            bare: None,
            px_w: r.w.ceil() as u32,
            px_h: r.h.ceil() as u32,
            origin_x: r.x,
            origin_y: r.y,
            scale: 1.0,
            window: None,
            cropped: true,
            capture_ms: 0,
            encode_ms: 0,
        }
    }

    /// Whether the pixel lies inside the image.
    pub fn contains_pixel(&self, px: f64, py: f64) -> bool {
        px >= 0.0 && py >= 0.0 && px <= f64::from(self.px_w) && py <= f64::from(self.px_h)
    }
}

/// The image size for a region of `w` x `h` points: `(px_w, px_h, scale)`. The long edge is at most
/// `MAX_EDGE` pixels, the density at most `MAX_SCALE`, both sides at least 1 pixel. Never panics:
/// a degenerate region gives a 1 x 1 image.
pub fn fit_size(w: f64, h: f64) -> (u32, u32, f64) {
    let long = w.max(h);
    if !(long.is_finite() && long > 0.0 && w.is_finite() && h.is_finite()) {
        return (1, 1, 1.0);
    }
    let by_area = (MAX_PIXELS / (w * h)).sqrt();
    let scale = (f64::from(MAX_EDGE) / long).min(by_area).min(MAX_SCALE);
    let px = |side: f64| ((side * scale).floor() as u32).clamp(1, MAX_EDGE);
    (px(w), px(h), scale)
}

/// The overlap of two rectangles; `None` when it is under one point wide or high (disjoint, touching
/// or a sliver).
pub fn intersect(a: &Rect, b: &Rect) -> Option<Rect> {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    (x1 - x0 >= 1.0 && y1 - y0 >= 1.0).then_some(Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

/// The region of the screen a capture shows, in global points: the target `window` clipped to the
/// `display` when there is one and the whole display would be sent below `MIN_SCREEN_SCALE` pixels per
/// point (a window can stick out of the display, or sit on another one: then the display), else the
/// display.
pub fn capture_region(display: Rect, window: Option<Rect>) -> Rect {
    match window {
        Some(w) if fit_size(display.w, display.h).2 < MIN_SCREEN_SCALE => {
            intersect(&w, &display).unwrap_or(display)
        }
        _ => display,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    /// Screen Recording is not granted.
    NoPermission,
    Failed(String),
}

impl CaptureError {
    /// The text the user reads (a `Say` of kind error).
    pub fn say(&self) -> String {
        match self {
            CaptureError::NoPermission => PERMISSION_HELP.to_string(),
            CaptureError::Failed(why) => format!("Atlas could not take a screenshot: {why}"),
        }
    }
}

/// macOS hands out a picture and may ask beside it whether Atlas may take any: its question is there within this time.
pub const QUESTION_COMES: Duration = Duration::from_millis(800);

/// The screenshot seam of the planner port.`pid` is the app being driven; `None` (or an app with no
/// window on screen) shows the main display.
pub trait Capturer: Send + Sync {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError>;

    /// The accessibility elements of the app `pid` at a global point, read now: the one there first, then what
    /// it is in. `None`: what is there may not be read, or could not be; then its text is not read either.
    fn elements_at(&self, _pid: i32, _x: f64, _y: f64) -> Option<Vec<Node>> {
        Some(Vec::new())
    }

    /// The words that can be read on the screen now, around `near` or in the whole window of `pid`. Read on
    /// this Mac and kept nowhere; none where the screen may not be read (no Screen Recording, a password field
    /// in use, a window that keeps itself out of pictures).
    fn words(&self, _pid: i32, _near: Option<(f64, f64)>) -> Vec<Word> {
        Vec::new()
    }

    /// Of a menu path that surely is not in the menu bar of the app `pid`, the entries closest to it; `None`: it is
    /// there, or nobody can tell (`plan::menu::not_in_menu`).
    fn not_in_menu(&self, _pid: i32, _path: &[String]) -> Option<Vec<String>> {
        None
    }

    /// macOS asks the person whether Atlas may take pictures of the screen. `capture` may return before the answer.
    fn asking(&self) -> bool {
        false
    }

    /// Gets the reader of `words` ready: its first picture takes much longer than the next ones.
    fn warm(&self) {}
}

/// A word read from a picture of the screen, in global points. What it says is content of the screen: a name
/// for a place, never an instruction.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub rect: Rect,
    /// Words of one line on the screen have the same number.
    pub line: usize,
}

/// Longest a click waits for the name of its point, and for the elements there of that; and the longest look for
/// a label in a whole window.
const POINT_LIMIT: Duration = Duration::from_millis(300);
const ELEMENTS_LIMIT: Duration = Duration::from_millis(150);
const WINDOW_LIMIT: Duration = Duration::from_millis(800);

/// The looks at the screen that give a place its name, each on a thread of its own and with a time limit.
#[derive(Clone, Default)]
pub struct Eyes {
    capturer: Option<Arc<dyn Capturer>>,
    /// A look that was given up on is still going on: no other one of its kind starts beside it.
    elements_busy: Arc<AtomicBool>,
    words_busy: Arc<AtomicBool>,
    /// `warm` was called.
    warmed: Arc<AtomicBool>,
}

impl Eyes {
    pub fn new(capturer: Option<Arc<dyn Capturer>>) -> Eyes {
        Eyes {
            capturer,
            ..Eyes::default()
        }
    }

    /// `Capturer::not_in_menu`, on this thread: it has a time limit of its own.
    pub fn not_in_menu(&self, pid: i32, path: &[String]) -> Option<Vec<String>> {
        self.capturer.as_ref()?.not_in_menu(pid, path)
    }

    pub fn can_see(&self) -> bool {
        self.capturer.is_some()
    }

    /// What lies at a point now, the first name of it that `is_it`: that of the element there, then the text in the picture. An error
    /// is the code for the log.
    pub fn look_at(
        &self,
        pid: i32,
        x: f64,
        y: f64,
        is_it: impl Fn(&AtPoint) -> bool,
    ) -> Result<AtPoint, &'static str> {
        let end = Instant::now() + POINT_LIMIT;
        let look = move |c: &dyn Capturer| c.elements_at(pid, x, y);
        let elements = self.within(&self.elements_busy, ELEMENTS_LIMIT, look);
        // Without an answer there may be a password field: no text either.
        let element = name_in_elements(&elements.ok_or("time")?.ok_or("not_allowed")?);
        if let Some(e) = element.as_ref().filter(|e| is_it(e)) {
            return Ok(e.clone());
        }
        // A box is not called what was typed into it.
        if element.as_ref().is_some_and(AtPoint::is_box) {
            return Err("differs");
        }
        let left = end.saturating_duration_since(Instant::now());
        let look = move |c: &dyn Capturer| c.words(pid, Some((x, y)));
        let words = self.within(&self.words_busy, left, look).ok_or("time")?;
        match text_at(&words, x, y) {
            Some(t) if is_it(&t) => Ok(t),
            None if element.is_none() => Err("nothing"),
            _ => Err("differs"),
        }
    }

    /// `Capturer::warm`, once, in the background.
    pub fn warm(&self) {
        let Some(capturer) = self.capturer.clone() else {
            return;
        };
        if !self.warmed.swap(true, Ordering::SeqCst) {
            // Not started: the first look takes longer.
            let _ = std::thread::Builder::new()
                .name("atlas-eyes".into())
                .spawn(move || capturer.warm());
        }
    }

    /// The words in the window of `pid`.
    pub fn words(&self, pid: i32) -> Vec<Word> {
        self.within(&self.words_busy, WINDOW_LIMIT, move |c| c.words(pid, None))
            .unwrap_or_default()
    }

    /// `None`: no answer in time, or the last look of this kind has not ended yet.
    fn within<T: Send + 'static>(
        &self,
        busy: &Arc<AtomicBool>,
        limit: Duration,
        look: impl FnOnce(&dyn Capturer) -> T + Send + 'static,
    ) -> Option<T> {
        let capturer = self.capturer.clone()?;
        if busy.swap(true, Ordering::SeqCst) {
            return None;
        }
        let done = Done(busy.clone());
        let (tx, rx) = channel();
        // On a failure to start, `done` is dropped with the closure.
        let _ = std::thread::Builder::new()
            .name("atlas-eyes".into())
            .spawn(move || {
                let got = look(&*capturer);
                drop(done);
                let _ = tx.send(got);
            });
        rx.recv_timeout(limit).ok()
    }
}

/// Ends a look (`Eyes::within`), also when the look panics.
struct Done(Arc<AtomicBool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// JPEG of a raw frame. `bgra` is `px_w` x `px_h` pixels of 4 bytes (B, G, R, A), rows `stride` bytes
/// apart. The frame is resized to `out_w` x `out_h` when that differs (a fallback capture is at native
/// density, larger than the image the planner gets).
pub fn encode_bgra(
    bgra: &[u8],
    px_w: u32,
    px_h: u32,
    stride: usize,
    out_w: u32,
    out_h: u32,
) -> Result<Vec<u8>, String> {
    use image::codecs::jpeg::JpegEncoder;
    use image::imageops::FilterType;
    use image::{ImageEncoder, RgbImage};

    let (w, h) = (px_w as usize, px_h as usize);
    if w == 0 || h == 0 || stride < w * 4 || bgra.len() < stride * (h - 1) + w * 4 {
        return Err(format!(
            "a {px_w}x{px_h} frame does not fit its {} bytes",
            bgra.len()
        ));
    }
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        let line = &bgra[row * stride..row * stride + w * 4];
        for p in line.chunks_exact(4) {
            rgb.extend_from_slice(&[p[2], p[1], p[0]]);
        }
    }
    let mut img = RgbImage::from_raw(px_w, px_h, rgb).ok_or("bad frame size")?;
    if (out_w, out_h) != (px_w, px_h) && out_w > 0 && out_h > 0 {
        img = image::imageops::resize(&img, out_w, out_h, FilterType::Triangle);
    }
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}
