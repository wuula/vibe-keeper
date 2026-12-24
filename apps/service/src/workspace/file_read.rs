//! ADR0429: read-only workspace file content for the built-in viewer.
//!
//! A first request reads the whole file once into a short-lived in-memory snapshot and returns
//! the first chunk; later chunks name the snapshot so every chunk belongs to one file version.
//! Content never leaves memory: no logs, no disk cache, no remote route.
use super::{ApiError, internal_error, invalid_request};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::Path;
use std::time::{Duration, Instant};
use vibe_protocol::{
    WORKSPACE_READ_CHUNK_BYTES, WORKSPACE_READ_IMAGE_MAX_BYTES, WORKSPACE_READ_TEXT_MAX_BYTES,
    WORKSPACE_WINDOW_MAX_LINES, WorkspaceFileChunk, WorkspaceFileKind, WorkspaceFileLineMatch,
    WorkspaceFileWindow, WorkspaceLineEnding, WorkspaceSearchFileLinesResult,
    WorkspaceTextEncoding,
};

const SNAPSHOT_TTL: Duration = Duration::from_secs(15);
const SNAPSHOT_MAX_COUNT: usize = 4;
const SNAPSHOT_MAX_BYTES: usize = 16 * 1024 * 1024;
const BOM: &[u8] = b"\xEF\xBB\xBF";

/// Classified file: header fields plus the content chunks are cut from (none for binary/too large).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileContent {
    pub kind: WorkspaceFileKind,
    pub size: u64,
    pub revision: String,
    pub mime: Option<&'static str>,
    pub encoding: Option<WorkspaceTextEncoding>,
    pub eol: Option<WorkspaceLineEnding>,
    pub content: Vec<u8>,
}

fn image_mime(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

/// ADR0504: videos the phone can play, by extension.
fn video_mime(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        _ => return None,
    })
}

fn line_ending(text: &[u8]) -> WorkspaceLineEnding {
    let (mut crlf, mut lf) = (0_usize, 0_usize);
    for (index, byte) in text.iter().enumerate() {
        if *byte == b'\n' {
            if index > 0 && text[index - 1] == b'\r' {
                crlf += 1;
            } else {
                lf += 1;
            }
        }
    }
    match (crlf, lf) {
        (0, 0) => WorkspaceLineEnding::None,
        (0, _) => WorkspaceLineEnding::Lf,
        (_, 0) => WorkspaceLineEnding::Crlf,
        _ => WorkspaceLineEnding::Mixed,
    }
}

