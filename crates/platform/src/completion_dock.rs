//! App-owned Dock icon composition. No notification authorization or persistent icon changes.
#![allow(unsafe_code)]

use std::cell::RefCell;

use block2::RcBlock;
use objc2::{AnyThread, MainThreadMarker, rc::Retained, runtime::Bool};
use objc2_app_kit::{NSApplication, NSBezierPath, NSColor, NSCompositingOperation, NSImage};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use crate::PlatformError;

struct DockImages {
    original: Retained<NSImage>,
    marked: Retained<NSImage>,
    enabled: bool,
}

thread_local! {
    // AppKit objects and the cache never leave the application's main thread.
    static IMAGES: RefCell<Option<DockImages>> = const { RefCell::new(None) };
}

/// Shows a plain red completion dot at the top right of this process's Dock icon.
///
/// # Errors
/// Returns an unavailable error off the main thread or when the original icon is missing.
pub fn set_completion_dock_dot(enabled: bool) -> Result<(), PlatformError> {
    let main = MainThreadMarker::new()
        .ok_or_else(|| PlatformError::unavailable("Dock icon update needs main thread"))?;
    let app = NSApplication::sharedApplication(main);
    IMAGES.with(|images| {
        let mut images = images.borrow_mut();
        if images.is_none() {
            // Do not replace the startup icon before a completion actually needs a dot.
            if !enabled {
                return Ok(());
            }
            // AppKit mutates its shared application-icon image when a new icon is set.
            // Detach the original pixels: retaining that shared image would retain the dot.
            let original_data = app
                .applicationIconImage()
                .and_then(|image| image.TIFFRepresentation())
                .ok_or_else(|| PlatformError::unavailable("Dock application icon unavailable"))?;
            let original =
                NSImage::initWithData(NSImage::alloc(), &original_data).ok_or_else(|| {
                    PlatformError::unavailable("Dock application icon copy unavailable")
                })?;
            let marked = marked_image(original.clone());
            *images = Some(DockImages {
                original,
                marked,
                enabled: false,
            });
        }
        let Some(images) = images.as_mut() else {
            return Err(PlatformError::unavailable("Dock icon cache unavailable"));
        };
        if images.enabled == enabled {
            return Ok(());
        }
        let icon = if enabled {
            &images.marked
        } else {
            &images.original
        };
        // SAFETY: Some contains a retained, valid image; all AppKit mutation is on main.
        unsafe {
            app.setApplicationIconImage(Some(icon));
        }
        let tile = app.dockTile();
        tile.setBadgeLabel(None);
        tile.display();
        images.enabled = enabled;
        Ok(())
    })
}

fn marked_image(original: Retained<NSImage>) -> Retained<NSImage> {
    // ADR0537: same 512 canvas as the icon, so the Dock shows the artwork at full size with
    // or without the dot. The icon follows Apple's template (tile 824/1024 with a transparent
    // margin), which leaves room for the dot on the tile's top-right corner.
    let size = NSSize::new(512.0, 512.0);
    let draw = RcBlock::new(move |_dirty: NSRect| {
        original.drawInRect_fromRect_operation_fraction(
            NSRect::new(NSPoint::new(0.0, 0.0), size),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
            NSCompositingOperation::SourceOver,
            1.0,
        );
        // 172/512 keeps the on-screen size of the former 192/560 dot (about 12pt at a 35pt
        // Dock), 4 units inside the canvas edge and clear of the glyph's arrowhead. Judge the
        // small rendering, not just the full-size export. No outline: plain red dot.
        // The context is unflipped: a high y coordinate is the icon's top edge.
        NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 45.0 / 255.0, 61.0 / 255.0, 1.0).set();
        NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
            NSPoint::new(336.0, 336.0),
            NSSize::new(172.0, 172.0),
        ))
        .fill();
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(size, false, &draw)
}

#[cfg(test)]
mod tests {
    #[test]
    fn off_main_update_is_rejected_without_creating_an_application() {
        assert!(super::set_completion_dock_dot(true).is_err());
        assert!(super::set_completion_dock_dot(false).is_err());
    }
}
