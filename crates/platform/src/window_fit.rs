//! ADR0593: maximized windows leave room for the Dock.
//!
//! After a display is unplugged, a running process can keep an outdated
//! `NSScreen.visibleFrame` that ignores the Dock, so every maximize covers it. A new
//! process always reads the current area; its answer corrects this one when they differ.
#![allow(unsafe_code)]

use std::{
    cell::{Cell, RefCell},
    process::{Command, Stdio},
    ptr::NonNull,
    time::Duration,
};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::{
    MainThreadMarker,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Imp, Sel},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationDidBecomeActiveNotification,
    NSApplicationDidChangeScreenParametersNotification, NSScreen, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize};

use crate::PlatformError;

/// Rounding differences are not a different area.
const TOLERANCE: f64 = 1.0;
/// The Dock follows a display change a moment later.
const DOCK_SETTLE: Duration = Duration::from_secs(2);
/// Fixed script without input: one line per screen, its frame and then its usable area.
const READ_SCREENS: &str = "ObjC.import('AppKit'); $.NSScreen.screens.js.map(s => \
    [s.frame, s.visibleFrame].map(r => [r.origin.x, r.origin.y, r.size.width, r.size.height]\
    .join(' ')).join(' ')).join('\\n')";
const STANDARD_FRAME_TYPES: &std::ffi::CStr =
    c"{CGRect={CGPoint=dd}{CGSize=dd}}@:@{CGRect={CGPoint=dd}{CGSize=dd}}";

#[derive(Clone, Copy, Debug, PartialEq)]
struct Screen {
    frame: NSRect,
    usable: NSRect,
}

thread_local! {
    static OBSERVING: Cell<bool> = const { Cell::new(false) };
    static READING: Cell<bool> = const { Cell::new(false) };
    // Only screens whose in-process value is outdated.
    static CORRECTIONS: RefCell<Vec<Screen>> = const { RefCell::new(Vec::new()) };
}

/// Keeps this application's maximized windows inside the area the Dock leaves free.
///
/// # Errors
/// Returns an unavailable error off the main thread.
pub fn keep_maximized_windows_clear_of_dock() -> Result<(), PlatformError> {
    MainThreadMarker::new()
        .ok_or_else(|| PlatformError::unavailable("Window fitting needs main thread"))?;
    if OBSERVING.replace(true) {
        return Ok(());
    }
    let activated = RcBlock::new(|_: NonNull<NSNotification>| check(Duration::ZERO));
    let rearranged = RcBlock::new(|_: NonNull<NSNotification>| {
        CORRECTIONS.with_borrow_mut(Vec::clear);
        check(DOCK_SETTLE);
    });
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: AppKit posts both on the main thread and the blocks capture nothing. The
    // center retains the observers, which stay registered for the application's lifetime.
    unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidBecomeActiveNotification),
            None,
            None,
            &activated,
        );
        center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &rearranged,
        );
    }
    Ok(())
}

/// Reads the real screen areas in the background, one reader at a time.
fn check(delay: Duration) {
    if READING.replace(true) {
        return;
    }
    let started = std::thread::Builder::new()
        .name("usable-screen-area".into())
        .spawn(move || {
            std::thread::sleep(delay);
            let screens = read_screens();
            DispatchQueue::main().exec_async(move || {
                READING.set(false);
                if let (Some(main), Some(screens)) = (MainThreadMarker::new(), screens) {
                    apply(main, &screens);
                }
            });
        });
    if started.is_err() {
        READING.set(false);
    }
}

fn read_screens() -> Option<Vec<Screen>> {
    let output = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", READ_SCREENS])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_screens(&String::from_utf8_lossy(&output.stdout)))?
}

fn parse_screens(text: &str) -> Option<Vec<Screen>> {
    let rect = |v: &[f64]| NSRect::new(NSPoint::new(v[0], v[1]), NSSize::new(v[2], v[3]));
    text.lines()
        .map(|line| {
            let values: Vec<f64> = line
                .split_whitespace()
                .map(|value| value.parse().ok().filter(|value: &f64| value.is_finite()))
                .collect::<Option<_>>()?;
            (values.len() == 8).then(|| Screen {
                frame: rect(&values[..4]),
                usable: rect(&values[4..]),
            })
        })
        .collect()
}

