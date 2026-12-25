//! The mode pool changing hands (RAM-1, 02 §1.3).
//!
//! The pool is the largest block of RAM: the stream ring and the decoder
//! arena, one region. The card task owns it and, inside that task, Rust's
//! borrows say who uses which part (a decoder, a picture, the library
//! build, the recorder, the tape, a synth source: each takes a `&mut`
//! slice for as long as it runs). What borrows cannot say is that *another
//! task* has it: the USB card reader's transfer buffer is the pool too.
//!
//! [`Loan`] is that hand-over. The memory is a token (`M`, in the firmware
//! the pool's own `&'static mut [u8]`) that is moved, never copied:
//!
//! ```text
//!            offer(u, m)          take(u)              give_back(m)
//!   Home ───────────────► Offered ───────► Out ─────────────────────► Back
//!    ▲                       │              │ reclaim: asks (`recalled`) │
//!    └───────── reclaim ─────┴──────────────┴────────── reclaim ─────────┘
//! ```
//!
//! * The lender cannot touch the memory while it is lent: it gave its only
//!   reference away. The borrower cannot keep it: giving it back is moving
//!   it. Nobody can make a second one, so no order of calls shares it.
//! * An offer names its borrower ([`Use`]); another one's `take` gets
//!   nothing.
//! * Interrupted hand-overs: an offer nobody took is taken back at once; a
//!   borrower that ends early (its future dropped) gives back through the
//!   firmware's `Lease::drop`; a borrower that still works is asked
//!   ([`Loan::recalled`]) and the lender waits. A borrower that never gives
//!   back stops the lender, which is a hang the watchdog sees, not two
//!   users of one buffer.
//!
//! The states are pure (no wakers, no locks): the firmware's `pool.rs`
//! keeps a `Loan` in a critical-section cell and does the waking. The tests
//! walk every sequence of calls and count the tokens.

/// Who holds the pool while the card task does not.
///
/// A new borrower gets a variant, its need in [`Use::bytes`], and nothing
/// else: the firmware asserts at build time that every need fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// The USB card reader: two 32 KiB transfer halves (06 §2.4).
    CardReader,
    /// USB Drive: the halves, then the image's extent table, which the card
    /// task filled before it lent the pool (USB-6).
    Drive,
}

/// Bytes of the USB transfer buffer at the pool's start.
pub const USB_BUFFER: usize = 64 * 1024;
/// Bytes of USB Drive's extent table, right after it.
pub const USB_EXTENTS: usize = 8 * 1024;

impl Use {
    /// Every borrower (build-time checks, tests).
    pub const ALL: [Use; 2] = [Use::CardReader, Use::Drive];

    /// Bytes this borrower uses, from the pool's start.
    #[must_use]
    pub const fn bytes(self) -> usize {
        match self {
            Use::CardReader => USB_BUFFER,
            Use::Drive => USB_BUFFER + USB_EXTENTS,
        }
    }

    /// The largest of [`Use::bytes`].
    #[must_use]
    pub const fn max_bytes() -> usize {
        let (mut i, mut max) = (0, 0);
        while i < Self::ALL.len() {
            let n = Self::ALL[i].bytes();
            if n > max {
                max = n;
            }
            i += 1;
        }
        max
    }
}

/// The memory of one hand-over (see the module's text).
#[derive(Debug)]
pub struct Loan<M> {
    st: St<M>,
    recall: bool,
}

#[derive(Debug)]
enum St<M> {
    /// The lender has it.
    Home,
    /// Lent, not taken yet.
    Offered(Use, M),
    /// The borrower has it.
    Out(Use),
    /// Given back, the lender has not looked yet.
    Back(M),
}

/// What [`Loan::reclaim`] finds.
#[derive(Debug, PartialEq, Eq)]
pub enum Reclaim<M> {
    /// The memory: the lender's again.
    Got(M),
    /// The borrower still has it and has been asked for it.
    Wait,
    /// Nothing is lent.
    Nothing,
}

impl<M> Default for Loan<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M> Loan<M> {
    #[must_use]
    pub const fn new() -> Self {
        Self { st: St::Home, recall: false }
    }

    /// The lender: lend `m` to `u`. `Err(m)`: something is still lent.
    pub fn offer(&mut self, u: Use, m: M) -> Result<(), M> {
        match self.st {
            St::Home => {
                self.st = St::Offered(u, m);
                self.recall = false;
                Ok(())
            }
            _ => Err(m),
        }
    }

    /// The borrower `u`: the memory offered to it, once.
    pub fn take(&mut self, u: Use) -> Option<M> {
        match core::mem::replace(&mut self.st, St::Out(u)) {
            St::Offered(to, m) if to == u => Some(m),
            other => {
                self.st = other;
                None
            }
        }
    }

