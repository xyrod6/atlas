//! macOS side of `atlas::capture`: the screenshot the planner sees.
//!
//! How the picture is taken, out of what ScreenCaptureKit offers from macOS 15 on. It has to be one still, small
//! enough for the planner, and without the windows that are nobody's business:
//! - `SCScreenshotManager.captureImageInRect` (15.2) is the shortest call, but it takes no content filter, so nothing
//!   could be left out of the picture, and it returns every pixel of a Retina display. Out for the first reason alone.
//! - An `SCStream` that runs all the time has a frame ready, for the price of composing the screen over and over and of
//!   the recording sign in the menu bar between two requests. A turn needs one frame.
//! - A filter for one window, or for one app, is clean by itself, but comes without the desktop, the Dock and what
//!   shines through a translucent window: the planner has to see what the user sees, and text is hard to read there.
//! - `captureImageWithFilter` with a filter over the display does both. The apps to leave out are named to it as apps
//!   and not as windows, so a window that they open a moment later is left out too. The size asked for is the size the
//!   planner gets: the window server scales while it composes, and only the small picture is copied to Atlas.
//!
//! What is captured: the whole display that holds most of the driven app's window (Atlas sees
//! what the user sees), or that window alone when the display is too large to read at one
//! picture (`capture::capture_region`).
//!
//! Privacy: the whole display is sent to the planner as the user sees it, Atlas's own windows
//! included. Its overlays too (HUD, AI cursor, drawings): asked to draw a house, Atlas has to see
//! the house. Only the pictures the local model and the text reader look at have the
//! overlays cut out: they read what the app in front shows. No picture, on either way, has a window of an app
//! that the user has denied (`MacCapturer::without`), and such an app is not read at a point either.
//!
//! Order of work: Screen Recording preflight, the target's window from the window server's front-to-back
//! list (`CGWindowListCopyWindowInfo`), ScreenCaptureKit, and when ScreenCaptureKit fails for any other
//! reason than permission, `CGWindowListCreateImageFromArray` over the windows that are on the screen
//! (deprecated by Apple but still shipped, so it is only the fallback).

use std::collections::BTreeSet;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_app_kit::NSRunningApplication;
use objc2_core_foundation::{
    CFArray, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
#[allow(deprecated)]
use objc2_core_graphics::{
    kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerPID,
    kCGWindowSharingState, CGDataProvider, CGDisplayBounds, CGImage, CGMainDisplayID,
    CGPreflightScreenCaptureAccess, CGWindowImageOption, CGWindowListCopyWindowInfo,
    CGWindowListCreateImageFromArray, CGWindowListOption,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCRunningApplication, SCScreenshotManager, SCShareableContent,
    SCStreamConfiguration, SCWindow,
};

use super::ax::tree_in_time;
use super::input_tap::hands_off;
use super::menu::MacMenuBar;
use super::names::{elements_at, read_words};
use crate::atlas::capture::{
    capture_region, encode_bgra, fit_size, intersect, CaptureError, Capturer, Shot, Word,
    QUESTION_COMES,
};
use crate::atlas::model::{Node, Rect};
use crate::atlas::plan::menu::not_in_menu;
use crate::atlas::Denied;

/// `kCGBitmapByteOrderMask` and `kCGBitmapByteOrder32Little` (the generated constants are deprecated).
const BYTE_ORDER_MASK: u32 = 0x7000;
const BYTE_ORDER_32_LITTLE: u32 = 2 << 12;
/// Longest a ScreenCaptureKit call is waited for.
const SCK_TIMEOUT: Duration = Duration::from_secs(4);
/// Longest the person is waited for when macOS asks them whether Atlas may take the picture.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
/// How often it is looked whether macOS asks. A picture is there before the first look.
const LOOK: Duration = Duration::from_millis(250);
/// Longest an alert of macOS is read for the name of Atlas.
const ALERT_READ: Duration = Duration::from_millis(150);
/// What shows that question, "Atlas is requesting to bypass the system private window picker": macOS asks it at the
/// first picture with a filter that did not come from its own picker, which would ask for every picture, and again
/// when its last question is 30 days old. The picture is held back until it is answered, or comes at once and shows the
/// question.
const ASKS: &str = "com.apple.UserNotificationCenter";
/// `SCStreamErrorUserDeclined`.
const DECLINED_CODE: isize = -3801;
/// The pictures macOS has asked about in this run.
static ASKED: AtomicU64 = AtomicU64::new(0);
/// Its question is on the screen now.
static ASKING: AtomicBool = AtomicBool::new(false);
/// A window smaller than this (either side, in points) is a helper, not the app's window.
const MIN_WINDOW: f64 = 60.0;

fn bundle_id(pid: i32) -> Option<String> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    Some(app.bundleIdentifier()?.to_string())
}

/// A window that counts when an app is read: anyone else's, or one of Atlas's ordinary (layer 0) windows.
/// Atlas's overlays (HUD, AI cursor, drawings) sit at status level and are no part of any app.
fn in_picture(w: &WinInfo, own_pid: i32) -> bool {
    w.pid != own_pid || w.layer == 0
}

/// The display the fallback path captures. It knows only the main display's bounds (it does not list
/// displays, unlike ScreenCaptureKit's most-overlap rule): the whole main display when the window is
/// on it, else, on any other display, the window itself (that display's bounds are unknown here).
fn cg_region(anchor: &Rect, main: &Rect) -> Rect {
    if intersect(anchor, main).is_some() {
        *main
    } else {
        *anchor
    }
}

/// Whether this process may record the screen.
pub fn has_permission() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// One window of the window server's list.
#[derive(Clone, Copy, Debug)]
struct WinInfo {
    id: u32,
    pid: i32,
    layer: i32,
    alpha: f64,
    rect: Rect,
    /// It keeps itself out of pictures (`kCGWindowSharingState` is none).
    private: bool,
}

/// Layers from here on are the system's covers (the screen saver, the login window), which are there all the time.
const COVER_LAYER: i32 = 1_000;

/// Whether the text or the elements in `region` may be read for a click in the app `pid`: not while a password is
/// typed, nor under a window that keeps itself out of pictures (a password manager, a private window).
fn may_read(list: &[WinInfo], region: &Rect, pid: i32, own_pid: i32, secure_input: bool) -> bool {
    let private = |w: &WinInfo| {
        w.private && in_picture(w, own_pid) && w.alpha > 0.0 && intersect(&w.rect, region).is_some()
    };
    !secure_input && pid != own_pid && !list.is_empty() && !list.iter().any(private)
}

/// The app whose window is on top at a point.
fn owner_of(list: &[WinInfo], (x, y): (f64, f64), own_pid: i32) -> Option<i32> {
    let there = |w: &&WinInfo| {
        let r = &w.rect;
        let inside = x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        inside && w.alpha > 0.0 && w.layer < COVER_LAYER && in_picture(w, own_pid)
    };
    list.iter().find(there).map(|w| w.pid)
}

