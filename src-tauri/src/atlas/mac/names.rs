//! What gives a place on the screen its name (`capture::Eyes`): the live accessibility elements at a point, and
//! Apple's text recognition (Vision, the fast level) on a small part of the screen. The picture is read on this Mac
//! and goes nowhere: no file, no log, no network.

use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2::AnyThread;
use objc2_app_kit::NSRunningApplication;
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGImage, CGImageAlphaInfo,
};
use objc2_foundation::{NSArray, NSDictionary, NSRange};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel,
};

use super::act::element_at;
use super::ax::{is_secure, parent_of, set_timeout, AxElement, MacAx};
use crate::atlas::actuate::SYSTEM_UI_BUNDLES;
use crate::atlas::capture::Word;
use crate::atlas::model::{Node, NodeId, Rect};
use crate::atlas::walk::{short_action, AxNodeSource};

/// The smallest text that is looked for, in points. Vision's own default is a share of the picture's height.
const MIN_TEXT: f64 = 7.0;
/// Elements read at a point: the innermost and what it is in.
const LEVELS: usize = 5;
/// Between the two questions which element is there.
const HIT_AGAIN: Duration = Duration::from_millis(20);
/// Longest one of them may take.
const ELEMENT_TIME: Duration = Duration::from_millis(40);

/// The words in `img`, which shows `region` (global points), top to bottom and left to right.
pub(super) fn read_words(img: &CGImage, region: &Rect) -> Vec<Word> {
    let mut words = autoreleasepool(|_| recognised(img, region));
    // Vision answers in no order of the lines; those of one row of buttons are one line.
    words.sort_by(|a, b| a.rect.y.total_cmp(&b.rect.y));
    let (mut line, mut bottom) = (0, f64::NEG_INFINITY);
    for w in &mut words {
        if w.rect.y + w.rect.h / 2.0 >= bottom {
            line += 1;
            bottom = w.rect.y + w.rect.h;
        }
        w.line = line;
    }
    words.sort_by(|a, b| a.line.cmp(&b.line).then(a.rect.x.total_cmp(&b.rect.x)));
    words
}

/// The words of a line, each with its place in it as Vision counts.
fn word_ranges(text: &str) -> impl Iterator<Item = (&str, usize, usize)> {
    let mut at = 0;
    let words = text.split(' ').map(move |w| {
        let (from, n) = (at, w.encode_utf16().count());
        at += n + 1;
        (w, from, n)
    });
    words.filter(|(_, _, n)| *n > 0)
}

/// Whether an element of the process `owner` may be named for a click in the app `pid`.
fn may_name(owner: i32, pid: i32, bundle: Option<&str>) -> bool {
    owner == pid || bundle.is_some_and(|b| SYSTEM_UI_BUNDLES.contains(&b))
}

fn recognised(img: &CGImage, region: &Rect) -> Vec<Word> {
    // SAFETY: documented Vision calls on objects this function owns, all on this thread.
    unsafe {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Fast);
        // Names, not prose: a correction would only bend them.
        request.setUsesLanguageCorrection(false);
        request.setMinimumTextHeight((MIN_TEXT / region.h) as f32);
        let handler = VNImageRequestHandler::initWithCGImage_options(
            VNImageRequestHandler::alloc(),
            img,
            &NSDictionary::new(),
        );
        let requests = NSArray::from_slice(&[&*request as &VNRequest]);
        if handler.performRequests_error(&requests).is_err() {
            return Vec::new();
        }
        let mut words = Vec::new();
        for seen in request.results().iter().flatten() {
            let Some(best) = seen.topCandidates(1).firstObject() else {
                continue;
            };
            let text = best.string().to_string();
            for (word, from, n) in word_ranges(&text) {
                let range = NSRange::new(from, n);
                let Ok(there) = best.boundingBoxForRange_error(range) else {
                    continue;
                };
                // Shares of the picture, from its bottom left.
                let b = there.boundingBox();
                words.push(Word {
                    text: word.to_string(),
                    rect: Rect {
                        x: region.x + b.origin.x * region.w,
                        y: region.y + (1.0 - b.origin.y - b.size.height) * region.h,
                        w: b.size.width * region.w,
                        h: b.size.height * region.h,
                    },
                    line: 0,
                });
            }
        }
        words
    }
}

