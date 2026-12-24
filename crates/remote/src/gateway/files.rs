//! ADR0504: phone video playback and locating session-relative files.
//!
//! Direct entrances (LAN, Tailscale, own server) let `<video>` stream `/v1/files/stream` with
//! byte ranges; the relay cannot carry raw bytes, so the phone assembles `/v1/files/chunk`
//! parts into a local blob. Both read through `RemoteConversationSource::read_media`, which only
//! serves regular files with a video extension.

use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use base64::Engine as _;
use futures_util::StreamExt as _;
use serde::Deserialize;

use super::{
    ApiError, FileQuery, GatewayState, RemoteConversationError, RemoteConversationSource,
    RemoteMediaBytes, authenticate, conversation_source, map_remote_conversation_error,
    valid_file_path, validate_request,
};

/// Bytes per relay chunk; base64 of 2 MiB stays far below one 8 MiB relay frame and the 20 s
/// read deadline on slow mobile links.
pub const MEDIA_CHUNK_BYTES: u64 = 2 * 1024 * 1024;
/// Bytes per ranged response; browsers ask again for the rest.
const MEDIA_RANGE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LOCATE_CANDIDATES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRange {
    /// `bytes=start-` or `bytes=start-end` (inclusive).
    From(u64, Option<u64>),
    /// `bytes=-length`: the last `length` bytes.
    Suffix(u64),
}

/// One `bytes=` range; anything else (several ranges, other units, bad syntax) is ignored so the
/// whole file is served, as RFC 9110 allows.
fn parse_range(value: &str) -> Option<ByteRange> {
    let spec = value.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let (start, end) = (start.trim(), end.trim());
    if start.is_empty() {
        let length = end.parse::<u64>().ok()?;
        return (length > 0).then_some(ByteRange::Suffix(length));
    }
    let start = start.parse::<u64>().ok()?;
    if end.is_empty() {
        return Some(ByteRange::From(start, None));
    }
    let end = end.parse::<u64>().ok()?;
    (end >= start).then_some(ByteRange::From(start, Some(end)))
}

fn media_error(error: RemoteConversationError) -> ApiError {
    match error {
        RemoteConversationError::NotFound => ApiError::not_found("file_unavailable"),
        other => map_remote_conversation_error(other),
    }
}

async fn read(
    source: &Arc<dyn RemoteConversationSource>,
    path: &str,
    offset: u64,
    length: u64,
) -> Result<RemoteMediaBytes, ApiError> {
    source
        .read_media(path.to_owned(), offset, length)
        .await
        .map_err(media_error)
}

fn checked_path(state: &GatewayState, headers: &HeaderMap, path: &str) -> Result<(), ApiError> {
    validate_request(state, headers, false, false)?;
    authenticate(state, headers)?;
    if valid_file_path(path) {
        Ok(())
    } else {
        Err(ApiError::bad_request("invalid_path"))
    }
}

pub(super) async fn locate(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(request): Json<crate::RemoteFileLocateRequest>,
) -> Result<Json<crate::RemoteFileLocation>, ApiError> {
    validate_request(&state, &headers, true, true)?;
    authenticate(&state, &headers)?;
    if request.candidates.is_empty()
        || request.candidates.len() > MAX_LOCATE_CANDIDATES
        || !request.candidates.iter().all(|path| valid_file_path(path))
    {
        return Err(ApiError::bad_request("invalid_path"));
    }
    conversation_source(&state)?
        .locate_file(request.candidates)
        .await
        .map(|path| Json(crate::RemoteFileLocation { path }))
        .map_err(map_remote_conversation_error)
}

#[derive(Deserialize)]
pub(super) struct ChunkQuery {
    path: String,
    offset: u64,
}