fn number(d: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<f64> {
    d.get(key)?.downcast_ref::<CFNumber>()?.as_f64()
}

/// On-screen windows of every app, frontmost first.
fn windows() -> Vec<WinInfo> {
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(options, 0) else {
        return Vec::new();
    };
    // SAFETY: the window list is documented as an array of window dictionaries keyed by strings.
    let list =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(list) };
    let keys = ["X", "Y", "Width", "Height"].map(CFString::from_str);
    list.to_vec()
        .iter()
        .filter_map(|w| {
            // SAFETY: reading CoreGraphics string constants.
            let (pid, layer, alpha, bounds, id) = unsafe {
                (
                    kCGWindowOwnerPID,
                    kCGWindowLayer,
                    kCGWindowAlpha,
                    kCGWindowBounds,
                    kCGWindowNumber,
                )
            };
            let b = w.get(bounds)?.downcast::<CFDictionary>().ok()?;
            // SAFETY: the bounds of a window are a dictionary of `X`/`Y`/`Width`/`Height` numbers.
            let b = unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(b) };
            Some(WinInfo {
                id: number(w, id)? as u32,
                pid: number(w, pid)? as i32,
                layer: number(w, layer)? as i32,
                alpha: number(w, alpha).unwrap_or(1.0),
                // SAFETY: reading a CoreGraphics string constant.
                private: number(w, unsafe { kCGWindowSharingState }) == Some(0.0),
                rect: Rect {
                    x: number(&b, &keys[0])?,
                    y: number(&b, &keys[1])?,
                    w: number(&b, &keys[2])?,
                    h: number(&b, &keys[3])?,
                },
            })
        })
        .collect()
}

/// The frontmost ordinary window of `pid`.
fn target_window(list: &[WinInfo], pid: i32) -> Option<Rect> {
    list.iter()
        .find(|w| {
            w.pid == pid
                && w.layer == 0
                && w.alpha > 0.0
                && w.rect.w >= MIN_WINDOW
                && w.rect.h >= MIN_WINDOW
        })
        .map(|w| w.rect)
}

/// The frontmost ordinary window on the screen of the app `bundle`.
pub fn window_of(bundle: &str) -> Option<Rect> {
    let list = windows();
    let of_it = |w: &&WinInfo| w.layer == 0 && bundle_id(w.pid).as_deref() == Some(bundle);
    target_window(&list, list.iter().find(of_it)?.pid)
}

fn display_rect(d: &SCDisplay) -> Rect {
    // SAFETY: plain property read.
    let f = unsafe { d.frame() };
    Rect {
        x: f.origin.x,
        y: f.origin.y,
        w: f.size.width,
        h: f.size.height,
    }
}

fn area(r: &Rect) -> f64 {
    r.w * r.h
}

/// The pixels of a `CGImage`, BGRA.
struct Pixels {
    data: CFRetained<CFData>,
    w: u32,
    h: u32,
    /// Bytes from one row to the next.
    stride: usize,
}

impl Pixels {
    fn of(img: &CGImage) -> Result<Pixels, String> {
        let (w, h) = (CGImage::width(Some(img)), CGImage::height(Some(img)));
        let (bpp, bpc) = (
            CGImage::bits_per_pixel(Some(img)),
            CGImage::bits_per_component(Some(img)),
        );
        let little = CGImage::bitmap_info(Some(img)).0 & BYTE_ORDER_MASK == BYTE_ORDER_32_LITTLE;
        if bpp != 32 || bpc != 8 || !little {
            return Err(format!(
                "unsupported pixel format ({bpp} bpp, {bpc} bpc, little endian {little})"
            ));
        }
        let stride = CGImage::bytes_per_row(Some(img));
        let provider = CGImage::data_provider(Some(img)).ok_or("the image has no pixel data")?;
        let data =
            CGDataProvider::data(Some(&provider)).ok_or("the pixel data could not be copied")?;
        let (w, h) = (w as u32, h as u32);
        Ok(Pixels { data, w, h, stride })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the data belongs to this value alone (`CGDataProviderCopyData`) and is never changed.
        unsafe { self.data.as_bytes_unchecked() }
    }

    fn jpeg(&self, out_w: u32, out_h: u32) -> Result<Vec<u8>, String> {
        encode_bgra(self.bytes(), self.w, self.h, self.stride, out_w, out_h)
    }
}

/// Encode `img` as the planner's picture of `region` (global points) of `display`; `window` is the
/// driven app's window, carried on the shot as it is, and `bare` the same without Atlas's overlays. The
/// shot is `cropped` when `region` is not the display.
fn shot_of(
    img: &CGImage,
    region: &Rect,
    display: &Rect,
    window: Option<Rect>,
    bare: Option<&CGImage>,
    capture_ms: u32,
) -> Result<Shot, CaptureError> {
    let began = Instant::now();
    let all = Pixels::of(img).map_err(CaptureError::Failed)?;
    let bare = bare.and_then(|b| Pixels::of(b).ok());
    let (out_w, out_h, scale) = fit_size(region.w, region.h);
    // Both at the same time: the planner waits for them.
    let (jpeg, bare) = std::thread::scope(|s| {
        let bare = bare.as_ref().map(|b| {
            let bytes = b.bytes();
            let (w, h, stride) = (b.w, b.h, b.stride);
            s.spawn(move || encode_bgra(bytes, w, h, stride, out_w, out_h).ok())
        });
        let jpeg = all.jpeg(out_w, out_h);
        (jpeg, bare.and_then(|b| b.join().ok().flatten()))
    });
    let jpeg = jpeg.map_err(CaptureError::Failed)?;
    let encode_ms = began.elapsed().as_millis() as u32;
    Ok(Shot {
        jpeg,
        bare,
        px_w: out_w,
        px_h: out_h,
        origin_x: region.x,
        origin_y: region.y,
        scale,
        window,
        cropped: region != display,
        capture_ms,
        encode_ms,
    })
}

/// The error when the person did not allow the picture.
const DECLINED: &str = "declined";
/// The error when the question of macOS stood there until `ANSWER_TIMEOUT`.
const UNANSWERED: &str = "unanswered";

/// What ScreenCaptureKit sends back from a call, once it has it.
type Answer<T> = Receiver<Result<T, String>>;

/// Passes on what a completion block was called with: the object, or the error in its place.
///
/// ScreenCaptureKit calls the block once, on a thread of its own. What goes over to the waiting thread is a list or a
/// picture that nobody changes any more, and the block keeps nothing of it.
fn pass_on<T>(tx: &Sender<Result<T, String>>, got: Option<T>, err: *mut NSError) {
    // SAFETY: the block's error is null or an object that lives as long as the call.
    let why = || match unsafe { err.as_ref() } {
        Some(e) if e.code() == DECLINED_CODE => DECLINED.to_string(),
        Some(e) => e.localizedDescription().to_string(),
        None => "it gave no reason".to_string(),
    };
    let _ = tx.send(got.ok_or_else(why));
}

