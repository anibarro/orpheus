//! What apps keep over a restart beside the settings (GAPS-1): the running
//! stopwatch, the order of Home's icons and the last images of USB Drive.
//! Each is one record of the settings store in the form it has here, so
//! that nothing is copied and a value is written whole or not at all.

use orpheus_ui::text::StrBuf;

use crate::App;
use crate::browse::FileRef;
use crate::services::DriveMedium;

/// The stopwatch: eight bytes.
pub const KEY_WATCH: u16 = 0x06F2;
/// Home's order: a byte per place, the app's number + 1.
pub const KEY_HOME: u16 = 0x06F3;
/// USB Drive's last images: [`IMAGES`] times [`IMAGE`] bytes.
pub const KEY_IMAGES: u16 = 0x06F4;
pub const KEYS: [u16; 3] = [KEY_WATCH, KEY_HOME, KEY_IMAGES];

/// Images remembered.
pub const IMAGES: usize = 3;
/// File (8 bytes), size (7), medium (1), name.
const IMAGE: usize = 16 + NAME;
/// Bytes of a name kept; a longer one ends in "…".
pub const NAME: usize = 32;
/// Places Home's order has room for (apps; Settings is always last).
const PLACES: usize = 24;
const _: () = assert!(App::COUNT <= PLACES);

/// An image presented before.
pub struct Image {
    pub file: FileRef,
    pub size: u64,
    /// As it was presented then.
    pub medium: DriveMedium,
    pub name: StrBuf<NAME>,
}

pub struct Kept {
    /// The clock (seconds since 2000) when the running stopwatch stood at
    /// the time that follows (ms); 0: it stands at that time.
    watch: [u8; 8],
    home: [u8; PLACES],
    images: [u8; IMAGES * IMAGE],
    /// A bit per key of [`KEYS`]: to be written.
    dirty: u8,
}

impl Default for Kept {
    fn default() -> Kept {
        Kept::new()
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).and_then(|b| b.try_into().ok()).map_or(0, u32::from_le_bytes)
}

impl Kept {
    #[must_use]
    pub const fn new() -> Kept {
        Kept { watch: [0; 8], home: [0; PLACES], images: [0; IMAGES * IMAGE], dirty: 0 }
    }

    /// Everything as on a new player, and written so (factory reset).
    pub fn reset(&mut self) {
        *self = Kept { dirty: (1 << KEYS.len()) - 1, ..Kept::new() };
    }

    /// The record of `key`: read into and written from in place. What was
    /// read may be anything (shorter, or another firmware's): it is checked
    /// where it is used.
    pub fn raw(&mut self, key: u16) -> &mut [u8] {
        match key {
            KEY_WATCH => &mut self.watch,
            KEY_HOME => &mut self.home,
            KEY_IMAGES => &mut self.images,
            _ => &mut [],
        }
    }

    /// The next record to write.
    pub fn take_dirty(&mut self) -> Option<u16> {
        let i = self.dirty.trailing_zeros();
        let key = *KEYS.get(i as usize)?;
        self.dirty &= !(1 << i);
        Some(key)
    }

    // ---- Stopwatch

    /// (clock, ms), see [`Kept::watch`].
    #[must_use]
    pub fn watch(&self) -> (u32, u32) {
        (u32_at(&self.watch, 0), u32_at(&self.watch, 4))
    }

    pub fn set_watch(&mut self, at: u32, ms: u32) {
        let mut b = [0; 8];
        b[..4].copy_from_slice(&at.to_le_bytes());
        b[4..].copy_from_slice(&ms.to_le_bytes());
        if b != self.watch {
            self.watch = b;
            self.dirty |= 1;
        }
    }

    /// The clock was set from `old` to `new` (seconds since 2000): the
    /// stopwatch does not jump with it. A correction of a second or two
    /// (the radio's time, every minute) is not worth a write.
    pub fn clock_set(&mut self, old: u32, new: u32) {
        let (at, ms) = self.watch();
        if at != 0 && old.abs_diff(new) > 2 {
            self.set_watch(at.wrapping_add(new).wrapping_sub(old).max(1), ms);
        }
    }

    // ---- Home

    /// Home's apps in the user's order: the ones placed, then the others
    /// (new since) in [`App::GRID`]'s; Settings is last.
    #[must_use]
    pub fn home(&self) -> [App; App::COUNT] {
        let mut out = [App::Settings; App::COUNT];
        let mut n = 0;
        let placed = self.home.iter().filter_map(|&b| App::from_index(b.wrapping_sub(1)));
        for app in placed.chain(App::GRID) {
            if app != App::Settings
                && !out.iter().take(n).any(|a| *a == app)
                && let Some(o) = out.get_mut(n)
            {
                *o = app;
                n += 1;
            }
        }
        out
    }

    /// Exchange two apps' places.
    pub fn swap_home(&mut self, a: App, b: App) {
        let now = self.home();
        for (o, app) in self.home.iter_mut().zip(now) {
            let app = match app {
                x if x == a => b,
                x if x == b => a,
                x => x,
            };
            *o = app as u8 + 1;
        }
        self.dirty |= 2;
    }

    // ---- USB Drive