/// Revision of exactly these bytes, as `read_file` reports it.
pub(super) fn revision_of(bytes: &[u8]) -> String {
    digest(bytes)
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

/// Reads and classifies one regular file that `path` names without following links.
///
/// The caller has already resolved `path` inside a verified root through
/// `vibe_platform::workspace_file_path`, which refuses symbolic links on every component.
pub(super) fn read_file(path: &Path) -> Result<FileContent, ApiError> {
    let unavailable = || invalid_request("file is unavailable");
    let file = std::fs::File::open(path).map_err(|_| unavailable())?;
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file() {
        return Err(invalid_request("only regular files can be viewed"));
    }
    let mime = image_mime(path);
    let limit = if mime.is_some() {
        WORKSPACE_READ_IMAGE_MAX_BYTES
    } else {
        WORKSPACE_READ_TEXT_MAX_BYTES
    };
    let too_large = |size: u64| FileContent {
        kind: WorkspaceFileKind::TooLarge,
        size,
        revision: format!("size:{size}"),
        mime: None,
        encoding: None,
        eol: None,
        content: Vec::new(),
    };
    if metadata.len() > limit {
        return Ok(too_large(metadata.len()));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    let size = bytes.len() as u64;
    // The file grew past the limit after the size check.
    if size > limit {
        return Ok(too_large(size));
    }
    let revision = digest(&bytes);
    if let Some(mime) = mime {
        return Ok(FileContent {
            kind: WorkspaceFileKind::Image,
            size,
            revision,
            mime: Some(mime),
            encoding: None,
            eol: None,
            content: bytes,
        });
    }
    let (encoding, text) = match bytes.strip_prefix(BOM) {
        Some(rest) => (WorkspaceTextEncoding::Utf8Bom, rest),
        None => (WorkspaceTextEncoding::Utf8, bytes.as_slice()),
    };
    if text.contains(&0) || std::str::from_utf8(text).is_err() {
        return Ok(FileContent {
            kind: WorkspaceFileKind::Binary,
            size,
            revision,
            mime: None,
            encoding: None,
            eol: None,
            content: Vec::new(),
        });
    }
    let eol = line_ending(text);
    let content = text.to_vec();
    Ok(FileContent {
        kind: WorkspaceFileKind::Text,
        size,
        revision,
        mime: None,
        encoding: Some(encoding),
        eol: Some(eol),
        content,
    })
}

/// ADR0491 phone limits: the base64 image must fit one relay frame (8 MiB).
pub(crate) const REMOTE_IMAGE_MAX_BYTES: u64 = 5 * 1024 * 1024;
pub(crate) const REMOTE_TEXT_MAX_BYTES: usize = 512 * 1024;

/// ADR0491: one local file a paired phone opened. Any regular file the user can read; links are
/// followed. Images up to 5 MiB, otherwise only the first 512 KiB of UTF-8 text.
pub(crate) fn read_remote_file(path: &Path) -> vibe_remote::RemoteFileView {
    use vibe_remote::RemoteFileKind;
    let view = |kind, size| vibe_remote::RemoteFileView {
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        size,
        kind,
        mime: None,
        data: None,
        text: None,
        truncated: false,
    };
    let opened = std::fs::File::open(path).ok().and_then(|file| {
        let metadata = file.metadata().ok()?;
        metadata.is_file().then_some((file, metadata.len()))
    });
    let Some((file, size)) = opened else {
        return view(RemoteFileKind::Unavailable, 0);
    };
    if let Some(mime) = video_mime(path) {
        // ADR0504: played on demand from `/v1/files/stream` or `/v1/files/chunk`.
        return vibe_remote::RemoteFileView {
            mime: Some(mime.to_owned()),
            ..view(RemoteFileKind::Video, size)
        };
    }
    if let Some(mime) = image_mime(path) {
        if size > REMOTE_IMAGE_MAX_BYTES {
            return view(RemoteFileKind::TooLarge, size);
        }
        let mut bytes = Vec::new();
        if file
            .take(REMOTE_IMAGE_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return view(RemoteFileKind::Unavailable, size);
        }
        if bytes.len() as u64 > REMOTE_IMAGE_MAX_BYTES {
            return view(RemoteFileKind::TooLarge, bytes.len() as u64);
        }
        return vibe_remote::RemoteFileView {
            mime: Some(mime.to_owned()),
            data: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
            ..view(RemoteFileKind::Image, size)
        };
    }
    let mut bytes = Vec::new();
    // BOM plus one byte past the limit tells whether the text was cut.
    if file
        .take((REMOTE_TEXT_MAX_BYTES + BOM.len() + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return view(RemoteFileKind::Unavailable, size);
    }
    let mut text = bytes.strip_prefix(BOM).unwrap_or(&bytes);
    let truncated = text.len() > REMOTE_TEXT_MAX_BYTES;
    if truncated {
        text = &text[..REMOTE_TEXT_MAX_BYTES];
    }
    if text.contains(&0) {
        return view(RemoteFileKind::Binary, size);
    }
    let text = match std::str::from_utf8(text) {
        Ok(text) => text,
        // The cut split one character: drop its leading bytes.
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&text[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return view(RemoteFileKind::Binary, size),
    };
    vibe_remote::RemoteFileView {
        text: Some(text.to_owned()),
        truncated,
        ..view(RemoteFileKind::Text, size)
    }
}

/// ADR0504: up to `length` bytes of a video from `offset`; `None` unless `path` is a readable
/// regular file with a video extension. Past the end yields no bytes.
pub(crate) fn read_remote_media(
    path: &Path,
    offset: u64,
    length: u64,
) -> Option<vibe_remote::RemoteMediaBytes> {
    use std::io::{Seek as _, SeekFrom};
    let mime = video_mime(path)?;
    let mut file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let size = metadata.len();
    let mut bytes = Vec::new();
    if offset < size && length > 0 {
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.take(length.min(size - offset))
            .read_to_end(&mut bytes)
            .ok()?;
    }
    Some(vibe_remote::RemoteMediaBytes { size, mime, bytes })
}

/// ADR0504: the first candidate that is a regular file, in the order given.
pub(crate) fn locate_remote_file<'a>(
    candidates: impl IntoIterator<Item = (&'a str, std::path::PathBuf)>,
) -> Option<String> {
    candidates
        .into_iter()
        .find(|(_, path)| std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()))
        .map(|(original, _)| original.to_owned())
}

fn chunk(
    file: &FileContent,
    snapshot_id: Option<String>,
    offset: u64,
) -> Result<WorkspaceFileChunk, ApiError> {
    let length = file.content.len();
    let start = usize::try_from(offset).map_err(|_| invalid_request("offset is out of range"))?;
    if start > length || (start % WORKSPACE_READ_CHUNK_BYTES != 0 && start != length) {
        return Err(invalid_request("offset is out of range"));
    }
    let end = length.min(start + WORKSPACE_READ_CHUNK_BYTES);
    Ok(WorkspaceFileChunk {
        kind: file.kind,
        size: file.size,
        revision: file.revision.clone(),
        mime: file.mime.map(str::to_owned),
        encoding: file.encoding,
        eol: file.eol,
        snapshot_id,
        offset: start as u64,
        content_length: length as u64,
        data_base64: base64::engine::general_purpose::STANDARD.encode(&file.content[start..end]),
        has_more: end < length,
    })
}

struct Snapshot {
    id: String,
    key: String,
    created: Instant,
    file: FileContent,
}

#[derive(Default)]
pub(crate) struct FileReadCache {
    snapshots: VecDeque<Snapshot>,
}

impl FileReadCache {
    /// Returns a later chunk of an existing snapshot for the same target and path.
    pub(super) fn next_chunk(
        &mut self,
        key: &str,
        snapshot_id: &str,
        offset: u64,
        now: Instant,
    ) -> Result<WorkspaceFileChunk, ApiError> {
        self.expire(now);
        let snapshot = self
            .snapshots
            .iter()
            .find(|snapshot| snapshot.id == snapshot_id && snapshot.key == key)
            .ok_or_else(|| {
                invalid_request("file snapshot expired or changed; read the file again")
            })?;
        chunk(&snapshot.file, Some(snapshot.id.clone()), offset)
    }

    /// Stores a freshly read file (when it has content) and returns its first chunk.
    pub(super) fn first_chunk(
        &mut self,
        key: String,
        file: FileContent,
        now: Instant,
    ) -> Result<WorkspaceFileChunk, ApiError> {
        self.expire(now);
        if file.content.is_empty() {
            return chunk(&file, None, 0);
        }
        if file.content.len() > SNAPSHOT_MAX_BYTES {
            return Err(internal_error());
        }
        while self.snapshots.len() >= SNAPSHOT_MAX_COUNT
            || self
                .snapshots
                .iter()
                .map(|snapshot| snapshot.file.content.len())
                .sum::<usize>()
                + file.content.len()
                > SNAPSHOT_MAX_BYTES
        {
            self.snapshots.pop_front();
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut first = chunk(&file, Some(id.clone()), 0)?;
        if first.has_more {
            self.snapshots.push_back(Snapshot {
                id,
                key,
                created: now,
                file,
            });
        } else {
            first.snapshot_id = None;
        }
        Ok(first)
    }

    fn expire(&mut self, now: Instant) {
        self.snapshots
            .retain(|snapshot| now.saturating_duration_since(snapshot.created) < SNAPSHOT_TTL);
    }
}

const WINDOW_MAX_BYTES: usize = 256 * 1024;
const BINARY_PROBE_BYTES: usize = 8192;

/// ADR0462 (M12-T18): streams one bounded line window from a large file without loading it whole.
pub(super) fn read_file_window(
    path: &Path,
    start_line: u64,
    max_lines: u32,
) -> Result<WorkspaceFileWindow, ApiError> {
    let unavailable = || invalid_request("file is unavailable");
    let mut file = std::fs::File::open(path).map_err(|_| unavailable())?;
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file() {
        return Err(invalid_request("only regular files can be viewed"));
    }
    let size = metadata.len();
    let mut probe = vec![0_u8; usize::try_from(size.min(BINARY_PROBE_BYTES as u64)).unwrap_or(0)];
    if !probe.is_empty() {
        let n = file.read(&mut probe).map_err(|_| unavailable())?;
        if probe[..n].contains(&0) {
            return Ok(WorkspaceFileWindow {
                size,
                start_line: start_line.max(1),
                end_line: start_line.max(1),
                lines: Vec::new(),
                has_more: false,
                binary: true,
            });
        }
    }
    let file = std::fs::File::open(path).map_err(|_| unavailable())?;
    let mut reader = BufReader::new(file);
    let first = start_line.max(1);
    let count = usize::try_from(max_lines.clamp(1, WORKSPACE_WINDOW_MAX_LINES)).unwrap_or(200);
    let mut current_line = 0_u64;
    let mut lines = Vec::new();
    let mut bytes_collected = 0_usize;
    let mut has_more = false;
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let read = reader
            .read_until(b'\n', &mut raw)
            .map_err(|_| unavailable())?;
        if read == 0 {
            break;
        }
        current_line += 1;
        if current_line < first {
            continue;
        }
        if lines.len() >= count || bytes_collected >= WINDOW_MAX_BYTES {
            has_more = true;
            break;
        }
        if raw.ends_with(b"\n") {
            raw.pop();
        }
        if raw.ends_with(b"\r") {
            raw.pop();
        }
        let text = String::from_utf8_lossy(&raw).into_owned();
        bytes_collected = bytes_collected.saturating_add(text.len() + 1);
        lines.push(text);
    }
    let end_line = if lines.is_empty() {
        first
    } else {
        first + u64::try_from(lines.len() - 1).unwrap_or(0)
    };
    Ok(WorkspaceFileWindow {
        size,
        start_line: first,
        end_line,
        lines,
        has_more,
        binary: false,
    })
}

/// ADR0462 (M12-T18): stream-searches lines of a large file with time and match budgets.
pub(super) fn search_file_lines(
    path: &Path,
    pattern: &regex::Regex,
    max_matches: usize,
    budget: Duration,
) -> Result<WorkspaceSearchFileLinesResult, ApiError> {
    let unavailable = || invalid_request("file is unavailable");
    let file = std::fs::File::open(path).map_err(|_| unavailable())?;
    if !file.metadata().map_err(|_| unavailable())?.is_file() {
        return Err(invalid_request("only regular files can be searched"));
    }
    let mut reader = BufReader::new(file);
    let started = Instant::now();
    let mut line_no = 0_u64;
    let mut matches = Vec::new();
    let mut truncated = false;
    let mut raw = Vec::new();
    loop {
        if started.elapsed() > budget {
            truncated = true;
            break;
        }
        raw.clear();
        let read = reader
            .read_until(b'\n', &mut raw)
            .map_err(|_| unavailable())?;
        if read == 0 {
            break;
        }
        line_no += 1;
        if line_no == 1 && raw[..raw.len().min(BINARY_PROBE_BYTES)].contains(&0) {
            return Ok(WorkspaceSearchFileLinesResult {
                matches: Vec::new(),
                truncated: false,
            });
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(found) = pattern.find(line) {
            if matches.len() >= max_matches {
                truncated = true;
                break;
            }
            let column =
                u32::try_from(line[..found.start()].encode_utf16().count() + 1).unwrap_or(u32::MAX);
            let preview: String = line.chars().take(200).collect();
            matches.push(WorkspaceFileLineMatch {
                line: line_no,
                column,
                preview,
            });
        }
    }
    Ok(WorkspaceSearchFileLinesResult { matches, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(directory: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = directory.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn text_keeps_encoding_and_line_endings_and_images_keep_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let plain = read_file(&write(directory.path(), "a.rs", b"fn a() {}\nfn b() {}\n")).unwrap();
        assert_eq!(plain.kind, WorkspaceFileKind::Text);
        assert_eq!(plain.encoding, Some(WorkspaceTextEncoding::Utf8));
        assert_eq!(plain.eol, Some(WorkspaceLineEnding::Lf));
        assert!(plain.revision.starts_with("sha256:"));
        let bom = read_file(&write(
            directory.path(),
            "b.txt",
            b"\xEF\xBB\xBFhi\r\nthere\r\n",
        ))
        .unwrap();
        assert_eq!(bom.encoding, Some(WorkspaceTextEncoding::Utf8Bom));
        assert_eq!(bom.eol, Some(WorkspaceLineEnding::Crlf));
        assert_eq!(bom.content, b"hi\r\nthere\r\n");
        assert_eq!(bom.size, 14);
        let mixed = read_file(&write(directory.path(), "c", b"a\r\nb\nc")).unwrap();
        assert_eq!(mixed.eol, Some(WorkspaceLineEnding::Mixed));
        let unicode = read_file(&write(directory.path(), "d.md", "# 标题\n".as_bytes())).unwrap();
        assert_eq!(unicode.kind, WorkspaceFileKind::Text);
        let image = read_file(&write(directory.path(), "e.PNG", b"\x89PNG\0data")).unwrap();
        assert_eq!(image.kind, WorkspaceFileKind::Image);
        assert_eq!(image.mime, Some("image/png"));
        assert_eq!(image.content, b"\x89PNG\0data");
        let empty = read_file(&write(directory.path(), "f.txt", b"")).unwrap();
        assert_eq!(empty.kind, WorkspaceFileKind::Text);
        assert_eq!(empty.eol, Some(WorkspaceLineEnding::None));
    }

    #[test]
    fn remote_media_reads_video_ranges_and_locates_the_first_regular_file() {
        use vibe_remote::RemoteFileKind;
        let directory = tempfile::tempdir().unwrap();
        let video = write(directory.path(), "clip.MP4", b"0123456789");
        let view = read_remote_file(&video);
        assert_eq!(
            (view.kind, view.size, view.mime.as_deref(), view.data),
            (RemoteFileKind::Video, 10, Some("video/mp4"), None)
        );
        let part = read_remote_media(&video, 7, 100).unwrap();
        assert_eq!(
            (part.size, part.mime, part.bytes),
            (10, "video/mp4", b"789".to_vec())
        );
        assert!(read_remote_media(&video, 10, 4).unwrap().bytes.is_empty());
        assert!(read_remote_media(&video, 0, 0).unwrap().bytes.is_empty());
        assert_eq!(
            read_remote_media(&write(directory.path(), "a.mov", b"x"), 0, 1)
                .unwrap()
                .mime,
            "video/quicktime"
        );
        assert!(read_remote_media(&write(directory.path(), "a.html", b"<p>"), 0, 3).is_none());
        assert!(read_remote_media(&directory.path().join("missing.mp4"), 0, 3).is_none());
        std::fs::create_dir(directory.path().join("dir.mp4")).unwrap();
        assert!(read_remote_media(&directory.path().join("dir.mp4"), 0, 3).is_none());
        let found = locate_remote_file([
            ("/missing", directory.path().join("missing.jpg")),
            ("/dir", directory.path().join("dir.mp4")),
            ("/clip", video.clone()),
            ("/again", video),
        ]);
        assert_eq!(found.as_deref(), Some("/clip"));
        assert_eq!(
            locate_remote_file([("/missing", directory.path().join("missing.jpg"))]),
            None
        );
    }

    #[test]
    fn remote_reads_images_text_and_cuts_on_character_boundaries() {
        use vibe_remote::RemoteFileKind;
        let directory = tempfile::tempdir().unwrap();
        let image = read_remote_file(&write(directory.path(), "a.PNG", b"\x89PNG"));
        assert_eq!(image.kind, RemoteFileKind::Image);
        assert_eq!(image.mime.as_deref(), Some("image/png"));
        assert_eq!(image.data.as_deref(), Some("iVBORw=="));
        let text = read_remote_file(&write(directory.path(), "a.md", b"\xEF\xBB\xBF# hi\n"));
        assert_eq!(
            (text.kind, text.text.as_deref(), text.truncated),
            (RemoteFileKind::Text, Some("# hi\n"), false)
        );
        assert_eq!(text.size, 8);
        // 'é' is two bytes, so the 512 KiB cut lands inside the last one.
        let long = "a".to_owned() + &"é".repeat(REMOTE_TEXT_MAX_BYTES / 2);
        let cut = read_remote_file(&write(directory.path(), "long.txt", long.as_bytes()));
        assert_eq!(cut.kind, RemoteFileKind::Text);
        assert!(cut.truncated);
        assert_eq!(
            cut.text.as_deref().map(str::len),
            Some(REMOTE_TEXT_MAX_BYTES - 1)
        );
        let exact = read_remote_file(&write(
            directory.path(),
            "exact.txt",
            &vec![b'x'; REMOTE_TEXT_MAX_BYTES],
        ));
        assert!(!exact.truncated);
        let html = read_remote_file(&write(directory.path(), "a.html", b"<script>x</script>"));
        assert_eq!(html.text.as_deref(), Some("<script>x</script>"));
        assert_eq!(
            read_remote_file(&write(directory.path(), "a.bin", b"a\0b")).kind,
            RemoteFileKind::Binary
        );
        assert_eq!(
            read_remote_file(&write(directory.path(), "bad.txt", b"\xFF\xFE")).kind,
            RemoteFileKind::Binary
        );
        let big = std::fs::File::create(directory.path().join("big.jpg")).unwrap();
        big.set_len(REMOTE_IMAGE_MAX_BYTES + 1).unwrap();
        let big = read_remote_file(&directory.path().join("big.jpg"));
        assert_eq!(
            (big.kind, big.size, big.data),
            (RemoteFileKind::TooLarge, REMOTE_IMAGE_MAX_BYTES + 1, None)
        );
        assert_eq!(
            read_remote_file(directory.path()).kind,
            RemoteFileKind::Unavailable
        );
        assert_eq!(
            read_remote_file(&directory.path().join("missing.png")).kind,
            RemoteFileKind::Unavailable
        );
    }

    #[test]
    fn binary_and_oversized_files_carry_no_content() {
        let directory = tempfile::tempdir().unwrap();
        for bytes in [&b"abc\0def"[..], &b"\xff\xfe\x00a"[..], &b"ok\xc3"[..]] {
            let file = read_file(&write(directory.path(), "bin.dat", bytes)).unwrap();
            assert_eq!(file.kind, WorkspaceFileKind::Binary);
            assert!(file.content.is_empty());
        }
        let large = vec![b'a'; usize::try_from(WORKSPACE_READ_TEXT_MAX_BYTES).unwrap() + 1];
        let file = read_file(&write(directory.path(), "large.txt", &large)).unwrap();
        assert_eq!(file.kind, WorkspaceFileKind::TooLarge);
        assert_eq!(file.size, WORKSPACE_READ_TEXT_MAX_BYTES + 1);
        assert!(file.content.is_empty());
        // The same size is still an allowed image.
        let image = read_file(&write(directory.path(), "large.webp", &large)).unwrap();
        assert_eq!(image.kind, WorkspaceFileKind::Image);
        assert!(read_file(directory.path()).is_err());
        assert!(read_file(&directory.path().join("missing")).is_err());
    }

    #[test]
    fn chunks_concatenate_through_one_snapshot_and_expire() {
        let directory = tempfile::tempdir().unwrap();
        let bytes: Vec<u8> = (0..WORKSPACE_READ_CHUNK_BYTES * 2 + 10)
            .map(|index| b'a' + u8::try_from(index % 26).unwrap())
            .collect();
        let file = read_file(&write(directory.path(), "big.txt", &bytes)).unwrap();
        let mut cache = FileReadCache::default();
        let now = Instant::now();
        let first = cache.first_chunk("key".into(), file, now).unwrap();
        assert!(first.has_more);
        let id = first.snapshot_id.clone().unwrap();
        let mut encoded = first.data_base64.clone();
        let mut offset = WORKSPACE_READ_CHUNK_BYTES as u64;
        loop {
            let next = cache.next_chunk("key", &id, offset, now).unwrap();
            assert_eq!(next.revision, first.revision);
            encoded.push_str(&next.data_base64);
            if !next.has_more {
                break;
            }
            offset += WORKSPACE_READ_CHUNK_BYTES as u64;
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(decoded, bytes);
        // Another path, an unaligned offset or an expired snapshot is refused.
        assert!(
            cache
                .next_chunk("other", &id, WORKSPACE_READ_CHUNK_BYTES as u64, now)
                .is_err()
        );
        assert!(cache.next_chunk("key", &id, 7, now).is_err());
        assert!(
            cache
                .next_chunk(
                    "key",
                    &id,
                    WORKSPACE_READ_CHUNK_BYTES as u64,
                    now + SNAPSHOT_TTL
                )
                .is_err()
        );
        // Single-chunk files keep no snapshot.
        let small = read_file(&write(directory.path(), "small.txt", b"hello")).unwrap();
        let only = cache.first_chunk("small".into(), small, now).unwrap();
        assert!(!only.has_more);
        assert!(cache.snapshots.is_empty());
    }

    #[test]
    fn large_file_window_pages_and_stream_searches_lines() {
        use std::fmt::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let mut body = String::new();
        for i in 1..=600 {
            let _ = writeln!(body, "line-{i}: {}", if i == 450 { "NEEDLE" } else { "ok" });
        }
        let path = write(dir.path(), "huge.log", body.as_bytes());
        let first = read_file_window(&path, 1, 200).unwrap();
        assert_eq!(
            (
                first.start_line,
                first.end_line,
                first.lines.len(),
                first.has_more
            ),
            (1, 200, 200, true)
        );
        let mid = read_file_window(&path, 450, 10).unwrap();
        assert_eq!(mid.lines[0], "line-450: NEEDLE");
        assert!(mid.has_more);
        let pat = regex::Regex::new("NEEDLE").unwrap();
        let found = search_file_lines(&path, &pat, 50, Duration::from_secs(2)).unwrap();
        assert_eq!(found.matches.len(), 1);
        assert_eq!(found.matches[0].line, 450);
    }
}