/// How long an answer of ScreenCaptureKit is waited for.
#[derive(Clone, Copy)]
struct Patience {
    look: Duration,
    /// Without a question of macOS.
    quiet: Duration,
    /// With one.
    asked: Duration,
}

/// Waits for the answer. The time the person takes for the question of macOS does not count as silence: a look with
/// `asks` tells whether it is up. `told` hears each change of that.
fn wait_with<T>(
    rx: Answer<T>,
    what: &str,
    p: Patience,
    asks: impl Fn() -> bool,
    mut told: impl FnMut(bool),
) -> Result<T, String> {
    let (mut quiet, mut asked, mut up) = (Duration::ZERO, Duration::ZERO, false);
    let got = loop {
        match rx.recv_timeout(p.look) {
            Ok(got) => break got,
            Err(RecvTimeoutError::Disconnected) => break Err(format!("{what} gave no answer")),
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = asks();
        if now != up {
            up = now;
            told(up);
        }
        let (spent, most) = if up {
            (&mut asked, p.asked)
        } else {
            (&mut quiet, p.quiet)
        };
        *spent += p.look;
        if *spent >= most {
            let secs = most.as_secs();
            break Err(if up {
                UNANSWERED.to_string()
            } else {
                format!("{what} did not answer in {secs}s")
            });
        }
    };
    if up {
        told(false);
    }
    got
}

fn wait<T>(rx: Answer<T>, what: &str) -> Result<T, String> {
    let p = Patience {
        look: LOOK,
        quiet: SCK_TIMEOUT,
        asked: ANSWER_TIMEOUT,
    };
    wait_with(rx, what, p, question_is_up, |up| {
        ASKING.store(up, Ordering::SeqCst);
        if up {
            ASKED.fetch_add(1, Ordering::SeqCst);
            crate::atlas::logfile::line("[atlas-capture] macOS asks about the picture");
        }
    })
}

/// Whether macOS asks the person about Atlas now. Its other alerts are none of Atlas' business.
fn question_is_up() -> bool {
    /// The window that was read last, and whether it is about Atlas.
    static READ: Mutex<Option<(u32, bool)>> = Mutex::new(None);
    let mut shown = windows().into_iter().filter(|w| w.alpha > 0.0);
    let mut others = BTreeSet::new();
    let Some(alert) = shown.find(|w| {
        let it = !others.contains(&w.pid) && bundle_id(w.pid).as_deref() == Some(ASKS);
        others.insert(w.pid);
        it
    }) else {
        return false;
    };
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, about)) = read.filter(|(id, _)| *id == alert.id) {
        return about;
    }
    let about = tree_in_time(alert.pid, ALERT_READ).and_then(|t| {
        let me = NSRunningApplication::currentApplication().localizedName()?;
        is_about(&me.to_string(), &t.nodes)
    });
    *read = about.map(|about| (alert.id, about));
    about.unwrap_or(true)
}

/// Whether an alert with these elements names `app`; `None`: it cannot be read.
fn is_about(app: &str, nodes: &[Node]) -> Option<bool> {
    let app = app.to_lowercase();
    let mut texts = nodes
        .iter()
        .flat_map(|n| [Some(&n.title), Some(&n.desc), n.value.as_ref()])
        .flatten()
        .filter(|t| !t.trim().is_empty())
        .peekable();
    texts.peek()?;
    Some(texts.any(|t| t.to_lowercase().contains(&app)))
}

/// Whether the app `bundle` came to the front only to ask about a picture of Atlas: no app that is worked with.
pub fn asks_for_atlas(bundle: &str) -> bool {
    is_question(bundle, asked_lately, question_is_up)
}

/// The picture may have come back before its question is in front.
fn is_question(bundle: &str, lately: impl Fn() -> bool, up: impl Fn() -> bool) -> bool {
    bundle == ASKS && (lately() || up())
}

fn asked_lately() -> bool {
    WAITING.load(Ordering::SeqCst) > 0
        || (lock_last().as_ref()).is_some_and(|at| at.elapsed() < QUESTION_COMES)
}

/// When the last picture that was waited for came back.
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

fn lock_last() -> std::sync::MutexGuard<'static, Option<Instant>> {
    LAST.lock().unwrap_or_else(|e| e.into_inner())
}

/// The pictures that are waited for now.
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// Counts one in `WAITING` while it lives.
struct Waiting;