pub(super) async fn chunk(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(query): Query<ChunkQuery>,
) -> Result<Json<crate::RemoteFileChunk>, ApiError> {
    checked_path(&state, &headers, &query.path)?;
    let media = read(
        &conversation_source(&state)?,
        &query.path,
        query.offset,
        MEDIA_CHUNK_BYTES,
    )
    .await?;
    Ok(Json(crate::RemoteFileChunk {
        size: media.size,
        offset: query.offset,
        data: base64::engine::general_purpose::STANDARD.encode(&media.bytes),
    }))
}

fn media_response(status: StatusCode, mime: &str, length: usize) -> axum::http::response::Builder {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length)
}

fn unsatisfiable(size: u64) -> Response {
    Response::builder()
        .status(StatusCode::RANGE_NOT_SATISFIABLE)
        .header(header::CONTENT_RANGE, format!("bytes */{size}"))
        .body(Body::empty())
        .unwrap_or_default()
}

pub(super) async fn stream(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(query): Query<FileQuery>,
) -> Result<Response, ApiError> {
    checked_path(&state, &headers, &query.path)?;
    let source = conversation_source(&state)?;
    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_range);
    let Some(range) = range else {
        return whole(source, query.path).await;
    };
    let (start, end) = match range {
        ByteRange::From(start, end) => (start, end),
        ByteRange::Suffix(length) => {
            let size = read(&source, &query.path, 0, 0).await?.size;
            (size.saturating_sub(length), None)
        }
    };
    let wanted = end.map_or(MEDIA_RANGE_BYTES, |end| {
        (end - start).saturating_add(1).min(MEDIA_RANGE_BYTES)
    });
    let media = read(&source, &query.path, start, wanted).await?;
    if start >= media.size || media.bytes.is_empty() {
        return Ok(unsatisfiable(media.size));
    }
    let last = start + media.bytes.len() as u64 - 1;
    media_response(StatusCode::PARTIAL_CONTENT, media.mime, media.bytes.len())
        .header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{last}/{}", media.size),
        )
        .body(Body::from(media.bytes))
        .map_err(|_| ApiError::internal())
}

/// A request without a usable range gets the whole file, read part by part.
async fn whole(
    source: Arc<dyn RemoteConversationSource>,
    path: String,
) -> Result<Response, ApiError> {
    let first = read(&source, &path, 0, MEDIA_RANGE_BYTES).await?;
    let (size, mime) = (first.size, first.mime);
    let length = usize::try_from(size).map_err(|_| ApiError::internal())?;
    let offset = first.bytes.len() as u64;
    let rest = futures_util::stream::unfold(
        (source, path, offset),
        move |(source, path, offset)| async move {
            if offset >= size {
                return None;
            }
            let part = match source
                .read_media(path.clone(), offset, MEDIA_RANGE_BYTES)
                .await
            {
                // A file that shrank or vanished mid-way ends the body early.
                Ok(part) if !part.bytes.is_empty() => Ok(part.bytes),
                _ => Err(std::io::Error::other("file changed while streaming")),
            };
            let next = offset + part.as_ref().map_or(size, |bytes| bytes.len() as u64);
            Some((part, (source, path, next)))
        },
    );
    let body = futures_util::stream::once(async move { Ok(first.bytes) }).chain(rest);
    media_response(StatusCode::OK, mime, length)
        .body(Body::from_stream(body))
        .map_err(|_| ApiError::internal())
}

#[cfg(test)]
mod tests {
    use super::{ByteRange, parse_range};

    #[test]
    fn ranges_accept_one_bytes_range_and_ignore_the_rest() {
        assert_eq!(parse_range("bytes=0-1"), Some(ByteRange::From(0, Some(1))));
        assert_eq!(parse_range("bytes=100-"), Some(ByteRange::From(100, None)));
        assert_eq!(parse_range("bytes=-500"), Some(ByteRange::Suffix(500)));
        assert_eq!(parse_range("bytes=-0"), None);
        assert_eq!(parse_range("bytes=5-4"), None);
        assert_eq!(parse_range("bytes=0-1,4-5"), None);
        assert_eq!(parse_range("items=0-1"), None);
        assert_eq!(parse_range("bytes=x-"), None);
    }
}