/// The element at a global point and what it is in, as in a snapshot. `None`: another app's than `pid`, or not to
/// be read.
pub(super) fn elements_at(pid: i32, x: f64, y: f64) -> Option<Vec<Node>> {
    let ax = MacAx::new();
    // Chromium answers the first question after a change from its last answer (`actuate::covered_by_other`).
    element_at(x, y);
    std::thread::sleep(HIT_AGAIN);
    let mut at = element_at(x, y).map(AxElement);
    if let Some(el) = &at {
        let mut owner = 0;
        // SAFETY: `el` is live and `owner` a valid out-pointer.
        unsafe { el.0.pid(std::ptr::NonNull::from(&mut owner)) };
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(owner);
        let bundle = app.and_then(|a| a.bundleIdentifier());
        if !may_name(owner, pid, bundle.map(|b| b.to_string()).as_deref()) {
            return None;
        }
    }
    let mut out = Vec::new();
    while let Some(el) = at.filter(|_| out.len() < LEVELS) {
        let deadline = Instant::now() + ELEMENT_TIME;
        set_timeout(&el.0, deadline);
        let Ok(a) = ax.read(&el, deadline) else {
            // What it is in may still have a name, but what it is itself is not known.
            return None;
        };
        let value = a.value.filter(|_| !is_secure(&el.0));
        out.push(Node {
            id: NodeId(out.len() as u32),
            parent: None,
            children: Vec::new(),
            role: a.role,
            subrole: a.subrole,
            title: a.title,
            desc: a.desc,
            identifier: a.identifier,
            value,
            actions: a
                .actions
                .iter()
                .filter_map(|n| short_action(n).map(str::to_string))
                .collect(),
            selected: a.selected,
            frame: a.frame,
        });
        at = parent_of(&el.0).map(AxElement);
    }
    Some(out)
}