impl Waiting {
    fn new() -> Waiting {
        WAITING.fetch_add(1, Ordering::SeqCst);
        Waiting
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        *lock_last() = Some(Instant::now());
        WAITING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The person was asked, and there is no use in asking again.
fn is_an_answer(why: &str) -> bool {
    [DECLINED, UNANSWERED].contains(&why)
}

/// `picture`, and once more when macOS asked in between and got its answer: what was asked for before the
/// answer may not come back as a picture.
fn again_if_asked<T>(
    asked: impl Fn() -> u64,
    mut picture: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let before = asked();
    match picture() {
        Err(why) if asked() != before && !is_an_answer(&why) => picture(),
        got => got,
    }
}

/// What a test picture came to (`check`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ScreenCheck {
    pub ok: bool,
    /// macOS asked the person while it was taken.
    pub asked: bool,
    /// "permission": Screen Recording is off. "declined": the person did not allow it. "unanswered": they did not
    /// answer within two minutes. "failed": anything else.
    pub error: Option<&'static str>,
}

/// Takes one picture the way a task does and drops it, so that macOS asks now and not in a task. It is only a corner
/// of 16 points, without the windows of Atlas.
pub fn check() -> ScreenCheck {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if !has_permission() {
        return ScreenCheck {
            ok: false,
            asked: false,
            error: Some("permission"),
        };
    }
    let before = ASKED.load(Ordering::SeqCst);
    let corner = Rect {
        x: 0.0,
        y: 0.0,
        w: 16.0,
        h: 16.0,
    };
    let take = || {
        MacCapturer::new(std::process::id() as i32)
            .grab(&corner, Cut::Overlays, |_| Some((corner, (16, 16))))
            .map(|_| ())
    };
    let (why, beside) = checked(take, || {
        answered(question_is_up, LOOK, QUESTION_COMES, ANSWER_TIMEOUT)
    });
    if let Some(why) = &why {
        crate::atlas::logfile::line(&format!("[atlas-capture] the test picture failed ({why})"));
    }
    ScreenCheck {
        ok: why.is_none(),
        asked: beside || ASKED.load(Ordering::SeqCst) != before,
        error: why.map(|w| match w.as_str() {
            DECLINED => DECLINED,
            UNANSWERED => UNANSWERED,
            _ => "failed",
        }),
    }
}

/// Takes the test picture. One that came although macOS asks says nothing yet: the next one tells what the person
/// answered. What went wrong, and whether macOS asked beside the picture.
fn checked(
    take: impl Fn() -> Result<(), String>,
    answered: impl Fn() -> Option<bool>,
) -> (Option<String>, bool) {
    if let Err(why) = take() {
        return (Some(why), false);
    }
    match answered() {
        None => (None, false),
        Some(true) => (take().err(), true),
        Some(false) => (Some(UNANSWERED.to_string()), true),
    }
}

/// Waits for the question that may come up within `comes`, then for its end. `None`: none came; `Some(false)`: it
/// stood there longer than `most`.
fn answered(
    up: impl Fn() -> bool,
    look: Duration,
    comes: Duration,
    most: Duration,
) -> Option<bool> {
    let until = |want: bool, d: Duration| {
        let end = Instant::now() + d;
        loop {
            if up() == want {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(look);
        }
    };
    until(true, comes).then(|| until(false, most))
}

struct ListedApp {
    pid: i32,
    bundle: String,
}

/// A window on the screen.
struct ListedWindow {
    id: u32,
    pid: i32,
    layer: isize,
}

/// What is there to take a picture of.
struct Listed {
    /// In global points.
    displays: Vec<Rect>,
    apps: Vec<ListedApp>,
    windows: Vec<ListedWindow>,
}

/// The apps (pids) without which a picture of a display is taken, and the windows of theirs that stay in it.
#[derive(Clone, Debug, Default, PartialEq)]
struct LeftOut {
    apps: Vec<i32>,
    except: Vec<u32>,
}

/// The denied apps, and the overlays (HUD, AI cursor, drawings) of the process `overlays_of`. Its ordinary windows
/// (layer 0) are part of what the user sees and stay, unless it is denied itself.
fn left_out(listed: &Listed, denied: &BTreeSet<String>, overlays_of: Option<i32>) -> LeftOut {
    let is_denied = |a: &&ListedApp| denied.contains(&a.bundle);
    let refused: Vec<i32> = listed
        .apps
        .iter()
        .filter(is_denied)
        .map(|a| a.pid)
        .collect();
    let Some(own) = overlays_of.filter(|own| !refused.contains(own)) else {
        return LeftOut {
            apps: refused,
            except: Vec::new(),
        };
    };
    let ordinary = listed
        .windows
        .iter()
        .filter(|w| w.pid == own && w.layer == 0);
    LeftOut {
        except: ordinary.map(|w| w.id).collect(),
        apps: refused.into_iter().chain([own]).collect(),
    }
}

/// Where pictures come from: `Sck`, and a fake one in the tests.
trait Screen {
    type Picture;

    fn listed(&self) -> &Listed;

    /// Asks for a picture of `region` (global points) of the display with this index, `out` pixels large.
    fn ask(
        &self,
        display: usize,
        region: &Rect,
        out: (u32, u32),
        without: &LeftOut,
    ) -> Answer<Self::Picture>;
}

/// ScreenCaptureKit, with the displays, apps and windows of one moment.
struct Sck {
    listed: Listed,
    displays: Vec<Retained<SCDisplay>>,
    apps: Vec<Retained<SCRunningApplication>>,
    windows: Vec<Retained<SCWindow>>,
}

impl Sck {
    /// `all`: also the desktop and windows that are not on the screen. Only a listed app can be left out, so with
    /// denied apps the list has to hold those too that have no window yet, or only the icons on the desktop.
    fn list(all: bool) -> Result<Sck, String> {
        let (tx, rx) = channel();
        let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
            // SAFETY: a live object or null.
            pass_on(&tx, unsafe { Retained::retain(content) }, err);
        });
        // SAFETY: a documented call; ScreenCaptureKit copies the block that it calls later.
        unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(!all, !all, &block)
        };
        let content = wait(rx, "ScreenCaptureKit (window list)")?;
        // SAFETY (here and below): property reads on live objects.
        let (displays, mut apps, windows) = unsafe {
            (
                content.displays().to_vec(),
                content.applications().to_vec(),
                content.windows().to_vec(),
            )
        };
        let mut shown = Vec::new();
        for w in &windows {
            let Some(app) = (unsafe { w.owningApplication() }) else {
                continue;
            };
            let pid = unsafe { app.processID() };
            if unsafe { w.isOnScreen() } {
                let (id, layer) = unsafe { (w.windowID(), w.windowLayer()) };
                shown.push(ListedWindow { id, pid, layer });
            }
            if !apps.iter().any(|a| unsafe { a.processID() } == pid) {
                apps.push(app);
            }
        }
        let listed = Listed {
            displays: displays.iter().map(|d| display_rect(d)).collect(),
            apps: apps
                .iter()
                .map(|a| ListedApp {
                    pid: unsafe { a.processID() },
                    bundle: unsafe { a.bundleIdentifier() }.to_string(),
                })
                .collect(),
            windows: shown,
        };
        Ok(Sck {
            listed,
            displays,
            apps,
            windows,
        })
    }
}

impl Screen for Sck {
    type Picture = CFRetained<CGImage>;

    fn listed(&self) -> &Listed {
        &self.listed
    }

    fn ask(
        &self,
        display: usize,
        region: &Rect,
        out: (u32, u32),
        without: &LeftOut,
    ) -> Answer<Self::Picture> {
        // SAFETY: property reads on live objects.
        let apps = (self.apps.iter()).filter(|a| without.apps.contains(&unsafe { a.processID() }));
        let apps: Vec<_> = apps.cloned().collect();
        // SAFETY: as above.
        let except = self.windows.iter();
        let except = except.filter(|w| without.except.contains(&unsafe { w.windowID() }));
        let except: Vec<_> = except.cloned().collect();
        let whole = self.listed.displays[display];
        // SAFETY: plain constructors and setters, on objects that this function owns.
        let (filter, config) = unsafe {
            let filter = SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &self.displays[display],
                &NSArray::from_retained_slice(&apps),
                &NSArray::from_retained_slice(&except),
            );
            let config = SCStreamConfiguration::new();
            config.setWidth(out.0 as usize);
            config.setHeight(out.1 as usize);
            // The planner would take the person's pointer for a thing on the screen.
            config.setShowsCursor(false);
            // Unset it is the whole display.
            if *region != whole {
                // In points from the corner of the display.
                config.setSourceRect(CGRect::new(
                    CGPoint::new(region.x - whole.x, region.y - whole.y),
                    CGSize::new(region.w, region.h),
                ));
            }
            (filter, config)
        };
        let (tx, rx) = channel();
        let block = RcBlock::new(move |img: *mut CGImage, err: *mut NSError| {
            // SAFETY: a live image that the caller owns, or null.
            let img = NonNull::new(img).map(|p| unsafe { CFRetained::retain(p) });
            pass_on(&tx, img, err);
        });
        // SAFETY: a documented call; ScreenCaptureKit copies the block that it calls later.
        unsafe {
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &filter,
                &config,
                Some(&block),
            )
        };
        rx
    }
}

/// A picture of `region` of `display` (global points), and how long taking it took.
struct Frame<P> {
    img: P,
    /// `Cut::AlsoOverlays`: without the overlays, if there are any.
    bare: Option<P>,
    region: Rect,
    display: Rect,
    took: Duration,
}

/// Whether Atlas's overlays are cut out of the picture.
#[derive(Clone, Copy)]
enum Cut {
    Overlays,
    /// All that the user sees, and at the same moment a second picture without them.
    AlsoOverlays,
}

