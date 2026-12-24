use crate::PlatformError;
use std::sync::Mutex;

const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
static CLIPBOARD_ACCESS: Mutex<()> = Mutex::new(());

fn unavailable() -> PlatformError {
    PlatformError::unavailable("clipboard is unavailable")
}

fn validate_text(text: &str) -> Result<(), PlatformError> {
    if text.len() > MAX_CLIPBOARD_BYTES || text.contains('\0') {
        return Err(unavailable());
    }
    Ok(())
}

/// Reads bounded plain text without retaining clipboard history.
/// # Errors
/// Returns unavailable for inaccessible, occupied or oversized clipboard content.
pub fn read_clipboard_text() -> Result<String, PlatformError> {
    let _access = CLIPBOARD_ACCESS.try_lock().map_err(|_| unavailable())?;
    let mut clipboard = arboard::Clipboard::new().map_err(|_| unavailable())?;
    let text = match clipboard.get_text() {
        Ok(text) => text,
        Err(arboard::Error::ContentNotAvailable) => String::new(),
        Err(_) => return Err(unavailable()),
    };
    validate_text(&text)?;
    Ok(text)
}

/// Writes only bounded plain text to the local system clipboard.
/// # Errors
/// Returns unavailable for invalid text or an inaccessible or occupied clipboard.
pub fn write_clipboard_text(text: &str) -> Result<(), PlatformError> {
    validate_text(text)?;
    let _access = CLIPBOARD_ACCESS.try_lock().map_err(|_| unavailable())?;
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text))
        .map_err(|_| unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_plain_text_budget_counts_utf8_without_normalizing() {
        for text in ["", "中\r\n文\t🙂", "\u{1b}[200~", "a\rb\nc"] {
            assert!(validate_text(text).is_ok());
        }
        assert!(validate_text(&"x".repeat(MAX_CLIPBOARD_BYTES)).is_ok());
        assert!(validate_text(&"x".repeat(MAX_CLIPBOARD_BYTES + 1)).is_err());
        assert!(validate_text(&"中".repeat(MAX_CLIPBOARD_BYTES / 3 + 1)).is_err());
        assert!(validate_text("before\0after").is_err());
    }

    #[test]
    fn clipboard_failures_do_not_expose_content() {
        let error = validate_text("private\0content").unwrap_err().to_string();
        assert!(!error.contains("private"));
        assert!(!error.contains("content"));
    }
}
