//! What the presenter remote sends (UI-6b, 05 §7.12): the actions a key can
//! have and the profiles, one per presentation program.
//!
//! The programs' keys are from their makers' documentation (read
//! 2026-12-25):
//!
//! * PowerPoint, Windows and macOS: Microsoft, "Use keyboard shortcuts to
//!   deliver PowerPoint presentations" (support.microsoft.com, 1524ffce).
//! * Keynote: Apple, Keynote User Guide for Mac, "Keyboard shortcuts"
//!   (support.apple.com, tanfde4a3e6d).
//! * Google Slides, PC and Mac: Google, "Keyboard shortcuts for Google
//!   Slides" (support.google.com/docs/answer/1696717).
//! * Impress: LibreOffice Help, "Shortcut Keys for LibreOffice Impress"
//!   (help.libreoffice.org, simpress/04/01020000) for the running show;
//!   Impress Guide 26.2, "Keyboard shortcuts" for Shift+F5.
//! * Browser: Google, "Chrome keyboard shortcuts"
//!   (support.google.com/chrome/answer/157179): F11 on and off; macOS has
//!   another key.

use crate::combo::{Report, media};
use crate::layout::{self, Layout};
use crate::usage::{self, modifier};

const CTRL: u8 = modifier::LEFT_CTRL;
const SHIFT: u8 = modifier::LEFT_SHIFT;
const ALT: u8 = modifier::LEFT_ALT;
const GUI: u8 = modifier::LEFT_GUI;

/// What an action presses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Press {
    Nothing,
    Key(u8, u8),
    /// The key that types this character on the computer's layout.
    Char(u8, char),
    Media(u8),
}

macro_rules! actions {
    ($($name:ident $label:literal = $press:expr;)*) => {
        /// What a key of the remote does. The numbers are stored (the
        /// Custom profile): append only, 32 at most.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(u8)]
        pub enum Action { $($name),* }

        impl Action {
            pub const ALL: &'static [Action] = &[$(Action::$name),*];

            /// The key's name, the same in every language.
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Action::$name => $label),* }
            }

            const fn press(self) -> Press {
                match self { $(Action::$name => $press),* }
            }
        }
    };
}

actions! {
    Nothing "—" = Press::Nothing;
    Right "Right" = Press::Key(0, usage::RIGHT);
    Left "Left" = Press::Key(0, usage::LEFT);
    Down "Down" = Press::Key(0, usage::DOWN);
    Up "Up" = Press::Key(0, usage::UP);
    PageDown "Page Down" = Press::Key(0, usage::PAGE_DOWN);
    PageUp "Page Up" = Press::Key(0, usage::PAGE_UP);
    Space "Space" = Press::Key(0, usage::SPACE);
    Enter "Enter" = Press::Key(0, usage::ENTER);
    Backspace "Backspace" = Press::Key(0, usage::BACKSPACE);
    Home "Home" = Press::Key(0, usage::HOME);
    End "End" = Press::Key(0, usage::END);
    Escape "Esc" = Press::Key(0, usage::ESCAPE);
    Tab "Tab" = Press::Key(0, usage::TAB);
    F5 "F5" = Press::Key(0, usage::F5);
    ShiftF5 "Shift+F5" = Press::Key(SHIFT, usage::F5);
    CtrlF5 "Ctrl+F5" = Press::Key(CTRL, usage::F5);
    F11 "F11" = Press::Key(0, usage::F11);
    B "B" = Press::Char(0, 'b');
    W "W" = Press::Char(0, 'w');
    F "F" = Press::Char(0, 'f');
    CtrlL "Ctrl+L" = Press::Char(CTRL, 'l');
    CmdEnter "Cmd+Enter" = Press::Key(GUI, usage::ENTER);
    CmdShiftEnter "Cmd+Shift+Enter" = Press::Key(GUI | SHIFT, usage::ENTER);
    CmdOptP "Cmd+Option+P" = Press::Char(GUI | ALT, 'p');
    CmdCtrlF "Cmd+Ctrl+F" = Press::Char(GUI | CTRL, 'f');
    PlayPause "Play/Pause" = Press::Media(media::PLAY_PAUSE);
    NextTrack "Next track" = Press::Media(media::NEXT);
    PreviousTrack "Previous track" = Press::Media(media::PREVIOUS);
    VolumeUp "Volume +" = Press::Media(media::VOLUME_UP);
    VolumeDown "Volume −" = Press::Media(media::VOLUME_DOWN);
    Mute "Mute" = Press::Media(media::MUTE);
}

impl Action {
    #[must_use]
    pub fn from_index(i: u8) -> Action {
        Action::ALL.get(usize::from(i)).copied().unwrap_or(Action::Nothing)
    }

    /// The action behind a report, as a computer with `layout` shows it.
    #[must_use]
    pub fn of(r: Report, layout: Layout) -> Option<Action> {
        Action::ALL.iter().copied().find(|a| a.report(layout) == Some(r))
    }

    /// The report that presses it on a computer with `layout`. Its keys
    /// and modifiers go down together.
    #[must_use]
    pub fn report(self, layout: Layout) -> Option<Report> {
        match self.press() {
            Press::Nothing => None,
            Press::Key(m, u) => Some(Report::key(m, u)),
            Press::Char(m, c) => {
                layout::stroke(layout, c, false).map(|s| Report::key(m | s.modifiers, s.usage))
            }
            Press::Media(b) => Some(Report::Media(b)),
        }
    }
}