/// The picture of what `select` names on the display that holds most of `anchor`: the region (global points)
/// and the size in pixels.
fn take<S: Screen>(
    screen: &S,
    own_pid: i32,
    denied: &BTreeSet<String>,
    anchor: &Rect,
    cut: Cut,
    select: impl FnOnce(Rect) -> Option<(Rect, (u32, u32))>,
) -> Result<Frame<S::Picture>, String> {
    let listed = screen.listed();
    let shared = |d: &Rect| intersect(anchor, d).map_or(0.0, |r| area(&r));
    let (index, display) = (listed.displays.iter().copied().enumerate())
        .max_by(|(_, a), (_, b)| shared(a).total_cmp(&shared(b)))
        .ok_or("no display")?;
    let (region, out) = select(display).ok_or("nothing of it is on the display")?;
    let began = Instant::now();
    let picture = |rx| wait(rx, "ScreenCaptureKit (screenshot)");
    let bare = screen.ask(
        index,
        &region,
        out,
        &left_out(listed, denied, Some(own_pid)),
    );
    let overlays = (listed.windows.iter()).any(|w| w.pid == own_pid && w.layer != 0);
    let (img, bare) = match cut {
        Cut::AlsoOverlays if overlays => {
            let all = screen.ask(index, &region, out, &left_out(listed, denied, None));
            (picture(all)?, picture(bare).ok())
        }
        // Without overlays on the screen both pictures are one and the same.
        _ => (picture(bare)?, None),
    };
    Ok(Frame {
        img,
        bare,
        region,
        display,
        took: began.elapsed(),
    })
}

/// The part of the screen around a point that its text is read from (points), and the most pixels a side of a
/// whole window has for it.
const NEAR: (f64, f64) = (600.0, 60.0);
const MAX_READ_PX: f64 = 2_880.0;

/// What is read for the text around `near`, or of the whole `window`, on `display`; at two pixels a point.
fn read_region(
    near: Option<(f64, f64)>,
    window: &Rect,
    display: &Rect,
) -> Option<(Rect, (u32, u32))> {
    let part = near.map_or(*window, |(x, y)| Rect {
        x: x - NEAR.0 / 2.0,
        y: y - NEAR.1 / 2.0,
        w: NEAR.0,
        h: NEAR.1,
    });
    let part = intersect(&part, display)?;
    let scale = (MAX_READ_PX / part.w.max(part.h)).min(2.0);
    let px = |d: f64| (d * scale).round().max(1.0) as u32;
    Some((part, (px(part.w), px(part.h))))
}

/// The windows of the fallback's picture: all that are on the screen but those of the denied apps.
fn allowed_windows(
    list: &[WinInfo],
    denied: &BTreeSet<String>,
    bundle_of: impl Fn(i32) -> Option<String>,
) -> Vec<u32> {
    let is_denied = |pid| bundle_of(pid).is_some_and(|b| denied.contains(&b));
    let shown = list
        .iter()
        .filter(|w| denied.is_empty() || !is_denied(w.pid));
    shown.map(|w| w.id).collect()
}

/// `CGWindowListCreateImageFromArray` over these windows.
fn capture_cg(
    region: &Rect,
    display: &Rect,
    window: Option<Rect>,
    windows: &[u32],
) -> Result<Shot, String> {
    let ids: Vec<CFRetained<CFNumber>> = windows
        .iter()
        .map(|id| CFNumber::new_i32(*id as i32))
        .collect();
    if ids.is_empty() {
        return Err("no window to capture".to_string());
    }
    let array = CFArray::from_retained_objects(&ids);
    let rect = CGRect::new(
        CGPoint::new(region.x, region.y),
        CGSize::new(region.w, region.h),
    );
    let began = Instant::now();
    // SAFETY: the array holds window numbers as the API documents.
    #[allow(deprecated)]
    let img = unsafe {
        CGWindowListCreateImageFromArray(
            rect,
            array.as_opaque(),
            CGWindowImageOption::BoundsIgnoreFraming | CGWindowImageOption::BestResolution,
        )
    }
    .ok_or("the window server returned no image")?;
    shot_of(
        &img,
        region,
        display,
        window,
        // Only the fallback: a second picture would take too long here.
        None,
        began.elapsed().as_millis() as u32,
    )
    .map_err(|e| match e {
        CaptureError::Failed(w) => w,
        CaptureError::NoPermission => "no permission".to_string(),
    })
}

#[derive(Clone)]
pub struct MacCapturer {
    own_pid: i32,
    denied: Option<Denied>,
}

impl MacCapturer {
    /// `own_pid`: the process whose overlays (HUD, AI cursor, drawings) are left out when an app is read or
    /// watched; the planner's screenshot has them.
    pub fn new(own_pid: i32) -> MacCapturer {
        MacCapturer {
            own_pid,
            denied: None,
        }
    }

    /// No window of the apps in `denied` is in any picture, and nothing of them is read.
    pub fn without(self, denied: Denied) -> MacCapturer {
        MacCapturer {
            denied: Some(denied),
            ..self
        }
    }

    fn denied(&self) -> BTreeSet<String> {
        self.denied.as_ref().map(|d| d()).unwrap_or_default()
    }

    fn is_denied(&self, pid: i32) -> bool {
        let denied = self.denied();
        !denied.is_empty() && bundle_id(pid).is_some_and(|b| denied.contains(&b))
    }

    fn may_read(&self, list: &[WinInfo], region: &Rect, pid: i32) -> bool {
        may_read(list, region, pid, self.own_pid, hands_off()) && !self.is_denied(pid)
    }

    /// `take` with ScreenCaptureKit, as things are now.
    fn grab(
        &self,
        anchor: &Rect,
        cut: Cut,
        select: impl Fn(Rect) -> Option<(Rect, (u32, u32))>,
    ) -> Result<Frame<CFRetained<CGImage>>, String> {
        let _waiting = Waiting::new();
        let denied = self.denied();
        again_if_asked(
            || ASKED.load(Ordering::SeqCst),
            || {
                let screen = Sck::list(!denied.is_empty())?;
                take(&screen, self.own_pid, &denied, anchor, cut, &select)
            },
        )
    }

    /// The display that holds most of `anchor` (the target's window, or the main display when the app has none),
    /// whole or cropped to `window` (see `capture_region`).
    fn capture_sck(&self, anchor: &Rect, window: Option<Rect>) -> Result<Shot, String> {
        // The planner sees what the user sees: the whole screen, not one app's window (a crop of a
        // window behind others would answer "what is on my screen" with an app not on it), unless
        // the display is too large for that (`capture_region`).
        let frame = self.grab(anchor, Cut::AlsoOverlays, |display| {
            let region = capture_region(display, window);
            let (out_w, out_h, _) = fit_size(region.w, region.h);
            Some((region, (out_w, out_h)))
        })?;
        // ScreenCaptureKit already scaled the frame: it is encoded as it is.
        shot_of(
            &frame.img,
            &frame.region,
            &frame.display,
            window,
            frame.bare.as_deref(),
            frame.took.as_millis() as u32,
        )
        .map_err(|e| match e {
            CaptureError::Failed(w) => w,
            CaptureError::NoPermission => "no permission".to_string(),
        })
    }
}

