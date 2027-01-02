//! The Sequencer's requests on their way to the card task and back
//! (SEQ-FW): the UI's side, one operation at a time, and the project list
//! they change. Host-tested; the firmware (`src/seq.rs`) and the simulator
//! (`set:seqlate=on`) carry the operations out.

use orpheus_seq::orpheus_synth::bank::Name;
use orpheus_seq::{ProjectList, StepLen};

use super::{SeqRequest, SeqResult};

/// One operation of the card task.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    /// The saved project with the lowest number above this one
    /// ([`Answer::Found`], [`Answer::Done`] when there is none).
    Find(u8),
    /// Delete project file `no`.
    Delete(u8),
    /// Memory for an empty project; the open one is saved first.
    New,
    /// The same with project file `no` in it.
    Open(u8),
    /// Save the open project ([`Answer::Saved`]).
    Save,
    /// Export its song as a WAV file, else as a MIDI file.
    Export { wav: bool, step_len: StepLen },
    /// Save the open project if it changed, and give its memory back.
    Close,
}

impl Op {
    /// It is about the open project, or makes one: it needs the memory a
    /// project lies in. The others can be done beside music.
    #[must_use]
    pub const fn needs_memory(self) -> bool {
        !matches!(self, Op::Find(_) | Op::Delete(_))
    }
}

/// What became of an operation.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Answer {
    Done,
    Failed,
    /// [`Op::Find`]: this one.
    Found(u8, Name),
    /// [`Op::Save`], [`Op::Close`]: written as file `no`.
    Saved(u8, Name),
}

/// Requests waiting at most (the screens wait for most of their answers;
/// more are refused: [`SeqResult::Failed`]).
const QUEUE: usize = 4;

/// See the module.
#[derive(Clone, Debug)]
pub struct Desk {
    /// The saved projects.
    pub list: ProjectList,
    queue: [Option<(SeqRequest, StepLen)>; QUEUE],
    busy: Option<Op>,
    result: SeqResult,
}

impl Desk {
    /// Nothing asked, an empty list.
    pub const NEW: Desk =
        Desk { list: ProjectList::EMPTY, queue: [None; QUEUE], busy: None, result: SeqResult::None };

    /// A request of the screens; an export uses `step_len`.
    pub fn request(&mut self, r: SeqRequest, step_len: StepLen) {
        self.result = SeqResult::None;
        // The one before it, not begun yet, does the same.
        let last = self.queue.iter().rev().flatten().next();
        if last == Some(&(r, step_len)) {
            return;
        }
        match self.queue.iter_mut().find(|q| q.is_none()) {
            Some(q) => *q = Some((r, step_len)),
            None => self.result = SeqResult::Failed,
        }
    }

    /// The outcome of the last request.
    #[must_use]
    pub const fn result(&self) -> SeqResult {
        self.result
    }

    /// The operation being carried out.
    #[must_use]
    pub const fn busy(&self) -> Option<Op> {
        self.busy
    }

