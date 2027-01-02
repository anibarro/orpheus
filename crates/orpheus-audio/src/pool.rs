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
    /// The USB sound card (02 §3.8): its packet handler's code, its packet
    /// buffers and the microphone's ring. The first pool bytes only: the
    /// card stays mounted, and the card task keeps the rest for the
    /// requests it goes on serving.
    SoundCard,
}

/// Bytes of the USB sound card: the largest gap before the code (its place
/// depends on where the linker puts the pool: 1 KiB aligned, over no 8 KiB
/// boundary), 5 KiB of code, 11 KiB of data.
pub const SOUND_CARD: usize = 22 * 1024;

/// Bytes of the USB transfer buffer at the pool's start.
pub const USB_BUFFER: usize = 64 * 1024;
/// Bytes of USB Drive's extent table, right after it.
pub const USB_EXTENTS: usize = 8 * 1024;

impl Use {
    /// Every borrower (build-time checks, tests).
    pub const ALL: [Use; 3] = [Use::CardReader, Use::Drive, Use::SoundCard];

    /// Bytes this borrower uses, from the pool's start.
    #[must_use]
    pub const fn bytes(self) -> usize {
        match self {
            Use::CardReader => USB_BUFFER,
            Use::Drive => USB_BUFFER + USB_EXTENTS,
            Use::SoundCard => SOUND_CARD,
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

/// Bytes of the arena no decoder gets: [`Spare`]. A stream may need the
/// rest and no more ([`beside_decoder`]); in the firmware's arena that is
/// 62,368 bytes.
pub const SPARE: usize = 2048;

/// Words of the DSP's piece buffer: 256 stereo frames of `i32`.
pub const PIECE_WORDS: usize = 512;
const _: () = assert!(4 * PIECE_WORDS <= SPARE);

/// The arena split for a stream whose decoder needs `need` bytes: the
/// decoder's part, and what lies beside it. `None`: the file cannot be
/// played, because fewer than [`SPARE`] bytes would be left.
///
/// This is the only way to memory beside a decoder. A codec does not see it
/// (its `Plan::arena` says what it needs), and a feature that wants some
/// asks [`Beside::claim`] or [`Beside::claim_end`].
#[must_use]
pub fn beside_decoder(arena: &mut [u8], need: usize) -> Option<(&mut [u8], Beside<'_>)> {
    if need.checked_add(SPARE)? > arena.len() {
        return None;
    }
    let (dec, rest) = arena.split_at_mut(need);
    Some((dec, Beside(rest)))
}

/// The arena's bytes after the decoder's, while a file opens: features
/// [`claim`](Self::claim) from the front, then [`spare`](Self::spare) takes
/// what is left for the playback loop.
pub struct Beside<'a>(&'a mut [u8]);

impl<'a> Beside<'a> {
    /// `n` bytes for as long as this file's decoder has its own, aligned to
    /// 8, with whatever was in them. `None`, and nothing changes, if they
    /// would eat into the last [`SPARE`] bytes: how much there is depends on
    /// the file, so the feature must be able to do without (or say that it
    /// does not work with this file); it never costs a file its playback.
    ///
    /// Each claim is cut off what later ones can get: two features cannot
    /// have the same bytes, and the one that asks second is refused when
    /// there is not enough for both.
    pub fn claim(&mut self, n: usize) -> Option<&'a mut [u8]> {
        let pad = self.0.as_ptr().align_offset(8);
        let end = pad.checked_add(n)?;
        if end.checked_add(SPARE)? > self.0.len() {
            return None;
        }
        let (got, rest) = core::mem::take(&mut self.0).split_at_mut(end);
        self.0 = rest;
        got.get_mut(pad..)
    }

    /// The arena's **last** bytes: the same place whatever the decoder needs,
    /// for what outlives a file (the time stretch over a gapless join,
    /// AU-6). `want` is told how many there are for it and says how many it
    /// takes, or `None`; what is left still holds [`SPARE`] bytes and a whole
    /// piece ([`Spare`]), also where the decoder's need is not a multiple
    /// of 4. The cut's start is aligned to 4 as the arena's end is.
    pub fn claim_end(&mut self, want: impl FnOnce(usize) -> Option<usize>) -> Option<&'a mut [u8]> {
        let free = self.0.len().checked_sub(self.0.as_ptr().align_offset(4) + SPARE)? & !3;
        let n = want(free)?.checked_next_multiple_of(4).filter(|&n| n <= free)?;
        let at = self.0.len() - n;
        let (rest, got) = core::mem::take(&mut self.0).split_at_mut(at);
        self.0 = rest;
        Some(got)
    }

