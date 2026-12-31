//! The developer channel's text reply (`fw/firmware/src/audio.rs` `reply`):
//! made in pieces, whole or not at all for the reader.
//!
//! The interrupt-level executor may answer a command while thread mode is
//! in the middle of a text. Until 2026-12-31 the firmware masked the
//! interrupts for a whole text; the lines of the page cache it loaded on the
//! way held the audio task up for 11 to 16 ms. Now every piece goes in on its
//! own (the caller masks one [`Reply::put`], no more), and a text begun
//! later takes the buffer: what the older writer still has to say is
//! dropped. The outcome is what it always was, the later text alone.
//!
//! No panic paths.

use crate::devchan::REPLY_LEN;

/// The buffer and who writes it.
pub struct Reply {
    buf: [u8; REPLY_LEN],
    len: u16,
    /// The writer's turn (wraps: an overtaken writer is a piece of straight
    /// code, which 256 others cannot overtake).
    turn: u8,
    /// A text is being made.
    open: bool,
}

impl Default for Reply {
    fn default() -> Self {
        Self::new()
    }
}

impl Reply {
    #[must_use]
    pub const fn new() -> Self {
        Self { buf: [0; REPLY_LEN], len: 0, turn: 0, open: false }
    }

    /// A new text: the writer's turn, for [`Reply::put`] and [`Reply::end`].
    pub fn begin(&mut self) -> u8 {
        self.turn = self.turn.wrapping_add(1);
        self.len = 0;
        self.open = true;
        self.turn
    }

    /// Append what fits of `s`, unless another writer took the buffer.
    pub fn put(&mut self, turn: u8, s: &[u8]) {
        if !self.open || turn != self.turn {
            return;
        }
        let room = self.buf.get_mut(usize::from(self.len)..).unwrap_or_default();
        let n = s.len().min(room.len());
        if let (Some(to), Some(from)) = (room.get_mut(..n), s.get(..n)) {
            to.copy_from_slice(from);
            self.len += n as u16;
        }
    }

    /// The text is whole.
    pub fn end(&mut self, turn: u8) {
        if turn == self.turn {
            self.open = false;
        }
    }

    /// The last whole text; nothing while one is being made.
    #[must_use]
    pub fn text(&self) -> &[u8] {
        if self.open { &[] } else { self.buf.get(..usize::from(self.len)).unwrap_or_default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reader_sees_whole_texts_only() {
        let mut r = Reply::new();
        assert_eq!(r.text(), b"");
        let a = r.begin();
        r.put(a, b"playing");
        assert_eq!(r.text(), b"");
        r.put(a, b" frames=1");
        r.end(a);
        assert_eq!(r.text(), b"playing frames=1");
        // The next one: the old text is gone at once.
        let b = r.begin();
        assert_eq!(r.text(), b"");
        r.end(b);
        assert_eq!(r.text(), b"");
    }

    /// At every place where the interrupt level may cut in, the later text
    /// stays alone and whole, as when the first was made in one go.
    #[test]
    fn a_later_text_takes_the_buffer_wherever_it_comes() {
        let old: [&[u8]; 4] = [b"playing", b" frames=", b"123456", b" rate=48000"];
        for at in 0..=old.len() {
            let mut r = Reply::new();
            let a = r.begin();
            for (i, s) in old.iter().enumerate() {
                if i == at {
                    let b = r.begin();
                    r.put(b, b"opened ");
                    r.put(b, b"/a.flac");
                    r.end(b);
                }
                r.put(a, s);
            }
            if at == old.len() {
                let b = r.begin();
                r.put(b, b"opened /a.flac");
                r.end(b);
            }
            r.end(a);
            assert_eq!(r.text(), b"opened /a.flac", "at {at}");
        }
    }

    #[test]
    fn a_long_text_is_cut_at_the_end_of_the_buffer() {
        let mut r = Reply::new();
        let a = r.begin();
        for _ in 0..REPLY_LEN / 7 {
            r.put(a, b"1234567");
        }
        r.put(a, b"abcdefgh");
        r.put(a, b"x");
        r.end(a);
        assert_eq!((r.text().len(), r.text().last()), (REPLY_LEN, Some(&b'b')));
        assert_eq!(REPLY_LEN % 7, 2);
    }
}