    /// The borrower is done. `Err(m)`: this memory was not lent here.
    pub fn give_back(&mut self, m: M) -> Result<(), M> {
        match self.st {
            St::Out(_) => {
                self.st = St::Back(m);
                Ok(())
            }
            _ => Err(m),
        }
    }

    /// The lender wants the memory back.
    pub fn reclaim(&mut self) -> Reclaim<M> {
        match core::mem::replace(&mut self.st, St::Home) {
            St::Home => Reclaim::Nothing,
            St::Offered(_, m) | St::Back(m) => Reclaim::Got(m),
            St::Out(u) => {
                self.st = St::Out(u);
                self.recall = true;
                Reclaim::Wait
            }
        }
    }

    /// The borrower's question: does the lender wait for the memory?
    #[must_use]
    pub fn recalled(&self) -> bool {
        self.recall && matches!(self.st, St::Out(_))
    }

    /// Who has it or is offered it.
    #[must_use]
    pub fn holder(&self) -> Option<Use> {
        match self.st {
            St::Offered(u, _) | St::Out(u) => Some(u),
            St::Home | St::Back(_) => None,
        }
    }
}

/// Words of the DSP's piece buffer: 256 stereo frames of `i32`.
pub const PIECE_WORDS: usize = 512;

/// The arena's bytes after the decoder's while a file plays. They have two
/// uses that take turns within one pass of the playback loop: the block
/// just decoded goes through the DSP in pieces that lie here
/// ([`piece16`](Self::piece16), [`piece32`](Self::piece32)), then a chore
/// reads or writes the card through the same bytes ([`bytes`](Self::bytes):
/// a text window, the player's state, the next file's head). Each view
/// borrows the whole, so the two cannot overlap; neither finds anything of
/// its own again next time.
///
/// The piece buffer was a static of 2 KiB before (RAM-1).
pub struct Spare<'a>(&'a mut [u32]);

