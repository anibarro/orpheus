//! orpheus-apps: the screens of 05 §6–7 over the service traits of 05 §5.1.
//!
//! `no_std`, no allocator, no hardware. WP UI-2 provides Home, Settings
//! (all groups) and the system screens (boot, charging, power menu, lock
//! screen, quick panel, notices, USB connect dialog, goodbye). The firmware
//! implements [`services::Services`] and runs
//! `orpheus_ui::Shell<screens::AppScreen, Firmware>`.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "books")]
pub mod books;
pub mod browse;
#[cfg(feature = "games")]
pub mod games;
pub mod icons;
#[cfg(test)]
mod id_tests;
#[cfg(feature = "ir")]
pub mod ir;
#[cfg(feature = "jack")]
pub mod jack;
pub mod kept;
pub mod lyrics;
#[cfg(feature = "names")]
pub mod names;
#[cfg(feature = "photos")]
pub mod photos;
#[cfg(feature = "read-aloud")]
pub mod read_aloud;
#[cfg(feature = "remote")]
pub mod remote;
pub mod screens;
#[cfg(feature = "seq")]
pub mod seq;
pub mod services;
pub mod settings;
#[cfg(feature = "sound-card")]
pub mod soundcard;
pub mod strings;
pub mod tools;

pub use screens::AppScreen;
pub use services::Services;
pub use strings::{Lang, Str};

use orpheus_ui::icons::Icon2;

#[cfg(feature = "otp-entry")]
pub mod auth_draft;

/// True if `word` fits in `w` pixels, or is CJK (which breaks anywhere).
#[doc(hidden)]
pub fn strings_fit(g: &mut orpheus_ui::Gfx<'_>, word: &str, font: orpheus_ui::FontId, w: i16) -> bool {
    word.chars().any(orpheus_ui::text::is_cjk) || g.measure(word, font) <= w
}

/// The apps on Home, in grid order (05 §6.2): eleven, and Games (M14) as
/// the twelfth with the `games` feature (the firmware has it since
/// GAME-2's integration).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum App {
    Music,
    Files,
    Radio,
    Bluetooth,
    Recorder,
    Pictures,
    Steps,
    Stopwatch,
    Authenticator,
    UsbDrive,
    Settings,
    /// M14 (05 §7.13). After Settings so that the other apps keep their
    /// Home-screen bits; its bit (11) is on in the default mask.
    #[cfg(feature = "games")]
    Games,
    /// M15 (05 §7.15, BOOK-1). After Games; not on the player yet.
    #[cfg(feature = "books")]
    Books,
    /// M17 (05 §7.16, SEQ-1). After Books; not on the player yet (the
    /// synth is not, SYN-3).
    #[cfg(feature = "seq")]
    Sequencer,
    /// Jack tools (05 §7.17, §7.19, M18): the signal generator and the
    /// peripheral control.
    #[cfg(feature = "jack")]
    JackTools,
}

impl App {
    /// How many apps there are.
    pub const COUNT: usize = 11
        + cfg!(feature = "games") as usize
        + cfg!(feature = "books") as usize
        + cfg!(feature = "seq") as usize
        + cfg!(feature = "jack") as usize;

    pub const ALL: [App; App::COUNT] = [
        App::Music,
        App::Files,
        App::Radio,
        App::Bluetooth,
        App::Recorder,
        App::Pictures,
        App::Steps,
        App::Stopwatch,
        App::Authenticator,
        App::UsbDrive,
        App::Settings,
        #[cfg(feature = "games")]
        App::Games,
        #[cfg(feature = "books")]
        App::Books,
        #[cfg(feature = "seq")]
        App::Sequencer,
        #[cfg(feature = "jack")]
        App::JackTools,
    ];

    /// Home's grid order: [`App::ALL`] with Settings last (Prev on Home's
    /// first cell reaches it).
    pub const GRID: [App; App::COUNT] = [
        App::Music,
        App::Files,
        App::Radio,
        App::Bluetooth,
        App::Recorder,
        App::Pictures,
        App::Steps,
        App::Stopwatch,
        App::Authenticator,
        App::UsbDrive,
        #[cfg(feature = "games")]
        App::Games,
        #[cfg(feature = "books")]
        App::Books,
        #[cfg(feature = "seq")]
        App::Sequencer,
        #[cfg(feature = "jack")]
        App::JackTools,
        App::Settings,
    ];