    /// Nothing under way and nothing waiting.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.busy.is_none() && self.queue[0].is_none()
    }

    /// The next operation, when none is under way; [`Desk::done`] ends it.
    pub fn next_op(&mut self) -> Option<Op> {
        if self.busy.is_some() {
            return None;
        }
        let (r, step_len) = self.queue[0].take()?;
        self.queue.rotate_left(1);
        self.busy = Some(match r {
            SeqRequest::List => Op::Find(0),
            SeqRequest::New => Op::New,
            SeqRequest::Open(no) => Op::Open(no),
            SeqRequest::Save => Op::Save,
            SeqRequest::Delete(no) => Op::Delete(no),
            SeqRequest::ExportWav => Op::Export { wav: true, step_len },
            SeqRequest::ExportMidi => Op::Export { wav: false, step_len },
            SeqRequest::Close => Op::Close,
        });
        self.busy
    }

    /// The operation under way ended with `a`. `Some`: it goes on with this
    /// one (the list, project by project).
    pub fn done(&mut self, a: Answer) -> Option<Op> {
        let op = self.busy.take()?;
        let ok = a != Answer::Failed;
        match (op, a) {
            (Op::Find(after), Answer::Found(no, name)) if no > after => {
                self.forget(after + 1..=no - 1);
                self.list.put(no, name);
                self.busy = Some(Op::Find(no));
                return self.busy;
            }
            (Op::Find(after), Answer::Done) if after < u8::MAX => self.forget(after + 1..=u8::MAX),
            (Op::Delete(no), Answer::Done) => self.list.remove(no),
            (_, Answer::Saved(..)) => self.saved(a),
            _ => {}
        }
        if self.queue[0].is_none() {
            self.result = if ok { SeqResult::Done } else { SeqResult::Failed };
        }
        None
    }

    /// The project was saved without being asked for (its memory was
    /// needed): the list has it.
    pub fn saved(&mut self, a: Answer) {
        if let Answer::Saved(no, name) = a {
            self.list.put(no, name);
        }
    }

    fn forget(&mut self, nos: core::ops::RangeInclusive<u8>) {
        while let Some(no) = self.list.items().iter().map(|s| s.no).find(|n| nos.contains(n)) {
            self.list.remove(no);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use orpheus_seq::file::clean;
    use std::vec::Vec;

    fn nos(d: &Desk) -> Vec<u8> {
        d.list.items().iter().map(|s| s.no).collect()
    }

    /// The list comes project by project; one that is gone leaves it, and
    /// nothing flickers: what stays is there all the time.
    #[test]
    fn the_list_is_read_in_pieces() {
        let mut d = Desk::NEW;
        for no in [1, 2, 5, 9] {
            d.list.put(no, clean(b"old"));
        }
        d.request(SeqRequest::List, StepLen::Sixteenth);
        assert_eq!(d.next_op(), Some(Op::Find(0)));
        assert_eq!(d.next_op(), None, "one at a time");
        assert_eq!(d.done(Answer::Found(2, clean(b"two"))), Some(Op::Find(2)));
        assert_eq!(nos(&d), [2, 5, 9]);
        assert_eq!(d.done(Answer::Found(7, clean(b"seven"))), Some(Op::Find(7)));
        assert_eq!(nos(&d), [2, 7, 9]);
        assert_eq!(d.result(), SeqResult::None);
        assert_eq!(d.done(Answer::Done), None);
        assert_eq!(nos(&d), [2, 7]);
        assert_eq!(d.list.items()[0].name.as_str(), "two");
        assert_eq!(d.result(), SeqResult::Done);
        assert!(d.idle());
    }

    /// Requests are carried out in order; the result is the last one's.
    #[test]
    fn one_after_the_other() {
        let mut d = Desk::NEW;
        let l = StepLen::Eighth;
        d.request(SeqRequest::Save, l);
        d.request(SeqRequest::Save, l);
        d.request(SeqRequest::ExportWav, l);
        assert_eq!(d.next_op(), Some(Op::Save), "twice the same: once");
        assert_eq!(d.done(Answer::Saved(3, clean(b"Beat"))), None);
        assert_eq!(nos(&d), [3]);
        assert_eq!(d.result(), SeqResult::None, "the export is still to come");
        assert_eq!(d.next_op(), Some(Op::Export { wav: true, step_len: l }));
        assert_eq!(d.done(Answer::Failed), None);
        assert_eq!(d.result(), SeqResult::Failed);
        d.request(SeqRequest::Delete(3), l);
        assert_eq!(d.next_op(), Some(Op::Delete(3)));
        d.done(Answer::Failed);
        assert_eq!(nos(&d), [3], "still on the card");
        assert_eq!(d.done(Answer::Done), None, "nothing under way");
    }

    #[test]
    fn a_full_queue_refuses() {
        let mut d = Desk::NEW;
        for no in 1..=5 {
            assert_eq!(d.result(), SeqResult::None);
            d.request(SeqRequest::Delete(no), StepLen::Sixteenth);
        }
        assert_eq!(d.result(), SeqResult::Failed);
    }

    /// The card's answers cannot make it run for ever.
    #[test]
    fn a_number_twice_ends_the_list() {
        let mut d = Desk::NEW;
        d.request(SeqRequest::List, StepLen::Sixteenth);
        d.next_op();
        assert!(d.done(Answer::Found(4, clean(b"x"))).is_some());
        assert!(d.done(Answer::Found(4, clean(b"x"))).is_none());
    }
}
