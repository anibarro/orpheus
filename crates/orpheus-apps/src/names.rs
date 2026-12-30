//! Names typed on the player (TXT-1, 05 §7.2): what is being named and how
//! far it is. The text is here, not in the screen: covering the screen
//! loses nothing.

use orpheus_ui::widgets::text_entry::{Edit, TextBuf};

use crate::browse::{DirId, FileRef};

/// Longest name that can be typed, its extension included (bytes; the card
/// takes 255 UTF-16 units, which is never less).
pub const MAX: usize = 255;
/// Longest extension kept apart, with its dot.
const EXT: usize = 15;

/// What gets a name (all zero in [`Naming::NEW`]: the player keeps it in
/// memory that is cleared at the start).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum NameWhat {
    /// A new folder; `Naming::at.dir` is the one it goes into.
    #[default]
    NewFolder,
    File,
    Folder,
    /// A playlist by its number in Music (`Naming::at.index`).
    List,
    /// A new playlist, for what `PlayerCmd::Hold` was given; without a name
    /// it gets a number.
    NewList,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum NameState {
    #[default]
    Idle,
    /// The card is asked for the present name.
    Reading,
    Typing,
    /// The card is changing it.
    Busy,
    /// `Naming::new` is what has the name.
    Done,
}

pub struct Naming {
    pub what: NameWhat,
    pub state: NameState,
    /// The text is not the old name any more.
    pub dirty: bool,
    /// Playlists of the card may name it (they go by file names).
    pub listed: bool,
    pub at: FileRef,
    pub new: FileRef,
    /// Kept as it is, behind the text.
    ext: TextBuf<EXT>,
    text: TextBuf<MAX>,
}

/// The stem and the extension that stays (a name that begins with its only
/// dot has none).
fn split(name: &str, file: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if file && i > 0 && name.len() - i <= EXT => name.split_at(i),
        _ => (name, ""),
    }
}

impl Naming {
    pub const NEW: Naming = Naming {
        what: NameWhat::NewFolder,
        state: NameState::Idle,
        dirty: false,
        listed: false,
        at: FileRef { dir: 0, index: 0 },
        new: FileRef { dir: 0, index: 0 },
        ext: TextBuf::new(),
        text: TextBuf::new(),
    };

    /// Begin: the present name is wanted.
    pub fn begin(&mut self, what: NameWhat, at: FileRef) {
        (self.what, self.at, self.new) = (what, at, at);
        self.state = NameState::Reading;
        (self.dirty, self.listed) = (false, matches!(what, NameWhat::File | NameWhat::Folder));
        self.ext.clear();
        self.text.clear();
        if what == NameWhat::NewList {
            // Nothing to ask the card for.
            self.state = NameState::Typing;
            let _ = self.ext.set(".m3u8");
        }
    }

    /// The present name; `false`: it is too long to be typed here.
    pub fn old(&mut self, name: &str) -> bool {
        let (stem, ext) = split(name, matches!(self.what, NameWhat::File | NameWhat::List));
        name.len() <= MAX && self.ext.set(ext) && self.text.set(stem)
    }

    /// Without the extension.
    #[must_use]
    pub fn text(&self) -> &str {
        self.text.as_str()
    }

    #[must_use]
    pub fn ext(&self) -> &str {
        self.ext.as_str()
    }

    pub fn edit(&mut self) -> Edit<'_> {
        self.text.edit_max(MAX - self.ext.len())
    }

    /// Where the listing's focus goes: `f`, or in the folder `dir`, was
    /// what got the name. Told once.
    pub fn named(&mut self, dir: DirId, f: Option<FileRef>) -> Option<FileRef> {
        if self.state != NameState::Done {
            return None;
        }
        self.state = NameState::Idle;
        let here = match self.what {
            NameWhat::NewFolder => self.at.dir == dir.0,
            _ => f == Some(self.at),
        };
        here.then_some(self.new)
    }
}

/// The part of the services that names things on the card.
pub trait NameService {
    /// ([`NameWhat::NewList`]: typing begins at once, no event.)
    /// Ask the card for the name `at` has; `other::PLAYLIST` follows with
    /// `playlist_event::NAME_READY` or why it stays. `false`: not now.
    fn name_begin(&mut self, what: NameWhat, at: FileRef) -> bool;
    /// (An empty one while the card has it.)
    fn naming(&self) -> &Naming;
    /// `None` while the card has it.
    fn naming_mut(&mut self) -> Option<&mut Naming>;
    /// Give it the name typed; `other::PLAYLIST` follows with
    /// `playlist_event::RENAMED`, `FOLDER_MADE`, `ADDED`, `NOTHING`,
    /// `NAME_EXISTS` or `NAME_FAILED`.
    fn name_go(&mut self) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_ui::event::{Event, Instant, Key, KeyPhase};
    use orpheus_ui::widgets::text_entry::{EntryResult, EntrySpec, Refusal, TextEntry};

    #[test]
    fn extensions_stay() {
        for (name, file, stem, ext) in [
            ("a.b.mp3", true, "a.b", ".mp3"),
            ("a.b", false, "a.b", ""),
            (".hidden", true, ".hidden", ""),
            ("no extension", true, "no extension", ""),
            ("Mr. Someone and the long rest", true, "Mr. Someone and the long rest", ""),
        ] {
            let mut n = Naming::NEW;
            n.begin(if file { NameWhat::File } else { NameWhat::Folder }, FileRef { dir: 1, index: 2 });
            assert!(n.old(name));
            assert_eq!((n.text(), n.ext()), (stem, ext));
        }
        let mut n = Naming::NEW;
        n.begin(NameWhat::File, FileRef { dir: 1, index: 2 });
        let mut long = [b'x'; MAX + 1];
        long[250..254].copy_from_slice(b".mp3");
        let name = |len| core::str::from_utf8(&long[..len]).unwrap();
        assert!(!n.old(name(256)), "not cut");
        assert!(n.old(name(254)));
        // 255 bytes in all.
        let mut key = || {
            let ev = Event::Key(Key::Ok, KeyPhase::Up { held: false });
            TextEntry::new(n.text()).handle(&EntrySpec::default(), &mut n.edit(), &ev, Instant(0))
        };
        assert_eq!(key(), EntryResult::Edited);
        assert_eq!(key(), EntryResult::Refused(Refusal::Full));
    }

    #[test]
    fn the_focus_follows_once() {
        let (a, b) = (FileRef { dir: 5, index: 2 }, FileRef { dir: 5, index: 9 });
        let mut n = Naming::NEW;
        for (what, dir, f, to) in [
            (NameWhat::File, 5, Some(a), Some(b)),
            (NameWhat::File, 5, Some(b), None),
            (NameWhat::NewFolder, 5, Some(b), Some(b)),
            (NameWhat::NewFolder, 6, None, None),
        ] {
            n.begin(what, a);
            assert_eq!(n.named(DirId(dir), f), None);
            (n.state, n.new) = (NameState::Done, b);
            assert_eq!(n.named(DirId(dir), f), to);
            assert_eq!(n.named(DirId(dir), f), None);
        }
    }
}