/// The point as a region.
fn spot(x: f64, y: f64) -> Rect {
    Rect {
        x,
        y,
        w: 1.0,
        h: 1.0,
    }
}

impl Capturer for MacCapturer {
    fn elements_at(&self, pid: i32, x: f64, y: f64) -> Option<Vec<Node>> {
        self.may_read(&windows(), &spot(x, y), pid)
            .then(|| elements_at(pid, x, y))?
    }

    fn words(&self, pid: i32, near: Option<(f64, f64)>) -> Vec<Word> {
        let list = windows();
        let Some(window) = target_window(&list, pid).filter(|_| has_permission()) else {
            return Vec::new();
        };
        let anchor = near.map_or(window, |(x, y)| spot(x, y));
        let frame = self.grab(&anchor, Cut::Overlays, |display| {
            read_region(near, &window, &display).filter(|(r, _)| self.may_read(&list, r, pid))
        });
        let Ok(frame) = frame else {
            return Vec::new();
        };
        // The screen may have changed while the picture was taken.
        let list = windows();
        if !self.may_read(&list, &frame.region, pid) {
            return Vec::new();
        }
        let mut words = read_words(&frame.img, &frame.region);
        words.retain(|w| {
            let middle = (w.rect.x + w.rect.w / 2.0, w.rect.y + w.rect.h / 2.0);
            owner_of(&list, middle, self.own_pid) == Some(pid)
        });
        words
    }

    fn not_in_menu(&self, pid: i32, path: &[String]) -> Option<Vec<String>> {
        not_in_menu(&MacMenuBar::new(), pid, path)
    }

    fn warm(&self) {
        super::names::warm();
    }

    fn asking(&self) -> bool {
        ASKING.load(Ordering::SeqCst) || question_is_up()
    }

