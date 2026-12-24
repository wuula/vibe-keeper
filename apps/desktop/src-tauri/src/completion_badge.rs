//! Native icon composition only; the business decision comes from the shared core observer.
use tauri::Manager;

pub(super) fn sync(app: &tauri::AppHandle) {
    let latest = app.clone();
    // Read the latest state on the UI thread: a queued update cannot reapply an older dot.
    let _ = app.run_on_main_thread(move || {
        let enabled = latest
            .state::<super::attention::SharedAttention>()
            .lock()
            .is_ok_and(|state| state.has_completion_dot());
        if let Some(window) = latest
            .get_webview_window("main")
            .or_else(|| latest.get_webview_window("mini"))
        {
            static REPORTED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            let failed = apply(&window, enabled).is_err();
            let previously_failed = REPORTED.swap(failed, std::sync::atomic::Ordering::Relaxed);
            if failed && !previously_failed {
                eprintln!("completion badge update unavailable");
            }
        }
    });
}

#[cfg(target_os = "macos")]
fn apply(_window: &tauri::WebviewWindow, enabled: bool) -> tauri::Result<()> {
    vibe_platform::set_completion_dock_dot(enabled)
        .map_err(|error| tauri::Error::Io(std::io::Error::other(error.to_string())))
}

#[cfg(target_os = "windows")]
fn apply(window: &tauri::WebviewWindow, enabled: bool) -> tauri::Result<()> {
    let pixels = red_dot_rgba();
    let icon = enabled.then(|| tauri::image::Image::new(&pixels, 32, 32));
    window.set_overlay_icon(icon)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn apply(_window: &tauri::WebviewWindow, _enabled: bool) -> tauri::Result<()> {
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
fn red_dot_rgba() -> Vec<u8> {
    let mut pixels = vec![0; 32 * 32 * 4];
    for y in 0_i32..32 {
        for x in 0_i32..32 {
            let distance = (2 * x - 31).pow(2) + (2 * y - 31).pow(2);
            let color = if distance <= 24 * 24 {
                [239, 68, 68, 255]
            } else if distance <= 28 * 28 {
                [255, 255, 255, 255]
            } else {
                [0, 0, 0, 0]
            };
            let offset = usize::try_from((y * 32 + x) * 4).expect("bounded icon coordinate");
            pixels[offset..offset + 4].copy_from_slice(&color);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    #[test]
    fn overlay_has_an_opaque_red_center_white_outline_and_transparent_corners() {
        let pixels = super::red_dot_rgba();
        let pixel = |x: usize, y: usize| &pixels[(y * 32 + x) * 4..(y * 32 + x + 1) * 4];
        assert_eq!(pixels.len(), 32 * 32 * 4);
        assert_eq!(pixel(16, 16), [239, 68, 68, 255]);
        assert_eq!(pixel(16, 2), [255, 255, 255, 255]);
        for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31)] {
            assert_eq!(pixel(x, y), [0, 0, 0, 0]);
        }
    }
}
