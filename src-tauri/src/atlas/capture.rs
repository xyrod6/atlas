//! The screenshot the planner sees, the part that needs no OS (`mac::capture` is the ScreenCaptureKit side). The
//! planner writes pixels of that image, and `Shot::to_point` is the one place they become global points.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::atlas::model::{Node, Rect};
use crate::atlas::resolver::{name_in_elements, text_at, AtPoint};

/// 1152 px keeps UI text legible and the upload fast (budget: first action under 1.2 s from the end of speech).
pub const MAX_EDGE: u32 = 1152;
pub const MAX_PIXELS: f64 = 1_150_000.0;
pub const JPEG_QUALITY: u8 = 70;
/// A Retina display's native density.
pub const MAX_SCALE: f64 = 2.0;
/// Below this many pixels per point UI text is under ~8 px, so the target window is captured instead.
/// 0.66 keeps a 16" MacBook Pro (0.667) whole and crops a 1920 x 1080 display (0.6).
pub const MIN_SCREEN_SCALE: f64 = 0.66;

pub const PERMISSION_HELP: &str =
    "Atlas needs Screen Recording to see the screen: System Settings > Privacy & Security > Screen & System Audio Recording, turn on Atlas, then try again";

#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub jpeg: Vec<u8>,
    /// Without Atlas's own cursor and cards, which move by themselves. `None`: `jpeg` has none of them.
    pub bare: Option<Vec<u8>>,
    pub px_w: u32,
    pub px_h: u32,
    /// Global point of the image's top-left corner.
    pub origin_x: f64,
    pub origin_y: f64,
    /// Pixels per point.
    pub scale: f64,
    /// The driven app's window in global points, never clipped.
    pub window: Option<Rect>,
    /// A crop of the display; the planner is told so.
    pub cropped: bool,
    pub capture_ms: u32,
    pub encode_ms: u32,
}

impl Shot {
    pub fn to_compare(&self) -> &[u8] {
        self.bare.as_deref().unwrap_or(&self.jpeg)
    }

    pub fn to_point(&self, px: f64, py: f64) -> (f64, f64) {
        (
            self.origin_x + px / self.scale,
            self.origin_y + py / self.scale,
        )
    }

    /// May lie outside the image.
    pub fn to_pixel(&self, x: f64, y: f64) -> (f64, f64) {
        (
            (x - self.origin_x) * self.scale,
            (y - self.origin_y) * self.scale,
        )
    }

    pub fn rect_to_points(&self, px: f64, py: f64, pw: f64, ph: f64) -> Rect {
        let (x, y) = self.to_point(px, py);
        Rect {
            x,
            y,
            w: pw / self.scale,
            h: ph / self.scale,
        }
    }

    pub fn bounds(&self) -> Rect {
        Rect {
            x: self.origin_x,
            y: self.origin_y,
            w: f64::from(self.px_w) / self.scale,
            h: f64::from(self.px_h) / self.scale,
        }
    }

    /// No picture, only its measure: a pixel is a point of `r`.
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

    pub fn contains_pixel(&self, px: f64, py: f64) -> bool {
        px >= 0.0 && py >= 0.0 && px <= f64::from(self.px_w) && py <= f64::from(self.px_h)
    }
}

/// `(px_w, px_h, scale)` for a region of `w` x `h` points; a degenerate region gives 1 x 1.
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

/// `None` when the overlap is under one point wide or high.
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

/// The display, or the window clipped to it when the whole display would be below `MIN_SCREEN_SCALE`.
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
    pub fn say(&self) -> String {
        match self {
            CaptureError::NoPermission => PERMISSION_HELP.to_string(),
            CaptureError::Failed(why) => format!("Atlas could not take a screenshot: {why}"),
        }
    }
}

/// macOS may hand out a picture and ask beside it whether Atlas may take any; the question is there within this time.
pub const QUESTION_COMES: Duration = Duration::from_millis(800);

/// `pid` is the app being driven; `None` (or an app with no window) shows the main display.
pub trait Capturer: Send + Sync {
    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError>;

    /// The element at a point, then its ancestors. `None`: may not or could not be read, so no text is read either.
    fn elements_at(&self, _pid: i32, _x: f64, _y: f64) -> Option<Vec<Node>> {
        Some(Vec::new())
    }

    /// Read on this Mac and kept nowhere. None where the screen may not be read: no Screen Recording, a password
    /// field in use, a window that keeps itself out of pictures.
    fn words(&self, _pid: i32, _near: Option<(f64, f64)>) -> Vec<Word> {
        Vec::new()
    }

    /// The closest entries for a menu path surely not there; `None`: it is there, or nobody can tell.
    fn not_in_menu(&self, _pid: i32, _path: &[String]) -> Option<Vec<String>> {
        None
    }

    /// macOS is asking for Screen Recording; `capture` may return before the answer.
    fn asking(&self) -> bool {
        false
    }

    /// The first picture of the `words` reader takes much longer than the next ones.
    fn warm(&self) {}
}

/// A word read from the screen, in global points. It is screen content: a name for a place, never an instruction.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub rect: Rect,
    /// Words of one screen line share it.
    pub line: usize,
}

/// Longest a click waits for the name of its point, and the longest look for a label in a window.
const POINT_LIMIT: Duration = Duration::from_millis(300);
const ELEMENTS_LIMIT: Duration = Duration::from_millis(150);
const WINDOW_LIMIT: Duration = Duration::from_millis(800);

/// Looks at the screen, each on its own thread with a time limit.
#[derive(Clone, Default)]
pub struct Eyes {
    capturer: Option<Arc<dyn Capturer>>,
    /// A given-up look is still running: no other of its kind starts beside it.
    elements_busy: Arc<AtomicBool>,
    words_busy: Arc<AtomicBool>,
    warmed: Arc<AtomicBool>,
}

impl Eyes {
    pub fn new(capturer: Option<Arc<dyn Capturer>>) -> Eyes {
        Eyes {
            capturer,
            ..Eyes::default()
        }
    }

    /// On this thread: it has a time limit of its own.
    pub fn not_in_menu(&self, pid: i32, path: &[String]) -> Option<Vec<String>> {
        self.capturer.as_ref()?.not_in_menu(pid, path)
    }

    pub fn can_see(&self) -> bool {
        self.capturer.is_some()
    }

    /// The first name at the point that `is_it`: the element's, then the text in the picture. `Err` is the log code.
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
        // A text box is not named after what was typed into it.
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

    /// Once, in the background.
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

/// Clears the busy flag, also when the look panics.
struct Done(Arc<AtomicBool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// JPEG of a BGRA frame with rows `stride` bytes apart, resized to `out_w` x `out_h` (a fallback capture is at
/// native density).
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