/// Reads a small picture of nothing: the first call loads the recogniser.
pub(super) fn warm() {
    let side = 64;
    // SAFETY: a bitmap that CoreGraphics allocates and keeps itself.
    let img = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            side,
            side,
            8,
            4 * side,
            CGColorSpace::new_device_rgb().as_deref(),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .and_then(|c| CGBitmapContextCreateImage(Some(&c)));
    let region = Rect {
        x: 0.0,
        y: 0.0,
        w: side as f64,
        h: side as f64,
    };
    if let Some(img) = img {
        read_words(&img, &region);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::rc::{autoreleasepool, Allocated, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CFRetained, CGPoint};
    use objc2_foundation::{NSDictionary, NSString};
    use std::time::Instant;

    /// The words (text, x, y of the top left in points) in the system font on a white picture of `w` x `h` points
    /// at 2 pixels a point. Drawn into memory: no screen, no window.
    fn drawn(w: f64, h: f64, texts: &[(&str, f64, f64)]) -> CFRetained<CGImage> {
        let (pw, ph) = (w as isize * 2, h as isize * 2);
        // SAFETY: documented AppKit calls with arguments of the documented types; the context is put back.
        unsafe {
            let space = NSString::from_str("NSDeviceRGBColorSpace");
            let rep: Allocated<AnyObject> = msg_send![class!(NSBitmapImageRep), alloc];
            let rep: Option<Retained<AnyObject>> = msg_send![rep,
                initWithBitmapDataPlanes: std::ptr::null_mut::<*mut u8>(),
                pixelsWide: pw, pixelsHigh: ph, bitsPerSample: 8isize, samplesPerPixel: 4isize,
                hasAlpha: true, isPlanar: false, colorSpaceName: &*space,
                bytesPerRow: 0isize, bitsPerPixel: 0isize];
            let rep = rep.expect("a bitmap");
            let ctx: Option<Retained<AnyObject>> =
                msg_send![class!(NSGraphicsContext), graphicsContextWithBitmapImageRep: &*rep];
            let ctx = ctx.expect("a context");
            let () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
            let () = msg_send![class!(NSGraphicsContext), setCurrentContext: &*ctx];
            let white: Retained<AnyObject> = msg_send![class!(NSColor), whiteColor];
            let () = msg_send![&*white, set];
            let all = objc2_core_foundation::CGRect::new(
                CGPoint::new(0.0, 0.0),
                objc2_core_foundation::CGSize::new(pw as f64, ph as f64),
            );
            let path: Retained<AnyObject> =
                msg_send![class!(NSBezierPath), bezierPathWithRect: all];
            let () = msg_send![&*path, fill];
            let font: Retained<AnyObject> = msg_send![class!(NSFont), systemFontOfSize: 26.0f64];
            let key = NSString::from_str("NSFont");
            let attrs = NSDictionary::from_slices(&[&*key], &[&*font]);
            for (text, x, y) in texts {
                let text = NSString::from_str(text);
                let size: objc2_core_foundation::CGSize =
                    msg_send![&*text, sizeWithAttributes: &*attrs];
                let at = CGPoint::new(x * 2.0, ph as f64 - y * 2.0 - size.height);
                let () = msg_send![&*text, drawAtPoint: at, withAttributes: &*attrs];
            }
            let () = msg_send![&*ctx, flushGraphics];
            let () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
            let img: *mut CGImage = msg_send![&*rep, CGImage];
            CFRetained::retain(std::ptr::NonNull::new(img).expect("an image"))
        }
    }

    #[test]
    fn the_words_of_a_line_are_found_and_the_gaps_between_them_skipped() {
        // Vision counts in UTF-16, and may raise for a range of nothing.
        let got: Vec<_> = word_ranges(" Save  \u{1F600} as ").collect();
        assert_eq!(got, [("Save", 1, 4), ("\u{1F600}", 7, 2), ("as", 10, 2)]);
        assert_eq!(word_ranges("").count(), 0);
        assert_eq!(word_ranges("  ").count(), 0);
    }

    #[test]
    fn only_the_app_that_is_driven_and_the_systems_own_ui_are_named() {
        assert!(may_name(5, 5, None));
        assert!(may_name(
            9,
            5,
            Some("com.apple.appkit.xpc.openAndSavePanelService")
        ));
        assert!(!may_name(9, 5, Some("com.agilebits.onepassword7")));
        assert!(!may_name(9, 5, Some("com.apple.SecurityAgent")));
        assert!(!may_name(9, 5, None));
    }

    #[test]
    fn vision_reads_the_labels_of_a_drawn_picture_where_they_are() {
        autoreleasepool(|_| {
            let region = Rect {
                x: 1000.0,
                y: 300.0,
                w: 600.0,
                h: 60.0,
            };
            let img = drawn(
                600.0,
                60.0,
                &[("Cancel", 60.0, 20.0), ("Send message", 300.0, 20.0)],
            );
            let began = Instant::now();
            let words = read_words(&img, &region);
            let first = began.elapsed();
            let began = Instant::now();
            read_words(&img, &region);
            eprintln!("60 pt strip: first {first:?}, then {:?}", began.elapsed());
            let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
            assert_eq!(texts, ["Cancel", "Send", "message"]);
            for (w, x) in words.iter().zip([1060.0, 1300.0]) {
                assert!((w.rect.x - x).abs() < 6.0, "{w:?}");
                assert!(w.rect.y > 312.0 && w.rect.y + w.rect.h < 345.0, "{w:?}");
            }
            let one = |x| crate::atlas::resolver::text_at(&words, x, 329.0).map(|t| t.name);
            assert_eq!(one(1075.0).as_deref(), Some("Cancel"));
            assert_eq!(one(1340.0).as_deref(), Some("Send message"));
        });
    }

    #[test]
    fn vision_reads_small_text_in_the_picture_of_a_whole_window() {
        autoreleasepool(|_| {
            let region = Rect {
                x: 0.0,
                y: 0.0,
                w: 1200.0,
                h: 800.0,
            };
            let names: Vec<String> = (0..40).map(|i| format!("Folder {}", 100 + i)).collect();
            let mut texts: Vec<(&str, f64, f64)> = names
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    (
                        n.as_str(),
                        40.0 + 200.0 * (i % 5) as f64,
                        40.0 + 80.0 * (i / 5) as f64,
                    )
                })
                .collect();
            texts.push(("Export", 1100.0, 760.0));
            let img = drawn(1200.0, 800.0, &texts);
            let began = Instant::now();
            let words = read_words(&img, &region);
            eprintln!(
                "1200x800 window, {} words: {:?}",
                words.len(),
                began.elapsed()
            );
            let at = words.iter().find(|w| w.text == "Export").expect("Export");
            assert!((at.rect.x - 1100.0).abs() < 8.0 && (at.rect.y - 760.0).abs() < 12.0);
        });
    }
}
