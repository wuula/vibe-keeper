use super::NativeConnectionError;
use serde::Serialize;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub(super) const FRAME_LIMIT: usize = 4 * 1024 * 1024;

pub(super) struct JsonLines<R> {
    reader: R,
    partial: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> JsonLines<R> {
    pub(super) fn new(reader: R) -> Self {
        Self {
            reader,
            partial: Vec::new(),
        }
    }

    // Partial bytes live in self: cancelling this future cannot discard a frame prefix.
    pub(super) async fn next(&mut self) -> Result<Vec<u8>, NativeConnectionError> {
        loop {
            let bytes = self
                .reader
                .fill_buf()
                .await
                .map_err(|_| NativeConnectionError::Io)?;
            if bytes.is_empty() {
                return Err(NativeConnectionError::Closed);
            }
            let end = bytes.iter().position(|byte| *byte == b'\n');
            let count = end.map_or(bytes.len(), |index| index + 1);
            if count > FRAME_LIMIT.saturating_sub(self.partial.len()) {
                return Err(NativeConnectionError::FrameLimit);
            }
            self.partial.extend_from_slice(&bytes[..count]);
            self.reader.consume(count);
            if end.is_some() {
                return Ok(std::mem::take(&mut self.partial));
            }
        }
    }
}

pub(super) fn encode(value: &impl Serialize) -> Result<Vec<u8>, NativeConnectionError> {
    struct Bounded(Vec<u8>);
    impl std::io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() >= FRAME_LIMIT.saturating_sub(self.0.len()) {
                return Err(std::io::Error::other("native frame limit"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Bounded(Vec::new());
    serde_json::to_writer(&mut output, value).map_err(|_| NativeConnectionError::FrameLimit)?;
    output.0.push(b'\n');
    Ok(output.0)
}
