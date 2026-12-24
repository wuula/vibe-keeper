//! Inline images only: no URLs, local paths, files or native configuration writes.
use crate::LiveCodexError;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

/// Validates bounded raster data and builds the official `UserInput` image/url shape.
/// # Errors
/// Rejects unknown types, corrupt base64/signatures, controls and size/count limits.
pub fn image_input(text: &str, images: &[String]) -> Result<Vec<Value>, LiveCodexError> {
    if images.len() > 4
        || (images.is_empty() && text.trim().is_empty())
        || text.len() > 8192
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(LiveCodexError::Rejected);
    }
    let mut input = Vec::new();
    if !text.is_empty() {
        input.push(json!({"type":"text","text":text,"text_elements":[]}));
    }
    let mut total = 0;
    for image in images {
        if image.len() > 2_800_000 {
            return Err(LiveCodexError::Rejected);
        }
        let (prefix, encoded) = image.split_once(',').ok_or(LiveCodexError::Rejected)?;
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| LiveCodexError::Rejected)?;
        total += bytes.len();
        let valid = match prefix {
            "data:image/png;base64" => {
                bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16) == Some(b"IHDR")
            }
            "data:image/jpeg;base64" => {
                bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9])
            }
            "data:image/webp;base64" => {
                bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
            }
            _ => false,
        };
        if !valid || bytes.is_empty() || bytes.len() > 2 * 1024 * 1024 || total > 4 * 1024 * 1024 {
            return Err(LiveCodexError::Rejected);
        }
        input.push(json!({"type":"image","url":image}));
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYGAAAAAEAAH2FzhVAAAAAElFTkSuQmCC";
    #[test]
    fn raster_only_inputs_are_bounded_and_never_accept_paths_or_svg() {
        assert_eq!(
            image_input("", &[PNG.into()]).unwrap(),
            vec![json!({"type":"image","url":PNG})]
        );
        for bad in [
            "/etc/passwd",
            "https://example.test/image.png",
            "data:image/svg+xml;base64,PHN2Zy8+",
            "data:image/png;base64,ZmFrZQ==",
        ] {
            assert!(image_input("", &[bad.into()]).is_err());
        }
        assert!(image_input("", &vec![PNG.into(); 5]).is_err());
        assert!(image_input("\0", &[PNG.into()]).is_err());
        let large = format!(
            "data:image/png;base64,{}",
            STANDARD.encode(vec![0; 2 * 1024 * 1024 + 1])
        );
        assert!(image_input("", &[large]).is_err());
        let sized = |size: usize| {
            let mut bytes = STANDARD.decode(PNG.split_once(',').unwrap().1).unwrap();
            bytes.resize(size, 0);
            format!("data:image/png;base64,{}", STANDARD.encode(bytes))
        };
        assert!(image_input("", &[sized(2 * 1024 * 1024 + 1)]).is_err());
        assert!(image_input("", &vec![sized(1536 * 1024); 3]).is_err());
        assert!(image_input("exact\ntext", &vec![sized(1024 * 1024); 4]).is_ok());
    }
}