    fn capture(&self, pid: Option<i32>) -> Result<Shot, CaptureError> {
        if !has_permission() {
            return Err(CaptureError::NoPermission);
        }
        let list = windows();
        let b = CGDisplayBounds(CGMainDisplayID());
        let main = Rect {
            x: b.origin.x,
            y: b.origin.y,
            w: b.size.width,
            h: b.size.height,
        };
        // The target's window picks the display (and is the picture on a display too large to read).
        // A denied app has no window here: the place where it is not must not become the picture.
        let pid = pid.filter(|p| !self.is_denied(*p));
        let window = pid.and_then(|p| target_window(&list, p));
        let anchor = window.unwrap_or(main);
        let display = cg_region(&anchor, &main);
        let region = capture_region(display, window);
        let asked = ASKED.load(Ordering::SeqCst);
        match self.capture_sck(&anchor, window) {
            Ok(shot) => Ok(shot),
            // The older call would ask the same once more.
            Err(sck) if is_an_answer(&sck) || ASKED.load(Ordering::SeqCst) != asked => {
                Err(CaptureError::Failed(sck))
            }
            Err(sck) => {
                crate::atlas::logfile::line(&format!(
                    "[atlas-capture] ScreenCaptureKit failed ({sck}); trying the window list"
                ));
                let shown = allowed_windows(&list, &self.denied(), bundle_id);
                capture_cg(&region, &display, window, &shown)
                    .map_err(|cg| CaptureError::Failed(format!("{sck}; fallback: {cg}")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn win(pid: i32, layer: i32, w: f64, h: f64, alpha: f64) -> WinInfo {
        WinInfo {
            id: 1,
            pid,
            layer,
            alpha,
            private: false,
            rect: Rect {
                x: 10.0,
                y: 20.0,
                w,
                h,
            },
        }
    }

    const QUICK: Patience = Patience {
        look: Duration::from_millis(2),
        quiet: Duration::from_millis(20),
        asked: Duration::from_millis(10_000),
    };

    #[test]
    fn the_time_for_the_question_of_macos_does_not_count() {
        let (tx, rx) = channel();
        // Up for fifty looks, much longer than silence is waited for.
        let looks = std::cell::Cell::new(0);
        let asks = || {
            looks.set(looks.get() + 1);
            if looks.get() == 50 {
                tx.send(Ok("picture")).unwrap();
            }
            (2..50).contains(&looks.get())
        };
        let mut told = Vec::new();
        let got = wait_with(rx, "it", QUICK, asks, |up| told.push(up));
        assert_eq!(got, Ok("picture"));
        assert_eq!(told, [true, false]);
    }

    #[test]
    fn silence_and_a_question_nobody_answers_both_end() {
        let (_tx, rx) = channel::<Result<(), String>>();
        assert!(wait_with(rx, "it", QUICK, || false, |_| panic!("no question")).is_err());
        let (_tx, rx) = channel::<Result<(), String>>();
        let p = Patience {
            asked: Duration::from_millis(20),
            ..QUICK
        };
        let mut told = Vec::new();
        let got = wait_with(rx, "it", p, || true, |up| told.push(up));
        assert_eq!(got, Err(UNANSWERED.to_string()));
        assert_eq!(told, [true, false], "it is over for those who wait for it");
    }

    #[test]
    fn a_picture_is_asked_for_again_once_after_the_question_but_not_after_a_no() {
        let run = |asks: bool, answers: &[Result<u8, &str>]| {
            let (asked, mut n) = (std::cell::Cell::new(3u64), 0);
            let got = again_if_asked(
                || asked.get(),
                || {
                    asked.set(asked.get() + u64::from(asks));
                    n += 1;
                    answers[n - 1].map_err(String::from)
                },
            );
            (got.ok(), n)
        };
        assert_eq!(run(true, &[Err("late"), Ok(1)]), (Some(1), 2));
        assert_eq!(run(true, &[Err("late"), Err("late")]), (None, 2));
        assert_eq!(run(true, &[Ok(1)]), (Some(1), 1));
        assert_eq!(run(true, &[Err(DECLINED)]), (None, 1));
        assert_eq!(run(true, &[Err(UNANSWERED)]), (None, 1));
        assert_eq!(run(false, &[Err("broken")]), (None, 1));
    }

    #[test]
    fn what_macos_asks_with_is_an_app_in_front_only_when_it_does_not_ask_about_atlas() {
        let (yes, no) = (|| true, || false);
        assert!(!is_question(ASKS, no, no));
        assert!(is_question(ASKS, yes, no), "a picture was asked for");
        assert!(is_question(ASKS, no, yes), "the person comes back to it");
        assert!(!is_question("com.apple.SecurityAgent", yes, yes));
        // A picture that came back at once still counts when its question comes. No other test takes a picture.
        assert!(!asked_lately());
        let waiting = Waiting::new();
        assert!(asked_lately());
        drop(waiting);
        assert!(asked_lately());
    }

    #[test]
    fn an_alert_about_something_else_is_no_question_about_atlas() {
        let says = |t: &str| {
            let mut d = crate::atlas::fakes::FakeDesktop::with_items(&[("AXButton", "OK")]);
            d.nodes[1].value = Some(t.into());
            d.nodes
        };
        let asks =
            says("\u{201c}Atlas\u{201d} is requesting to bypass the system private window picker.");
        assert_eq!(is_about("atlas", &asks), Some(true));
        assert_eq!(
            is_about("Atlas", &says("Disk Not Ejected Properly")),
            Some(false)
        );
        assert_eq!(is_about("Atlas", &[]), None);
    }

    #[test]
    fn the_test_picture_waits_for_a_question_beside_it_and_then_tells_the_answer() {
        let ms = Duration::from_millis;
        // Up from the third look to the tenth.
        let looks = std::cell::Cell::new(0);
        let up = || {
            looks.set(looks.get() + 1);
            (3..10).contains(&looks.get())
        };
        assert_eq!(answered(up, ms(1), ms(5_000), ms(5_000)), Some(true));
        assert_eq!(answered(|| false, ms(1), ms(5), ms(5)), None);
        assert_eq!(answered(|| true, ms(1), ms(5), ms(5)), Some(false));

        let taken = std::cell::Cell::new(0);
        let declined_then = || {
            taken.set(taken.get() + 1);
            if taken.get() > 1 {
                Err(DECLINED.to_string())
            } else {
                Ok(())
            }
        };
        let no = Some(DECLINED.to_string());
        assert_eq!(checked(declined_then, || Some(true)), (no, true));
        assert_eq!(checked(|| Ok(()), || None), (None, false));
        assert_eq!(checked(|| Ok(()), || Some(true)), (None, true));
        let late = Some(UNANSWERED.to_string());
        assert_eq!(checked(|| Ok(()), || Some(false)), (late, true));
    }

    #[test]
    fn atlas_windows_stay_in_the_picture_but_its_overlays_do_not() {
        let own = 7;
        assert!(in_picture(&win(9, 25, 10.0, 10.0, 1.0), own));
        assert!(in_picture(&win(own, 0, 800.0, 600.0, 1.0), own));
        assert!(!in_picture(&win(own, 25, 800.0, 600.0, 1.0), own));
    }

    #[test]
    fn the_fallback_takes_the_whole_main_display_when_the_window_is_on_it() {
        let main = Rect {
            x: 0.0,
            y: 0.0,
            w: 1512.0,
            h: 982.0,
        };
        let on = win(5, 0, 640.0, 480.0, 1.0).rect;
        assert_eq!(cg_region(&on, &main), main);
        let off = Rect {
            x: 2000.0,
            y: 0.0,
            w: 640.0,
            h: 480.0,
        };
        assert_eq!(cg_region(&off, &main), off);
    }

    #[test]
    fn a_window_that_keeps_itself_out_of_pictures_is_not_read() {
        let mut other = win(9, 0, 400.0, 300.0, 1.0);
        other.private = true;
        let list = [win(5, 0, 640.0, 480.0, 1.0), other];
        let over = Rect {
            x: 380.0,
            y: 250.0,
            w: 200.0,
            h: 60.0,
        };
        assert!(!may_read(&list, &over, 5, 7, false));
        assert!(may_read(&list[..1], &over, 5, 7, false));
        let beside = Rect { x: 450.0, ..over };
        assert!(may_read(&list, &beside, 5, 7, false));
        // Atlas's own overlays are not in the picture.
        let mut hud = [win(7, 25, 400.0, 300.0, 1.0)];
        hud[0].private = true;
        assert!(may_read(&hud, &over, 5, 7, false));
    }

    #[test]
    fn nothing_is_read_during_secure_input_in_atlas_or_without_a_window_list() {
        let list = [win(5, 0, 640.0, 480.0, 1.0)];
        let at = list[0].rect;
        assert!(may_read(&list, &at, 5, 7, false));
        assert!(!may_read(&list, &at, 5, 7, true));
        assert!(!may_read(&list, &at, 7, 7, false));
        assert!(!may_read(&[], &at, 5, 7, false));
    }

    #[test]
    fn a_word_belongs_to_the_app_whose_window_is_on_top_there() {
        let app = win(5, 0, 640.0, 480.0, 1.0);
        // The login window and the window server cover the screen all the time.
        let list = [
            win(1, 2001, 30_000.0, 30_000.0, 1.0),
            win(7, 25, 900.0, 900.0, 1.0),
            win(9, 25, 200.0, 100.0, 1.0),
            win(8, 0, 900.0, 900.0, 0.0),
            app,
            win(8, 0, 900.0, 900.0, 1.0),
        ];
        let owner = |x, y| owner_of(&list, (x, y), 7);
        assert_eq!(owner(50.0, 50.0), Some(9), "a panel over the window");
        assert_eq!(owner(400.0, 300.0), Some(5));
        assert_eq!(owner(800.0, 700.0), Some(8), "beside the window");
        assert_eq!(owner(2_000.0, 700.0), None);
    }

    #[test]
    fn only_the_strip_around_the_point_is_read_and_a_big_window_in_fewer_pixels() {
        let display = Rect {
            x: 0.0,
            y: 0.0,
            w: 3000.0,
            h: 1800.0,
        };
        let (r, px) = read_region(Some((100.0, 500.0)), &display, &display).unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (0.0, 470.0, 400.0, 60.0));
        assert_eq!(px, (800, 120));
        let (r, px) = read_region(None, &display, &display).unwrap();
        assert_eq!((r, px), (display, (2880, 1728)));
        assert!(read_region(Some((-900.0, 0.0)), &display, &display).is_none());
    }

    #[test]
    fn the_target_is_the_frontmost_ordinary_window_of_the_pid() {
        let list = [
            win(9, 0, 800.0, 600.0, 1.0),
            win(5, 25, 800.0, 24.0, 1.0),
            win(5, 0, 20.0, 20.0, 1.0),
            win(5, 0, 500.0, 400.0, 0.0),
            win(5, 0, 640.0, 480.0, 1.0),
            win(5, 0, 900.0, 700.0, 1.0),
        ];
        let r = target_window(&list, 5).unwrap();
        assert_eq!((r.w, r.h), (640.0, 480.0));
        assert!(target_window(&list, 77).is_none());
    }

    /// A display of 1000 x 800 points beside a main one, with a picture that is the list of what it is without.
    struct FakeScreen {
        listed: Listed,
        asked: std::cell::RefCell<Vec<(usize, Rect)>>,
    }

    const OWN: i32 = 7;

    fn fake_screen(with_overlay: bool) -> FakeScreen {
        let app = |pid, bundle: &str| ListedApp {
            pid,
            bundle: bundle.to_string(),
        };
        let window = |id, pid, layer| ListedWindow { id, pid, layer };
        let mut windows = vec![window(1, 5, 0), window(2, 9, 0), window(3, OWN, 0)];
        if with_overlay {
            windows.push(window(4, OWN, 25));
        }
        let display = |x| Rect {
            x,
            y: 0.0,
            w: 1000.0,
            h: 800.0,
        };
        FakeScreen {
            listed: Listed {
                displays: vec![display(0.0), display(1000.0)],
                apps: vec![
                    app(5, "com.example.editor"),
                    app(9, "com.example.bank"),
                    // A second one of the same app, without a window yet.
                    app(10, "com.example.bank"),
                    app(OWN, "com.example.atlas"),
                ],
                windows,
            },
            asked: std::cell::RefCell::default(),
        }
    }

    impl Screen for FakeScreen {
        type Picture = LeftOut;

        fn listed(&self) -> &Listed {
            &self.listed
        }

        fn ask(
            &self,
            display: usize,
            region: &Rect,
            _: (u32, u32),
            w: &LeftOut,
        ) -> Answer<LeftOut> {
            self.asked.borrow_mut().push((display, *region));
            let (tx, rx) = channel();
            tx.send(Ok(w.clone())).unwrap();
            rx
        }
    }

    fn denying(bundles: &[&str]) -> MacCapturer {
        let denied: BTreeSet<String> = bundles.iter().map(|b| b.to_string()).collect();
        MacCapturer::new(OWN).without(Arc::new(move || denied.clone()))
    }

    fn picture(cap: &MacCapturer, screen: &FakeScreen, cut: Cut) -> Frame<LeftOut> {
        let anchor = spot(1500.0, 10.0);
        let whole = |d: Rect| Some((d, (1, 1)));
        take(screen, cap.own_pid, &cap.denied(), &anchor, cut, whole).unwrap()
    }

    #[test]
    fn a_denied_app_is_left_out_of_every_picture_that_is_asked_for() {
        let cap = denying(&["com.example.bank", "com.example.not-running"]);
        let screen = fake_screen(true);
        let frame = picture(&cap, &screen, Cut::AlsoOverlays);
        let all = LeftOut {
            apps: vec![9, 10],
            except: vec![],
        };
        assert_eq!(frame.img, all, "what the planner gets");
        let bare = LeftOut {
            apps: vec![9, 10, OWN],
            except: vec![3],
        };
        assert_eq!(frame.bare, Some(bare.clone()));
        assert_eq!(picture(&cap, &screen, Cut::Overlays).img, bare);
        assert_eq!(
            picture(&cap, &fake_screen(false), Cut::AlsoOverlays).img,
            bare
        );
        // Not even its ordinary window, if Atlas itself is denied.
        let none = picture(&denying(&["com.example.atlas"]), &screen, Cut::Overlays);
        assert_eq!((none.img.apps, none.img.except), (vec![OWN], vec![]));
    }

    #[test]
    fn without_denied_apps_only_the_overlays_are_cut_out() {
        let cap = MacCapturer::new(OWN);
        let frame = picture(&cap, &fake_screen(true), Cut::AlsoOverlays);
        assert_eq!(frame.img, LeftOut::default());
        assert_eq!(frame.bare.unwrap().apps, vec![OWN]);
        // None on the screen: one picture is enough.
        let screen = fake_screen(false);
        assert!(picture(&cap, &screen, Cut::AlsoOverlays).bare.is_none());
        assert_eq!(screen.asked.borrow().len(), 1);
        // The display where most of the window is.
        assert_eq!(screen.asked.borrow()[0], (1, screen.listed.displays[1]));
    }

    #[test]
    fn the_fallback_has_no_window_of_a_denied_app_either() {
        let list: Vec<WinInfo> = [(1, 5), (2, 9), (3, 5), (4, 11)]
            .map(|(id, pid)| WinInfo {
                id,
                ..win(pid, 0, 100.0, 100.0, 1.0)
            })
            .to_vec();
        let bundle_of = |pid| match pid {
            5 => Some("com.example.editor".to_string()),
            9 => Some("com.example.bank".to_string()),
            _ => None,
        };
        let shown = |cap: &MacCapturer| allowed_windows(&list, &cap.denied(), bundle_of);
        assert_eq!(shown(&denying(&["com.example.bank"])), vec![1, 3, 4]);
        assert_eq!(shown(&denying(&["com.example.editor"])), vec![2, 4]);
        assert_eq!(shown(&MacCapturer::new(OWN)), vec![1, 2, 3, 4]);
    }

    #[test]
    fn a_change_of_the_denied_apps_counts_from_the_next_picture_on() {
        let denied = Arc::new(std::sync::Mutex::new(BTreeSet::new()));
        let cap = {
            let denied = denied.clone();
            MacCapturer::new(OWN).without(Arc::new(move || denied.lock().unwrap().clone()))
        };
        let screen = fake_screen(true);
        assert!(picture(&cap, &screen, Cut::AlsoOverlays)
            .img
            .apps
            .is_empty());
        let _ = denied
            .lock()
            .unwrap()
            .insert("com.example.bank".to_string());
        assert_eq!(
            picture(&cap, &screen, Cut::AlsoOverlays).img.apps,
            vec![9, 10]
        );
    }

    /// Hardware test (needs Screen Recording for the app running cargo):
    /// `cargo test --lib atlas::mac::capture::tests::hw_ -- --ignored --nocapture`.
    /// Opens Calculator, captures its window and saves the JPEG for a look.
    #[test]
    #[ignore = "needs Screen Recording and a desktop"]
    fn hw_captures_calculator_to_a_jpeg() {
        let _ = std::process::Command::new("open")
            .args(["-a", "Calculator"])
            .status();
        let pid = (0..50)
            .find_map(|_| {
                std::thread::sleep(Duration::from_millis(200));
                let out = std::process::Command::new("pgrep")
                    .args(["-x", "Calculator"])
                    .output()
                    .ok()?;
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .next()?
                    .trim()
                    .parse::<i32>()
                    .ok()
            })
            .expect("Calculator did not start");
        std::thread::sleep(Duration::from_millis(800));
        let cap = MacCapturer::new(std::process::id() as i32);
        let began = Instant::now();
        let shot = match cap.capture(Some(pid)) {
            Ok(s) => s,
            Err(e) => panic!("{}", e.say()),
        };
        let first = began.elapsed();
        let again = Instant::now();
        let _ = cap.capture(Some(pid)).expect("second capture");
        let second = again.elapsed();
        let path = std::env::temp_dir().join("atlas-shot.jpg");
        std::fs::write(&path, &shot.jpeg).unwrap();
        eprintln!(
            "capture: {} bytes, {}x{} px, origin ({}, {}), scale {:.3}; first {:?}, second {:?} (grab {} ms, encode {} ms); saved {}",
            shot.jpeg.len(),
            shot.px_w,
            shot.px_h,
            shot.origin_x,
            shot.origin_y,
            shot.scale,
            first,
            second,
            shot.capture_ms,
            shot.encode_ms,
            path.display()
        );
        assert_eq!(&shot.jpeg[..2], &[0xFF, 0xD8]);
        assert!(shot.px_w > 100 && shot.px_h > 100);
    }
}