    #[must_use]
    pub const fn label(self) -> Str {
        match self {
            App::Music => Str::AppMusic,
            App::Files => Str::AppFiles,
            App::Radio => Str::AppRadio,
            App::Bluetooth => Str::AppBluetooth,
            App::Recorder => Str::AppRecorder,
            App::Pictures => Str::AppPictures,
            App::Steps => Str::AppSteps,
            App::Stopwatch => Str::AppStopwatch,
            App::Authenticator => Str::AppAuthenticator,
            App::UsbDrive => Str::AppUsbDrive,
            App::Settings => Str::AppSettings,
            #[cfg(feature = "games")]
            App::Games => Str::AppGames,
            #[cfg(feature = "books")]
            App::Books => Str::AppBooks,
            #[cfg(feature = "seq")]
            App::Sequencer => Str::AppSequencer,
            #[cfg(feature = "jack")]
            App::JackTools => Str::AppJackTools,
        }
    }

    #[must_use]
    pub fn icon(self) -> &'static Icon2 {
        match self {
            App::Music => &icons::MUSIC,
            App::Files => &icons::FILES,
            App::Radio => &icons::RADIO,
            App::Bluetooth => &icons::BLUETOOTH,
            App::Recorder => &icons::RECORDER,
            App::Pictures => &icons::PICTURES,
            App::Steps => &icons::STEPS,
            App::Stopwatch => &icons::STOPWATCH,
            App::Authenticator => &icons::AUTHENTICATOR,
            App::UsbDrive => &icons::USB_DRIVE,
            App::Settings => &icons::SETTINGS,
            #[cfg(feature = "games")]
            App::Games => &icons::GAMES,
            #[cfg(feature = "books")]
            App::Books => &icons::BOOKS,
            #[cfg(feature = "seq")]
            App::Sequencer => &icons::SEQUENCER,
            #[cfg(feature = "jack")]
            App::JackTools => &icons::JACK_TOOLS,
        }
    }

    /// Apps that cannot work without the card (05 §6.6).
    #[must_use]
    pub const fn needs_card(self) -> bool {
        matches!(self, App::Music | App::Files | App::Pictures | App::Recorder | App::UsbDrive)
    }

    /// Built and verified on the player, so the firmware offers it on Home
    /// (its `SystemService::app_available`; all of them since 2026-11-24).
    /// Exhaustive on purpose: a new app is a decision here.
    #[must_use]
    pub const fn on_player(self) -> bool {
        match self {
            App::Music
            | App::Files
            | App::Radio
            | App::Bluetooth
            | App::Recorder
            | App::Pictures
            | App::Steps
            | App::Stopwatch
            | App::Authenticator
            | App::UsbDrive
            | App::Settings => true,
            // On the player with GAME-2's integration (2026-11-25).
            #[cfg(feature = "games")]
            App::Games => true,
            // On the player since BOOK-1/2 (2026-11-27: the firmware feature
            // `books` on by default).
            #[cfg(feature = "books")]
            App::Books => true,
            // Not in the firmware yet (SEQ-1: no synth on the player).
            #[cfg(feature = "seq")]
            App::Sequencer => false,
            // Not in the firmware yet (its feature `jack` is off: no room; an
            // image built with it shows the app all the same,
            // `app_available`).
            #[cfg(feature = "jack")]
            App::JackTools => false,
        }
    }

    #[must_use]
    pub fn from_index(i: u8) -> Option<App> {
        App::ALL.get(usize::from(i)).copied()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use orpheus_ui::theme::{Accent, Theme};
    use orpheus_ui::{DirtySet, FontId, Gfx};

    /// Regression: Recorder and USB Drive were missing from Home on the
    /// player (VER-7, 2026-11-24, first on-device suite run): the
    /// firmware's `app_available` still listed only the apps that existed
    /// when it was last edited. It now asks [`App::on_player`].
    #[test]
    fn regress_every_app_is_on_the_players_home() {
        // Games too since GAME-2's integration (2026-11-25), Books since
        // BOOK-1/2 (2026-11-27).
        for a in App::ALL {
            #[cfg(feature = "seq")]
            if a == App::Sequencer {
                continue;
            }
            // Not in the shipped firmware (its feature `jack` is off).
            #[cfg(feature = "jack")]
            if a == App::JackTools {
                continue;
            }
            assert!(a.on_player(), "{a:?} missing from the player's Home");
        }
    }

    /// Regression: System › About on the player shortened its Hardware row
    /// to "Har…" (VER-7, 2026-11-24, shot system/about): the firmware's
    /// hardware string "Yoton YM03 (ATJ2157)" left the label no room. Label
    /// and value must fit side by side in a row of a scrolling list
    /// (`ListView::draw_row`: label at x 7, value right-aligned 7 px from
    /// the edge, 6 px between them, 4 px for the scroll thumb).
    #[test]
    fn regress_about_hardware_row_fits() {
        let mut fb = std::vec![0u16; orpheus_ui::gfx::FB_PIXELS];
        let mut d = DirtySet::new();
        let mut g = Gfx::new(&mut fb, &mut d, Theme::Dark.palette(Accent::Blue), None);
        let avail = orpheus_ui::gfx::SCREEN_W - 4 - 7 - 7 - 6;
        let fits = |g: &mut Gfx<'_>, value: &str| {
            g.measure(Lang::ENGLISH.get(Str::Hardware), FontId::Ui) + g.measure(value, FontId::Ui) <= avail
        };
        assert!(fits(&mut g, services::PLAYER_HARDWARE));
        assert!(!fits(&mut g, "Yoton YM03 (ATJ2157)"), "the old string");
    }

    /// 2026-12-26, on the player: "Could not be cha…", "Added to the
    /// playl…", "Already in Favouri…": a toast had one line for 110 pixels.
    /// It takes a second one now ([`orpheus_ui::widgets::overlay::Toast`]);
    /// what Orpheus says itself must fit the two.
    #[test]
    fn regress_toasts_were_cut_off() {
        use orpheus_ui::event::Instant;
        use orpheus_ui::widgets::overlay::Toast;
        let mut fb = std::vec![0u16; orpheus_ui::gfx::FB_PIXELS];
        let mut d = DirtySet::new();
        let mut g = Gfx::new(&mut fb, &mut d, Theme::Dark.palette(Accent::Blue), None);
        let mut two = 0;
        for s in [
            Str::AddedToQueue,
            Str::ApeLevelTooHigh,
            Str::BookmarkAdded,
            Str::BookmarksNotSaved,
            Str::GameNotSaved,
            Str::BooksBookmarkAdded,
            Str::BooksBookmarksFull,
            Str::BooksEnd,
            Str::BooksNoBookmarks,
            Str::BooksNoContents,
            Str::BtDisconnected,
            Str::BtDisconnectFirst,
            Str::BtTurnOn,
            Str::BuildingLibrary,
            Str::CardFormatted,
            Str::CardRemoved,
            Str::CheckFailed,
            Str::CouldNotChange,
            Str::Deleted,
            Str::DeveloperOn,
            Str::Done,
            Str::DriveForcedRo,
            Str::DriveNoFolder,
            Str::GameNextGame,
            #[cfg(feature = "ir")]
            Str::IrAdded,
            #[cfg(feature = "ir")]
            Str::IrCardError,
            #[cfg(feature = "ir")]
            Str::IrNoOutput,
            #[cfg(feature = "ir")]
            Str::IrRemoved,
            #[cfg(feature = "jack")]
            Str::JackGuard,
            #[cfg(feature = "jack")]
            Str::JackNoProfiles,
            #[cfg(feature = "jack")]
            Str::JackSaved,
            #[cfg(feature = "jack")]
            Str::JackSaveFailed,
            Str::NoCard,
            Str::NoPresets,
            Str::NoRecordings,
            Str::NoStations,
            Str::NothingPlaying,
            Str::NotYet,
            Str::PlayingNext,
            Str::PresetsFull,
            Str::QueueFull,
            Str::RadioOff,
            Str::RecStopFirst,
            #[cfg(feature = "remote")]
            Str::RemBusy,
            Str::Started,
            Str::StorageBusy,
            Str::TapeGapsShort,
            Str::TapeStarted,
            Str::TapeStopped,
            Str::TrackMissing,
            Str::SongNotFound,
            Str::UpdBattery,
            Str::UpdKeepOn,
            Str::AddedToPlaylist,
            Str::AddedFavourites,
            Str::AlreadyFavourite,
            Str::RemovedFromPlaylist,
            Str::NothingToPlay,
            #[cfg(feature = "names")]
            Str::Renamed,
            #[cfg(feature = "names")]
            Str::FolderMade,
            #[cfg(feature = "names")]
            Str::NameExists,
        ] {
            let text = Lang::ENGLISH.get(s);
            let mut t = Toast::new(text.into(), Instant(0));
            assert_eq!(t.text.as_str(), text, "longer than a toast holds");
            assert!(t.fits(&mut g), "{text}");
            t.draw(&mut g);
            two += u32::from(t.two);
            assert!(t.rect().y >= orpheus_ui::gfx::CONTENT.y);
        }
        assert!(two >= 3, "{two}");
        // A recording that lost sound (the file's name after it may be cut).
        for s in [Str::RecSaved, Str::RecCardFull] {
            let text = std::format!("{} · {} 999", Lang::ENGLISH.get(s), Lang::ENGLISH.get(Str::RecGaps));
            assert!(Toast::new(text.as_str().into(), Instant(0)).fits(&mut g), "{text}");
        }
        let en = |s| Lang::ENGLISH.get(s);
        let text =
            std::format!("{} · {} 999 · {}", en(Str::RecSaved), en(Str::RecGaps), en(Str::RecTryAdpcm));
        assert!(Toast::new(text.as_str().into(), Instant(0)).fits(&mut g), "{text}");
        assert!(
            !Toast::new("Three lines would be needed for all of this one".into(), Instant(0)).fits(&mut g)
        );
    }
}