    /// Image `i`, the last one first.
    #[must_use]
    pub fn image(&self, i: usize) -> Option<Image> {
        let b = self.images.chunks_exact(IMAGE).nth(i)?;
        let (head, name) = b.split_at(16);
        let name = name.split(|&c| c == 0).next()?;
        let name = core::str::from_utf8(name).ok().filter(|n| !n.is_empty())?;
        let mut s = StrBuf::new();
        s.push_str_or_ellipsis(name);
        let high = u32_at(head, 12);
        Some(Image {
            file: FileRef { dir: u32_at(head, 0), index: u32_at(head, 4) },
            size: u64::from(u32_at(head, 8)) | u64::from(high & 0xFF_FFFF) << 32,
            medium: match high >> 24 {
                0 => DriveMedium::Cd,
                1 => DriveMedium::RemovableDisk,
                _ => DriveMedium::FixedDisk,
            },
            name: s,
        })
    }

    /// `file` is presented now: it comes first.
    pub fn used_image(&mut self, file: FileRef, size: u64, medium: DriveMedium, name: &str) {
        let mut b = [0u8; IMAGE];
        b[..8].copy_from_slice(&file.to_bytes());
        b[8..16].copy_from_slice(&size.to_le_bytes());
        b[15] = match medium {
            DriveMedium::Cd => 0,
            DriveMedium::RemovableDisk => 1,
            DriveMedium::FixedDisk => 2,
        };
        let mut s = StrBuf::<NAME>::new();
        s.push_str_or_ellipsis(name);
        if let Some(d) = b.get_mut(16..16 + s.as_str().len()) {
            d.copy_from_slice(s.as_str().as_bytes());
        }
        let at = (0..IMAGES - 1)
            .find(|&i| self.image(i).is_some_and(|m| m.file == file || m.name.as_str() == s.as_str()))
            .unwrap_or(IMAGES - 1);
        if at == 0 && self.images.starts_with(&b) {
            return;
        }
        self.images.copy_within(..at * IMAGE, IMAGE);
        self.images[..IMAGE].copy_from_slice(&b);
        self.dirty |= 4;
    }
}

/// `name` (whole, or its beginning) is `file`'s: a place on the card
/// remembered from an earlier day may hold another file by now.
#[must_use]
pub fn same_name(name: &str, file: &str) -> bool {
    file.starts_with(name.trim_end_matches('…'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_order() {
        let mut k = Kept::new();
        assert_eq!(k.home(), App::GRID);
        k.swap_home(App::Music, App::Files);
        assert_eq!(k.home()[..3], [App::Files, App::Music, App::Radio]);
        assert_eq!(k.home()[App::COUNT - 1], App::Settings);
        assert_eq!((k.take_dirty(), k.take_dirty()), (Some(KEY_HOME), None));
        // An app that came with an update, twice the same, rubbish.
        let r = k.raw(KEY_HOME);
        r.fill(0);
        r[..4].copy_from_slice(&[App::Radio as u8 + 1, 0xEE, App::Radio as u8 + 1, App::Settings as u8 + 1]);
        assert_eq!(k.home()[..3], [App::Radio, App::Music, App::Files]);
        assert_eq!(k.home()[App::COUNT - 1], App::Settings);
        k.reset();
        assert_eq!(k.home(), App::GRID);
        assert_eq!([k.take_dirty(), k.take_dirty(), k.take_dirty()], KEYS.map(Some));
    }

    #[test]
    fn last_images() {
        let mut k = Kept::new();
        assert!(k.image(0).is_none());
        let f = |i| FileRef { dir: 7, index: i };
        for (i, n) in ["a.iso", "b.iso", "c.iso", "d.iso"].iter().enumerate() {
            k.used_image(f(i as u32), 5 << 32, DriveMedium::for_name(n), n);
        }
        let names = |k: &Kept| [0, 1, 2].map(|i| k.image(i).unwrap().name.as_str().chars().next().unwrap());
        assert_eq!(names(&k), ['d', 'c', 'b']);
        assert_eq!(k.image(2).map(|m| (m.file, m.size, m.medium)), Some((f(1), 5 << 32, DriveMedium::Cd)));
        k.used_image(f(1), 1, DriveMedium::FixedDisk, "b.iso");
        assert_eq!(names(&k), ['b', 'd', 'c']);
        assert_eq!(k.take_dirty(), Some(KEY_IMAGES));
        assert_eq!(k.image(0).map(|m| m.medium), Some(DriveMedium::FixedDisk));
        k.used_image(f(1), 1, DriveMedium::FixedDisk, "b.iso");
        assert_eq!(k.take_dirty(), None, "the same again writes nothing");
        // The copy at another place takes the old one's.
        k.used_image(f(9), 1, DriveMedium::Cd, "d.iso");
        assert_eq!(names(&k), ['d', 'b', 'c']);
        let long = "ein sehr langer Name für ein Abbild.iso";
        k.used_image(f(3), 1, DriveMedium::Cd, long);
        assert!(same_name(k.image(0).unwrap().name.as_str(), long));
        assert!(!same_name(k.image(1).unwrap().name.as_str(), long));
        k.raw(KEY_IMAGES).fill(0xFF);
        assert!(k.image(0).is_none());
    }

    #[test]
    fn the_clock_moves_the_stopwatch_stays() {
        let mut k = Kept::new();
        k.clock_set(1000, 5000);
        assert_eq!(k.take_dirty(), None);
        k.set_watch(1000, 500);
        assert_eq!(k.take_dirty(), Some(KEY_WATCH));
        k.clock_set(2000, 2002);
        assert_eq!(k.take_dirty(), None);
        k.clock_set(2000, 5600);
        assert_eq!(k.watch(), (4600, 500));
        k.clock_set(5600, 2000);
        assert_eq!(k.watch(), (1000, 500));
    }
}