/// What the user does on the remote.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Next,
    Previous,
    /// Start the show from its beginning.
    Start,
    /// Go on from the slide shown in the program's window.
    Resume,
    /// End the show.
    End,
    Up,
    Down,
    VolumeUp,
    VolumeDown,
}

/// The keys of the Custom profile the user sets, in the stored order.
pub const CUSTOM_KEYS: usize = 8;

/// The Custom profile before it is changed: Generic's keys, with F5.
pub const CUSTOM_DEFAULT: [Action; CUSTOM_KEYS] = [
    Action::Right,
    Action::Left,
    Action::F5,
    Action::Escape,
    Action::W,
    Action::B,
    Action::VolumeUp,
    Action::VolumeDown,
];

impl Button {
    /// Index in [`CUSTOM_DEFAULT`]: OK is one key there.
    #[must_use]
    pub const fn custom(self) -> usize {
        match self {
            Button::Next => 0,
            Button::Previous => 1,
            Button::Start | Button::Resume => 2,
            Button::End => 3,
            Button::Up => 4,
            Button::Down => 5,
            Button::VolumeUp => 6,
            Button::VolumeDown => 7,
        }
    }
}

/// The program on the computer. The numbers are stored: append only.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum Profile {
    #[default]
    PowerPoint,
    PowerPointMac,
    Keynote,
    GoogleSlides,
    GoogleSlidesMac,
    Impress,
    Browser,
    Generic,
    Media,
    Custom,
}

impl Profile {
    pub const ALL: [Profile; 10] = [
        Profile::PowerPoint,
        Profile::PowerPointMac,
        Profile::Keynote,
        Profile::GoogleSlides,
        Profile::GoogleSlidesMac,
        Profile::Impress,
        Profile::Browser,
        Profile::Generic,
        Profile::Media,
        Profile::Custom,
    ];

    #[must_use]
    pub fn from_index(i: u8) -> Profile {
        Profile::ALL.get(usize::from(i)).copied().unwrap_or_default()
    }

    /// It has a show that starts and ends (Media has not).
    #[must_use]
    pub const fn has_show(self) -> bool {
        !matches!(self, Profile::Media)
    }

    /// Up and Down are the white and the black screen.
    #[must_use]
    pub const fn blanks(self) -> bool {
        !matches!(self, Profile::Browser | Profile::Media | Profile::Custom)
    }

    /// What `b` does; `custom`: the user's keys.
    #[must_use]
    pub fn action(self, b: Button, custom: &[Action; CUSTOM_KEYS]) -> Action {
        use Action as A;
        use Button as B;
        if self == Profile::Custom {
            return custom[b.custom()];
        }
        match (self, b) {
            (Profile::Media, B::Next) => A::NextTrack,
            (Profile::Media, B::Previous) => A::PreviousTrack,
            (Profile::Media, B::Start | B::Resume) => A::PlayPause,
            (Profile::Media, B::End | B::Up) => A::Nothing,
            (Profile::Media, B::Down) => A::Mute,
            (_, B::VolumeUp) => A::VolumeUp,
            (_, B::VolumeDown) => A::VolumeDown,
            (_, B::Next) => A::Right,
            (_, B::Previous) => A::Left,
            (Profile::Browser, B::Up) => A::Up,
            (Profile::Browser, B::Down) => A::Down,
            (Profile::Browser, B::Start | B::Resume | B::End) => A::F11,
            (_, B::Up) => A::W,
            (_, B::Down) => A::B,
            (_, B::End) => A::Escape,
            (Profile::PowerPoint | Profile::Impress, B::Start) => A::F5,
            (Profile::PowerPoint | Profile::Impress, B::Resume) => A::ShiftF5,
            (Profile::PowerPointMac | Profile::GoogleSlidesMac, B::Start) => A::CmdShiftEnter,
            (Profile::PowerPointMac | Profile::GoogleSlidesMac, B::Resume) => A::CmdEnter,
            (Profile::Keynote, B::Start | B::Resume) => A::CmdOptP,
            (Profile::GoogleSlides, B::Start | B::Resume) => A::CtrlF5,
            (Profile::Generic | Profile::Custom, B::Start | B::Resume) => A::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_reports() {
        assert_eq!(Action::ALL.len(), 32, "five bits each in the store");
        for (i, a) in Action::ALL.iter().enumerate() {
            assert_eq!(*a as usize, i);
            assert_eq!(Action::from_index(i as u8), *a);
            for l in Layout::ALL {
                let r = a.report(l);
                assert_eq!(r.is_none(), *a == Action::Nothing, "{a:?} {l:?}");
                assert!(r.is_none_or(|r| !r.is_released()));
                assert_eq!(r.and_then(|r| Action::of(r, l)), r.map(|_| *a), "one action a report");
            }
        }
        for (i, p) in Profile::ALL.iter().enumerate() {
            assert_eq!(*p as usize, i);
            assert_eq!(Profile::from_index(i as u8), *p);
        }
        assert_eq!(Action::from_index(99), Action::Nothing);
        assert_eq!(Profile::from_index(99), Profile::PowerPoint);
    }

    /// W is another key on a French keyboard: the position of the US W
    /// types Z there.
    #[test]
    fn letters_follow_the_layout() {
        assert_eq!(Action::W.report(Layout::Us), Some(Report::key(0, 0x1A)));
        assert_eq!(Action::W.report(Layout::Fr), Some(Report::key(0, 0x1D)));
        assert_eq!(Action::CmdOptP.report(Layout::De), Some(Report::key(GUI | ALT, 0x13)));
    }
}
