//! The main window beside System Settings, so that the help of the setup can be read while a permission is switched on
//! there.

use std::sync::Mutex;
use std::time::Duration;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSScreen, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use tauri::{AppHandle, Manager, WebviewWindow};

use crate::atlas::mac::capture::window_of;
use crate::atlas::model::Rect;
use crate::atlas::overlay::flip_y;

const SETTINGS: &str = "com.apple.systempreferences";
/// How wide the window is: what System Settings leaves free to its right, within these.
const WIDTH: (f64, f64) = (360.0, 460.0);
const GAP: f64 = 8.0;
/// System Settings is given this long to open.
const LOOKS: u32 = 20;
const LOOK: Duration = Duration::from_millis(100);

/// Where the window was before, while it stands beside System Settings.
static BEFORE: Mutex<Option<Rect>> = Mutex::new(None);

/// The frame at the right edge of `area` for a window of this height, beside `settings` (all from the top left).
fn frame_beside(area: &Rect, settings: Option<&Rect>, height: f64) -> Rect {
    let right = area.x + area.w;
    let free = settings.map_or(WIDTH.1, |s| right - (s.x + s.w) - GAP);
    let w = free.clamp(WIDTH.0, WIDTH.1).min(area.w);
    let h = height.min(area.h);
    let y = settings.map_or(area.y + (area.h - h) / 2.0, |s| s.y);
    Rect {
        x: right - w,
        y: y.clamp(area.y, area.y + area.h - h),
        w,
        h,
    }
}

/// Puts the main window beside System Settings and before the other windows; the keyboard stays where it is. Not on
/// the main thread: System Settings may still be opening.
#[tauri::command(async)]
pub fn window_beside_settings(app: AppHandle, on: bool) -> Result<(), String> {
    let settings = if on { settings_window() } else { None };
    let to = app.clone();
    app.run_on_main_thread(move || {
        if on {
            let _ = put_beside(&to, settings);
        } else if put_back(&to) {
            // System Settings is done with: the person goes on here.
            crate::shell::show_main(&to);
            // Also where macOS does not let Atlas take the focus.
            if let Some(window) = to.get_webview_window(crate::shell::MAIN) {
                if let Some(window) = native(&window) {
                    window.orderFrontRegardless();
                }
            }
        }
    })
    .map_err(|e| e.to_string())
}

/// Its window, once it stands still.
fn settings_window() -> Option<Rect> {
    let mut last = None;
    for _ in 0..LOOKS {
        let now = window_of(SETTINGS);
        if now.is_some() && now == last {
            break;
        }
        last = now;
        std::thread::sleep(LOOK);
    }
    last
}

fn native(window: &WebviewWindow) -> Option<&NSWindow> {
    let it = window.ns_window().ok()?;
    // SAFETY: the live NSWindow of `window`, used on the main thread only (every caller has its marker).
    Some(unsafe { &*(it as *const NSWindow) })
}

fn rect_of(f: NSRect) -> Rect {
    Rect {
        x: f.origin.x,
        y: f.origin.y,
        w: f.size.width,
        h: f.size.height,
    }
}

fn ns_rect(r: &Rect) -> NSRect {
    NSRect::new(NSPoint::new(r.x, r.y), NSSize::new(r.w, r.h))
}

fn put_beside(app: &AppHandle, settings: Option<Rect>) -> Option<()> {
    let mtm = MainThreadMarker::new()?;
    let main = app.get_webview_window(crate::shell::MAIN)?;
    let (_, window) = (main.unminimize(), native(&main)?);
    let screens = NSScreen::screens(mtm);
    let primary = screens.iter().next()?.frame().size.height;
    let under = |r: &Rect| {
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        screens.iter().find(|s| {
            let f = flip_y(&rect_of(s.frame()), primary);
            x >= f.x && x < f.x + f.w && y >= f.y && y < f.y + f.h
        })
    };
    let screen = (settings.as_ref().and_then(under))
        .or_else(|| window.screen())
        .or_else(|| screens.iter().next())?;
    let area = flip_y(&rect_of(screen.visibleFrame()), primary);
    let now = rect_of(window.frame());
    let before = *BEFORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert(now);
    let to = frame_beside(&area, settings.as_ref(), before.h);
    window.setFrame_display(ns_rect(&flip_y(&to, primary)), true);
    window.orderFrontRegardless();
    Some(())
}

/// The window is as it was before `window_beside_settings`. Whether it stood there, and is not closed. On the main
/// thread.
pub fn put_back(app: &AppHandle) -> bool {
    let before = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let main = app.get_webview_window(crate::shell::MAIN);
    let (Some(before), Some(main), Some(_)) = (before, main, MainThreadMarker::new()) else {
        return false;
    };
    if let Some(window) = native(&main) {
        window.setFrame_display(ns_rect(&before), true);
    }
    main.is_visible().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn it_stands_at_the_right_edge_beside_system_settings() {
        // 1440 x 900 with a menu bar and a Dock; System Settings in the middle.
        let area = r(0.0, 25.0, 1440.0, 805.0);
        let settings = r(350.0, 100.0, 715.0, 600.0);
        let w = frame_beside(&area, Some(&settings), 700.0);
        assert_eq!(w, r(1073.0, 100.0, 367.0, 700.0));
        assert!(w.x >= settings.x + settings.w, "nothing is covered");
        // On a wide screen it does not get wider than it has to be.
        let wide = r(0.0, 25.0, 2560.0, 1300.0);
        let w = frame_beside(&wide, Some(&settings), 700.0);
        assert_eq!((w.x, w.w), (2100.0, 460.0));
    }

    #[test]
    fn it_stays_on_the_screen_and_wide_enough_to_read() {
        let area = r(-1280.0, 25.0, 1280.0, 695.0);
        for settings in [
            None,
            Some(r(-400.0, 600.0, 715.0, 600.0)),
            Some(r(-1280.0, -50.0, 715.0, 600.0)),
        ] {
            let w = frame_beside(&area, settings.as_ref(), 700.0);
            assert_eq!(w.x + w.w, 0.0);
            assert!((WIDTH.0..=WIDTH.1).contains(&w.w));
            assert!(w.y >= area.y && w.y + w.h <= area.y + area.h, "{w:?}");
        }
    }
}
