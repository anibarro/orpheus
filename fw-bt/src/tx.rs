#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    Busy,
    InvalidPacket,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteError<E> {
    Sink(E),
    InvalidCount,
}

/// Owns one complete wire frame until a nonblocking byte sink sends it.
pub struct ByteSender<const SIZE: usize> {
    bytes: [u8; SIZE],
    start: usize,
    end: usize,
}

impl<const SIZE: usize> ByteSender<SIZE> {
    #[must_use]
    pub const fn new() -> Self {
        Self { bytes: [0; SIZE], start: 0, end: 0 }
    }

    /// Copy a complete preframed packet. A refusal leaves the sender unchanged.
    pub fn enqueue(&mut self, frame: &[u8]) -> Result<(), SendError> {
        self.enqueue_prefixed(&[], frame)
    }

    pub(crate) fn enqueue_prefixed(&mut self, prefix: &[u8], body: &[u8]) -> Result<(), SendError> {
        if !self.pending().is_empty() {
            return Err(SendError::Busy);
        }
        let Some(len) = prefix.len().checked_add(body.len()).filter(|&len| len > 0 && len <= SIZE) else {
            return Err(SendError::InvalidPacket);
        };
        let (head, payload) = self.bytes[..len].split_at_mut(prefix.len());
        head.copy_from_slice(prefix);
        payload.copy_from_slice(body);
        self.start = 0;
        self.end = len;
        Ok(())
    }

    #[must_use]
    pub fn pending(&self) -> &[u8] {
        &self.bytes[self.start..self.end]
    }

    /// Give the sink one write attempt. Zero bytes means backpressure or
    /// an empty sender. A sink error must leave all bytes unconsumed.
    pub fn write_pending<E>(
        &mut self,
        write: impl FnOnce(&[u8]) -> Result<usize, E>,
    ) -> Result<usize, WriteError<E>> {
        if self.pending().is_empty() {
            return Ok(0);
        }
        let count = write(self.pending()).map_err(WriteError::Sink)?;
        if !self.advance(count) {
            return Err(WriteError::InvalidCount);
        }
        Ok(count)
    }

    /// Advance by the accepted byte count. An out-of-range count is rejected.
    #[must_use]
    pub fn advance(&mut self, count: usize) -> bool {
        if count > self.end - self.start {
            return false;
        }
        self.start += count;
        true
    }

    /// Drop a staged frame only if the sink has accepted none of its bytes.
    /// A partially accepted frame keeps its suffix. Returns true on discard.
    pub fn discard_unstarted(&mut self) -> bool {
        if self.start != 0 || self.end == 0 {
            return false;
        }
        self.reset();
        true
    }

    /// Discard staged bytes after establishing a fresh wire-frame boundary.
    pub fn reset(&mut self) {
        self.start = 0;
        self.end = 0;
    }
}

impl<const SIZE: usize> Default for ByteSender<SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{ByteSender, SendError};

    #[test]
    fn recovery_discards_only_frames_the_sink_hasnt_started() {
        let mut sender = ByteSender::<4>::new();
        assert!(!sender.discard_unstarted());
        sender.enqueue(b"old").unwrap();
        assert!(sender.discard_unstarted());
        assert!(sender.pending().is_empty());

        sender.enqueue(b"old").unwrap();
        assert!(sender.advance(1));
        assert!(!sender.discard_unstarted());
        assert_eq!(sender.pending(), b"ld");
        assert_eq!(sender.enqueue(b"new"), Err(SendError::Busy));
        assert!(sender.advance(2));
        assert!(!sender.discard_unstarted());
        sender.enqueue(b"new").unwrap();
        assert_eq!(sender.pending(), b"new");
    }
}
