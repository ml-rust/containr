//! Sans-I/O streaming demuxer primitives shared by `mp4::PushDemuxer`
//! and `mkv::PushDemuxer`.

#[cfg(any(feature = "mp4", feature = "mkv"))]
use crate::error::{Container, Error, Result};
use crate::packet::Packet;

/// A demuxed packet together with its payload bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedPacket {
    /// Timing, track, offset, and flag metadata for this packet.
    pub packet: Packet,
    /// Decoded packet payload bytes.
    pub data: Vec<u8>,
}

/// Progress reported by a push demuxer after ingesting bytes or finishing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushStatus {
    /// More input bytes are needed before the next header or packet can finish.
    NeedMoreData,
    /// Track metadata is ready and packets can be popped as input arrives.
    TracksReady,
    /// End of stream was reached and no further packets will be produced.
    EndOfStream,
}

/// A bounded FIFO byte buffer that tracks the exact stream offset of its head.
#[cfg(any(feature = "mp4", feature = "mkv"))]
#[derive(Debug)]
pub(crate) struct StreamBuffer {
    buf: Vec<u8>,
    pos: usize,
    consumed_offset: u64,
    max_buffered_bytes: usize,
}

#[cfg(any(feature = "mp4", feature = "mkv"))]
impl StreamBuffer {
    /// Create an empty buffer that refuses to hold more than `max_buffered_bytes`.
    pub(crate) fn new(max_buffered_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            consumed_offset: 0,
            max_buffered_bytes,
        }
    }

    /// Append `chunk`, failing with [`Error::TooLarge`] before exceeding the cap.
    pub(crate) fn push(&mut self, chunk: &[u8], container: Container, path: &str) -> Result<()> {
        let live = self.len();
        let next = live.checked_add(chunk.len());
        if next.is_none_or(|n| n > self.max_buffered_bytes) {
            let declared = (live as u64).saturating_add(chunk.len() as u64);
            return Err(Error::TooLarge {
                container,
                path: path.to_owned(),
                declared,
                limit: self.max_buffered_bytes as u64,
            });
        }
        if self.pos > 0
            && (self.pos >= 4096
                || self.buf.len().saturating_add(chunk.len()) > self.max_buffered_bytes)
        {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(chunk);
        Ok(())
    }

    /// The unread bytes currently buffered.
    pub(crate) fn as_slice(&self) -> &[u8] {
        self.buf.get(self.pos..).unwrap_or(&[])
    }

    /// Number of unread bytes currently buffered.
    pub(crate) fn len(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    /// Exact byte offset from the start of the stream of the first unread byte.
    pub(crate) fn consumed_offset(&self) -> u64 {
        self.consumed_offset
    }

    /// Maximum number of unread bytes allowed in this buffer.
    pub(crate) fn max_buffered_bytes(&self) -> usize {
        self.max_buffered_bytes
    }

    /// Advance the stream byte offset when bytes are skipped directly without buffering.
    pub(crate) fn advance_offset(&mut self, n: u64) {
        self.consumed_offset = self.consumed_offset.saturating_add(n);
    }

    /// Discard `n` unread bytes from the front of the buffer.
    pub(crate) fn consume(&mut self, n: usize) {
        let take = n.min(self.len());
        self.pos += take;
        self.consumed_offset = self.consumed_offset.saturating_add(take as u64);
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
    }
}