impl<'a> Spare<'a> {
    /// `mem` less at most three bytes at each end (alignment); `None` if a
    /// piece does not fit.
    #[must_use]
    pub fn new(mem: &'a mut [u8]) -> Option<Spare<'a>> {
        let (_, words, _) = bytemuck::pod_align_to_mut::<u8, u32>(mem);
        (words.len() >= PIECE_WORDS).then_some(Spare(words))
    }

    /// All of it, for a chore.
    pub fn bytes(&mut self) -> &mut [u8] {
        bytemuck::cast_slice_mut(self.0)
    }

    /// A piece of `n` samples (at most `2 * PIECE_WORDS`).
    #[inline]
    pub fn piece16(&mut self, n: usize) -> &mut [i16] {
        let s: &mut [i16] = bytemuck::cast_slice_mut(self.0);
        let n = n.min(2 * PIECE_WORDS).min(s.len());
        &mut s[..n]
    }

    /// A piece of `n` samples (at most `PIECE_WORDS`).
    #[inline]
    pub fn piece32(&mut self, n: usize) -> &mut [i32] {
        let s: &mut [i32] = bytemuck::cast_slice_mut(self.0);
        let n = n.min(PIECE_WORDS).min(s.len());
        &mut s[..n]
    }
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::*;

    /// The memory: not `Clone`, so only the loan's rules move it.
    #[derive(Debug, PartialEq, Eq)]
    struct Mem;

    /// Everything a lender and its two possible borrowers can do.
    #[derive(Clone, Copy, Debug)]
    enum Op {
        Offer(Use),
        Take(Use),
        GiveBack,
        Reclaim,
    }

    const OPS: [Op; 6] = [
        Op::Offer(Use::CardReader),
        Op::Offer(Use::Drive),
        Op::Take(Use::CardReader),
        Op::Take(Use::Drive),
        Op::GiveBack,
        Op::Reclaim,
    ];

    /// Lender, loan and borrower, played from a list of operations.
    struct World {
        loan: Loan<Mem>,
        lender: Option<Mem>,
        borrower: Option<(Use, Mem)>,
        offered_to: Option<Use>,
    }

    impl World {
        fn new() -> Self {
            Self { loan: Loan::new(), lender: Some(Mem), borrower: None, offered_to: None }
        }

        fn in_loan(&self) -> bool {
            matches!(self.loan.st, St::Offered(..) | St::Back(_))
        }

        fn step(&mut self, op: Op) {
            match op {
                Op::Offer(u) => {
                    if let Some(m) = self.lender.take() {
                        self.loan.offer(u, m).expect("the lender has the memory: nothing is lent");
                        self.offered_to = Some(u);
                    }
                }
                Op::Take(u) => {
                    let had = self.borrower.is_some();
                    if let Some(m) = self.loan.take(u) {
                        assert!(!had, "taken twice");
                        assert_eq!(self.offered_to, Some(u), "taken by another than it was offered to");
                        self.borrower = Some((u, m));
                    }
                }
                Op::GiveBack => {
                    if let Some((_, m)) = self.borrower.take() {
                        self.loan.give_back(m).expect("what was taken can be given back");
                        assert!(!self.loan.recalled(), "nobody is asked for memory it gave back");
                    }
                }
                Op::Reclaim => match self.loan.reclaim() {
                    Reclaim::Got(m) => {
                        assert!(self.borrower.is_none(), "reclaimed under the borrower");
                        assert!(self.lender.replace(m).is_none());
                    }
                    Reclaim::Wait => {
                        assert!(self.borrower.is_some(), "waits for nobody");
                        assert!(self.loan.recalled());
                    }
                    Reclaim::Nothing => assert!(self.lender.is_some(), "the memory is lost"),
                },
            }
            // One memory, in one place.
            let places = usize::from(self.lender.is_some())
                + usize::from(self.borrower.is_some())
                + usize::from(self.in_loan());
            assert_eq!(places, 1, "after {op:?}");
            assert_eq!(
                self.loan.holder().is_some(),
                self.borrower.is_some() || matches!(self.loan.st, St::Offered(..))
            );
        }
    }

    /// Every sequence of eight calls, in any order by any side (a hand-over
    /// interrupted at every point is one of them): one memory in one place,
    /// and the lender always gets it back once the borrower gives it back.
    #[test]
    fn every_order_of_calls_keeps_one_owner() {
        const DEPTH: u32 = 8;
        let n = OPS.len().pow(DEPTH);
        for code in 0..n {
            let mut w = World::new();
            let mut c = code;
            for _ in 0..DEPTH {
                w.step(OPS[c % OPS.len()]);
                c /= OPS.len();
            }
            w.step(Op::GiveBack);
            w.step(Op::Reclaim);
            assert!(w.lender.is_some(), "sequence {code}: the memory did not come home");
        }
    }

    #[test]
    fn a_borrower_is_asked_only_while_it_holds_the_memory() {
        let mut l = Loan::new();
        assert!(l.offer(Use::Drive, Mem).is_ok());
        assert!(!l.recalled());
        assert_eq!(l.take(Use::CardReader), None);
        assert_eq!(l.holder(), Some(Use::Drive));
        let m = l.take(Use::Drive).unwrap();
        assert!(!l.recalled());
        assert_eq!(l.reclaim(), Reclaim::Wait);
        assert!(l.recalled());
        assert!(l.give_back(m).is_ok());
        assert!(!l.recalled());
        assert_eq!(l.reclaim(), Reclaim::Got(Mem));
        // The next loan starts without the old question.
        assert!(l.offer(Use::CardReader, Mem).is_ok());
        assert!(l.take(Use::CardReader).is_some());
        assert!(!l.recalled());
    }

    #[test]
    fn foreign_memory_is_refused_and_not_lost() {
        let mut l = Loan::new();
        assert_eq!(l.give_back(Mem), Err(Mem));
        assert!(l.offer(Use::Drive, Mem).is_ok());
        assert_eq!(l.offer(Use::Drive, Mem), Err(Mem));
        assert_eq!(l.give_back(Mem), Err(Mem));
        assert_eq!(l.reclaim(), Reclaim::Got(Mem));
        assert_eq!(l.reclaim(), Reclaim::Nothing);
    }

    #[test]
    fn needs_are_counted_from_the_start() {
        let sizes: Vec<usize> = Use::ALL.iter().map(|u| u.bytes()).collect();
        assert_eq!(sizes, [65_536, 73_728]);
        assert_eq!(Use::max_bytes(), 73_728);
    }

    /// The firmware keeps 2,048 bytes free of the decoder, up to the
    /// arena's end (a multiple of 8): a whole piece fits wherever the
    /// decoder's part ends.
    #[test]
    fn a_piece_fits_the_spare_bytes_at_any_split() {
        let mut arena = std::vec![0u64; 1024];
        let all: &mut [u8] = bytemuck::cast_slice_mut(&mut arena);
        let end = all.len();
        for split in end - 2048 - 64..=end - 2048 {
            let mut sp = Spare::new(&mut all[split..]).unwrap();
            assert_eq!(sp.piece32(512).len(), 512);
            assert_eq!(sp.piece16(1024).len(), 1024);
            assert_eq!((sp.piece16(256).len(), sp.piece32(9999).len()), (256, 512));
            assert!(sp.bytes().len() >= 2048 && sp.bytes().len() + 3 >= end - split);
        }
        assert!(Spare::new(&mut all[end - 2047..]).is_none());
        assert!(Spare::new(&mut []).is_none());
    }
}