fn apply(main: MainThreadMarker, actual: &[Screen]) {
    let own: Vec<Screen> = NSScreen::screens(main)
        .iter()
        .map(|screen| Screen {
            frame: screen.frame(),
            usable: screen.visibleFrame(),
        })
        .collect();
    let windows = NSApplication::sharedApplication(main).windows();
    // Decided under the old area: with the new one these no longer count as maximized.
    let maximized: Vec<Retained<NSWindow>> = windows
        .iter()
        .filter(|window| is_maximized(window))
        .collect();
    CORRECTIONS.set(corrections(&own, actual));
    for window in &windows {
        provide_standard_frame(&window);
    }
    for window in maximized {
        let Some(screen) = window.screen() else {
            continue;
        };
        let usable = standard_frame(screen.frame(), screen.visibleFrame());
        if !same(window.frame(), usable) {
            window.setFrame_display(usable, true);
        }
    }
}

fn is_maximized(window: &NSWindow) -> bool {
    let style = window.styleMask();
    style.contains(NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable)
        && !style.contains(NSWindowStyleMask::FullScreen)
        && window.isVisible()
        && !window.inLiveResize()
        && window.isZoomed()
}

/// Screens known to both processes whose usable area differs in this one.
fn corrections(own: &[Screen], actual: &[Screen]) -> Vec<Screen> {
    actual
        .iter()
        .filter(|actual| {
            own.iter()
                .any(|own| same(own.frame, actual.frame) && !same(own.usable, actual.usable))
        })
        .copied()
        .collect()
}

fn standard_frame(screen: NSRect, default: NSRect) -> NSRect {
    CORRECTIONS.with_borrow(|corrections| {
        corrections
            .iter()
            .find(|correction| same(correction.frame, screen))
            .map_or(default, |correction| correction.usable)
    })
}

fn same(a: NSRect, b: NSRect) -> bool {
    [
        a.origin.x - b.origin.x,
        a.origin.y - b.origin.y,
        a.size.width - b.size.width,
        a.size.height - b.size.height,
    ]
    .iter()
    .all(|difference| difference.abs() <= TOLERANCE)
}

/// Answers `AppKit`'s question for the maximized size, which `tao`'s delegate leaves out,
/// so maximizing and restoring both keep working with the corrected area.
fn provide_standard_frame(window: &NSWindow) {
    let selector = sel!(windowWillUseStandardFrame:defaultFrame:);
    let Some(delegate) = window.delegate() else {
        return;
    };
    let object: &AnyObject = (*delegate).as_ref();
    let class: &AnyClass = object.class();
    if CORRECTIONS.with_borrow(Vec::is_empty) || class.instance_method(selector).is_some() {
        return;
    }
    // SAFETY: the implementation matches the selector's documented signature and the
    // encoding; adding a method the class lacks replaces nothing.
    let added = unsafe {
        objc2::ffi::class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            selector,
            std::mem::transmute::<
                extern "C-unwind" fn(&AnyObject, Sel, &NSWindow, NSRect) -> NSRect,
                Imp,
            >(will_use_standard_frame),
            STANDARD_FRAME_TYPES.as_ptr(),
        )
    };
    if added.as_bool() {
        // AppKit notes which methods a delegate has when it is assigned.
        window.setDelegate(None);
        window.setDelegate(Some(&delegate));
    }
}

extern "C-unwind" fn will_use_standard_frame(
    _: &AnyObject,
    _: Sel,
    window: &NSWindow,
    default: NSRect,
) -> NSRect {
    window
        .screen()
        .map_or(default, |screen| standard_frame(screen.frame(), default))
}

#[cfg(test)]
mod tests {
    use super::{Screen, corrections, parse_screens, read_screens};
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    fn screen(usable: NSRect) -> Screen {
        Screen {
            frame: rect(0.0, 0.0, 1512.0, 982.0),
            usable,
        }
    }

    #[test]
    fn only_an_outdated_area_is_corrected() {
        // Measured on the reported Mac: the running app missed the 59-point Dock.
        let outdated = screen(rect(0.0, 0.0, 1512.0, 949.0));
        let actual = screen(rect(0.0, 59.0, 1512.0, 890.0));
        assert_eq!(corrections(&[outdated], &[actual]), [actual]);
        assert_eq!(corrections(&[actual], &[actual]), []);
        // A screen this process does not know yet is not guessed at.
        let other = Screen {
            frame: rect(1512.0, 0.0, 1920.0, 1080.0),
            ..actual
        };
        assert_eq!(corrections(&[outdated], &[other]), []);
    }

    #[test]
    fn screen_lines_are_read_strictly() {
        assert_eq!(
            parse_screens("0 0 1512 982 0 59 1512 890\n"),
            Some(vec![screen(rect(0.0, 59.0, 1512.0, 890.0))])
        );
        assert_eq!(parse_screens("0 0 1512 982"), None);
        assert_eq!(parse_screens("0 0 1512 982 0 59 1512 NaN"), None);
    }

    #[test]
    fn the_system_reader_answers_in_the_expected_form() {
        assert!(read_screens().is_some());
    }
}
