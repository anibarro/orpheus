//! A name typed on the player (TXT-1, 05 §7.2): a file's or folder's new
//! name, a new folder. Opened when the card has said that the name may
//! change ([`answer`]); how it went is a toast of the shell's.

use orpheus_ui::event::{Event, UiEvent};
use orpheus_ui::gfx::Gfx;
use orpheus_ui::nav::{Arg, Cx, Dirty, Nav, Screen, StripUse, Wants};
use orpheus_ui::theme::Role;
use orpheus_ui::widgets::dialog::DialogSpec;
use orpheus_ui::widgets::text_entry::{Charset, EntryResult, EntrySpec, Refusal, TextEntry};

use crate::browse::FileRef;
use crate::names::{NameState, NameWhat, Naming};
use crate::services::{Services, playlist_event as ev};
use crate::strings::{Lang, Str};

fn spec(n: &Naming) -> EntrySpec {
    EntrySpec { charset: Charset::FileName, masked: false, min: u8::from(n.what != NameWhat::NewList) }
}
const DLG_DISCARD: u16 = 1;

/// A menu's Rename… or New folder…: ask the card first. [`answer`] goes on.
pub(super) fn begin<S: Services + ?Sized>(cx: &mut Cx<'_, S>, what: NameWhat, at: FileRef) {
    let l = cx.svc.lang();
    if super::captures(cx.svc).is_some() {
        // The recorder has the card, and its file the name it began with.
        cx.ui.toast(l.get(Str::RecStopFirst));
    } else if !cx.svc.name_begin(what, at) {
        cx.ui.toast(l.get(Str::CouldNotChange));
    }
}

/// Add to playlist…, New playlist: its name, then it is made.
pub(super) fn new_list<S: Services + ?Sized>(cx: &mut Cx<'_, S>) -> Nav {
    if cx.svc.name_begin(NameWhat::NewList, FileRef { dir: 0, index: 0 }) {
        return Nav::Replace(super::NAME_ENTRY, Arg(0));
    }
    cx.ui.toast(cx.svc.lang().get(Str::CouldNotChange));
    Nav::Stay
}

/// `other::PLAYLIST` with `value`, for the screen whose menu it was: the
/// keyboard, or why the name stays.
pub(super) fn answer<S: Services + ?Sized>(cx: &mut Cx<'_, S>, value: u32) -> Nav {
    let l = cx.svc.lang();
    let text = match value {
        ev::NAME_READY => return Nav::Push(super::NAME_ENTRY, Arg(0)),
        ev::NAME_BOOK => Str::NameBook,
        ev::NAME_FOLDER => Str::NameFolder,
        ev::NAME_LONG => Str::NameLong,
        _ => return Nav::Stay,
    };
    cx.ui.dialog(DialogSpec::info(0, l.get(Str::NameStays), l.get(text), l.get(Str::Ok)));
    Nav::Stay
}

#[derive(Default)]
pub struct NameScreen {
    te: TextEntry,
    lang: Lang,
    error: Option<Str>,
}

fn title(n: &Naming) -> Str {
    match n.what {
        NameWhat::NewFolder => Str::NameNewFolder,
        NameWhat::NewList => Str::NewPlaylist,
        _ => Str::NameNew,
    }
}

impl<S: Services + ?Sized> Screen<S> for NameScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, _arg: Arg) {
        self.lang = cx.svc.lang();
        self.te = TextEntry::new(cx.svc.naming().text());
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        let l = self.lang;
        match cx.svc.naming().state {
            NameState::Typing => {}
            NameState::Busy | NameState::Reading => return Nav::Stay,
            // (Also when it was covered as the card answered.)
            NameState::Done | NameState::Idle => return Nav::Pop,
        }
        if let Event::Ui(UiEvent::Dialog { id: DLG_DISCARD, button }) = *ev {
            return if button == 1 { Nav::Pop } else { Nav::Stay };
        }
        let now = cx.now;
        let Some(n) = cx.svc.naming_mut() else { return Nav::Stay };
        let r = self.te.handle(&spec(n), &mut n.edit(), ev, now);
        n.dirty |= r == EntryResult::Edited;
        match r {
            EntryResult::None => return Nav::Stay,
            EntryResult::Moved => {}
            EntryResult::Edited => self.error = None,
            EntryResult::Refused(r) => {
                // (As a `match` an 8-byte table, which stays resident:
                // 02 §3.4.)
                static WHY: &[(Refusal, Str)] = &[
                    (Refusal::Full, Str::TypeFull),
                    (Refusal::Character, Str::TypeBadChar),
                    (Refusal::Short, Str::TypeShort),
                ];
                self.error = Some(WHY.iter().find(|w| w.0 == r).map_or(Str::TypeBadName, |w| w.1));
            }
            EntryResult::Cancel if n.dirty => {
                cx.ui.dialog(DialogSpec::destructive(
                    DLG_DISCARD,
                    l.get(Str::DiscardQ),
                    l.get(Str::DiscardText),
                    l.get(Str::Cancel),
                    l.get(Str::DiscardBtn),
                ));
            }
            EntryResult::Done if n.dirty || n.what == NameWhat::NewList => {
                if n.listed {
                    let d = DialogSpec::confirm(
                        0,
                        l.get(Str::NameListsQ),
                        l.get(Str::NameLists),
                        l.get(Str::Cancel),
                        l.get(Str::NameBtn),
                    );
                    if !cx.ui.ask(d) {
                        return Nav::Stay;
                    }
                }
                if !cx.svc.name_go() {
                    cx.ui.toast(l.get(Str::CouldNotChange));
                }
            }
            EntryResult::Cancel | EntryResult::Done => return Nav::Pop,
        }
        cx.ui.redraw();
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        if dirty != Dirty::All {
            return;
        }
        g.clear(Role::Bg);
        let l = self.lang;
        let n = cx.svc.naming();
        let number = n.what == NameWhat::NewList && n.text().is_empty();
        let hint = if number { Str::NameNumber } else { Str::HintTyping };
        let hint = l.get(self.error.unwrap_or(hint));
        self.te.draw(g, &spec(n), n.text(), l.get(title(n)), hint, self.error.is_some());
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, out: &mut orpheus_ui::a11y::Desc) {
        let l = self.lang;
        if let Some(e) = self.error {
            out.say(l.get(e));
        }
        let n = cx.svc.naming();
        self.te.describe(&spec(n), n.text(), l.get(title(n)), out);
    }

    fn wants(&self) -> Wants {
        Wants { strip: StripUse::Content, menu_key: true, ..Wants::default() }
    }
}