    /// No more claims: the rest, for the DSP's pieces and the chores.
    /// `None` only if the arena's end is not aligned to 4 (the firmware's
    /// is, checked when it is built).
    #[must_use]
    pub fn spare(self) -> Option<Spare<'a>> {
        Spare::new(self.0)
    }
}

/// The arena's last bytes while a file plays, at least [`SPARE`] of them.
/// They have two uses that take turns within one pass of the playback loop:
/// the block just decoded goes through the DSP in pieces that lie here
/// ([`piece16`](Self::piece16), [`piece32`](Self::piece32)), then a chore
/// reads or writes the card through the same bytes ([`bytes`](Self::bytes):
/// a text window, the player's state, the next file's head). Each view
/// borrows the whole, so the two cannot overlap; neither finds anything of
/// its own again next time.
///
/// The piece buffer was a static of 2 KiB before (RAM-1). The bytes were
/// kept free of the decoder before too: the largest file that plays is the
/// same.
pub struct Spare<'a>(&'a mut [u32]);

impl<'a> Spare<'a> {
    /// `mem` less at most three bytes at each end (alignment); `None` if a
    /// piece does not fit.
    fn new(mem: &'a mut [u8]) -> Option<Spare<'a>> {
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

/// Asserts, when it is evaluated in a constant, that an `F` has at most
/// `SIZE` bytes and an alignment of at most `ALIGN`: the firmware's
/// `pool::placed` runs a future only in the room the pool has for it.
///
/// In a generic function the constant exists once per `F`, when code is
/// generated: `cargo build` fails, `cargo check` and clippy do not. The two
/// examples are that situation, built by `cargo test` (the gate's `test
/// all`): the first must build, the second must not.
///
/// ```
/// fn placed<F>(_: F) {
///     const { orpheus_audio::pool::assert_fits::<F, 8, 8>() }
/// }
/// placed([0u8; 8]);
/// ```
/// ```compile_fail,E0080
/// fn placed<F>(_: F) {
///     const { orpheus_audio::pool::assert_fits::<F, 8, 8>() }
/// }
/// placed([0u8; 9]);
/// ```
pub const fn assert_fits<F, const SIZE: usize, const ALIGN: usize>() {
    assert!(
        size_of::<F>() <= SIZE && align_of::<F>() <= ALIGN,
        "too large for its room in the mode pool (firmware: pool::FUTURE_MAX, 02 1.3)"
    );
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
        assert_eq!(sizes, [65_536, 73_728, 22_528]);
        assert_eq!(Use::max_bytes(), 73_728);
    }

    /// The arena the firmware's decoders share: 64 KiB less the library's
    /// state. Its end is aligned.
    const ARENA: usize = 64 * 1024 - 1120;

    /// A file is refused at the same need as before the DSP's piece moved
    /// here (62,368 bytes are the most), and with every need up to it a
    /// whole piece and 2,045 bytes for a chore are there.
    #[test]
    fn the_largest_stream_keeps_its_limit_and_its_piece() {
        let mut arena = std::vec![0u64; ARENA / 8];
        let all: &mut [u8] = bytemuck::cast_slice_mut(&mut arena);
        for need in ARENA - SPARE - 64..=ARENA - SPARE {
            let (dec, beside) = beside_decoder(all, need).unwrap();
            assert_eq!(dec.len(), need);
            let dec_end = dec.as_ptr_range().end;
            let mut sp = beside.spare().unwrap();
            assert!(sp.bytes().as_ptr() >= dec_end);
            assert_eq!((sp.piece32(512).len(), sp.piece16(1024).len()), (512, 1024));
            assert_eq!((sp.piece16(256).len(), sp.piece32(9999).len()), (256, 512));
            assert!(sp.bytes().len() + 3 >= ARENA - need && sp.bytes().len() >= SPARE);
        }
        assert_eq!(ARENA - SPARE, 62_368);
        assert!(beside_decoder(all, 62_369).is_none());
        assert!(beside_decoder(all, usize::MAX).is_none());
    }

    /// AU-6 with RAM-1: the time stretch's state ends where the arena ends
    /// for every decoder, takes what is there up to 4 KiB, and never costs a
    /// file its playback: also where the decoder's need is not a multiple of
    /// 4, a whole piece is left (cut without looking at that, the rest held
    /// 511 words and the file was refused).
    #[test]
    fn a_claim_at_the_end_stays_put_and_leaves_a_piece() {
        let room = |free: usize| (free >= 2336).then_some(free.min(4096));
        let mut arena = std::vec![0u64; ARENA / 8];
        let all: &mut [u8] = bytemuck::cast_slice_mut(&mut arena);
        let end = all.as_ptr_range().end;
        for need in 0..=ARENA - SPARE {
            let (dec, mut b) = beside_decoder(all, need).unwrap();
            let dec_end = dec.as_ptr_range().end;
            let free = (ARENA - need.next_multiple_of(4)).saturating_sub(SPARE);
            let got = b.claim_end(room);
            assert_eq!(got.as_ref().map(|g| g.len()), room(free), "need {need}");
            let cut = got.map_or(end, |g| {
                assert_eq!(g.as_ptr_range().end, end);
                g.as_ptr()
            });
            let mut sp = b.spare().unwrap();
            assert_eq!((sp.piece32(512).len(), sp.piece16(1024).len()), (512, 1024));
            let sp = sp.bytes().as_ptr_range();
            assert!(sp.start >= dec_end && sp.end <= cut);
        }
        // More than there is, or nothing wanted: refused, nothing changed.
        let (_, mut b) = beside_decoder(all, 60_000).unwrap();
        assert!(b.claim_end(|n| Some(n + 1)).is_none() && b.claim_end(|_| None).is_none());
        assert_eq!(b.claim_end(Some).map(|g| g.len()), Some(2368));
        assert!(b.claim(1).is_none());
    }

    /// Claims never share a byte, never reach the spare bytes or the
    /// decoder, and are refused, changing nothing, when too little is left.
    #[test]
    fn claims_are_disjoint_and_refused_when_the_file_needs_the_arena() {
        let mut arena = std::vec![0u64; ARENA / 8];
        let all: &mut [u8] = bytemuck::cast_slice_mut(&mut arena);
        // The largest stream: nothing to claim, and it still plays.
        let (_, mut b) = beside_decoder(all, 62_368).unwrap();
        assert!(b.claim(1).is_none());
        assert!(b.spare().is_some());
        // Two features that want 4 KiB each, for every amount left over.
        for left in 0..=9000 {
            let need = 62_368 - left;
            let (dec, mut b) = beside_decoder(all, need).unwrap();
            let one = b.claim(4096);
            let two = b.claim(4096);
            let mut sp = b.spare().unwrap();
            assert!(sp.piece32(512).len() == 512);
            // Alignment may cost up to 7 bytes.
            let pad = need.next_multiple_of(8) - need;
            assert_eq!(one.is_some(), left >= 4096 + pad, "{left}");
            assert_eq!(two.is_some(), left >= 8192 + pad, "{left}");
            let mut at = dec.as_ptr_range().end;
            for c in [one, two].into_iter().flatten() {
                assert!(c.len() == 4096 && c.as_ptr().align_offset(8) == 0 && c.as_ptr() >= at);
                at = c.as_ptr_range().end;
            }
            assert!(sp.bytes().as_ptr() >= at);
        }
    }
}
