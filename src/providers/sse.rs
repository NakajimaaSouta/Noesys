//! Minimal Server-Sent Events decoder over a reqwest byte stream.

use super::ProviderError;
use futures_util::StreamExt;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Default)]
pub(crate) struct Decoder {
    buf: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
}

impl Decoder {
    pub(crate) fn push(&mut self, chunk: &[u8], out: &mut Vec<SseEvent>) {
        self.buf.extend_from_slice(chunk);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.line(line, out);
        }
    }

    fn line(&mut self, line: String, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.flush(out);
        } else if let Some(rest) = line.strip_prefix("data:") {
            self.data.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        } else if let Some(rest) = line.strip_prefix("event:") {
            self.event = Some(rest.trim().to_string());
        }
        // ignore comments (":") and id:/retry:
    }

    /// The event in progress, for streams that end without a blank line.
    pub(crate) fn flush(&mut self, out: &mut Vec<SseEvent>) {
        if !self.data.is_empty() {
            out.push(SseEvent { event: self.event.take(), data: self.data.join("\n") });
        }
        self.data.clear();
        self.event = None;
    }
}


/// Drive the response body, calling `handle` for each SSE event.
/// `handle` returns Ok(false) to stop early.
pub async fn for_each_event<F>(resp: reqwest::Response, cancel: &AtomicBool, mut handle: F) -> Result<(), ProviderError>
where
    F: FnMut(SseEvent) -> Result<bool, ProviderError>,
{
    let mut stream = resp.bytes_stream();
    let mut dec = Decoder::default();
    let mut events = Vec::new();
    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::Relaxed) {
            return Err(ProviderError::Cancelled);
        }
        let chunk = chunk.map_err(|e| ProviderError::Retryable(format!("stream interrupted: {e}")))?;
        dec.push(&chunk, &mut events);
        for ev in events.drain(..) {
            if !handle(ev)? {
                return Ok(());
            }
        }
    }
    dec.push(b"\n", &mut events); // the last line may lack its end
    dec.flush(&mut events);
    for ev in events.drain(..) {
        if !handle(ev)? {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_split_chunks_and_crlf() {
        let mut d = Decoder::default();
        let mut out = Vec::new();
        d.push(b"event: message_start\r\ndata: {\"a\"", &mut out);
        assert!(out.is_empty());
        d.push(b":1}\r\n\r\ndata: [DONE]\n\n", &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].event.as_deref(), Some("message_start"));
        assert_eq!(out[0].data, "{\"a\":1}");
        assert_eq!(out[1].data, "[DONE]");
    }

    #[test]
    fn decodes_characters_and_line_ends_split_between_chunks() {
        let mut d = Decoder::default();
        let mut out = Vec::new();
        for b in "data: h\u{e9}\u{1f600}\r\n\r\n".as_bytes() {
            d.push(&[*b], &mut out);
        }
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, "h\u{e9}\u{1f600}");
    }
}
