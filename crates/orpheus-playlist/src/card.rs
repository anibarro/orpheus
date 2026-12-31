//! The card operations the playlist work needs, each run to its end before
//! it returns.
//!
//! The work goes on in bounded pieces (`crate::desk`), so nothing is gained
//! by a future that could pause inside one; and as futures the pieces took
//! 7.5 KB of code and 1.3 KB of the card task's stack more in the firmware
//! (2026-12-25). Each operation's own future is
//! in the frame of its method here, which is left before the next begins.

use core::future::Future;
use core::ops::{Deref, DerefMut};
use core::pin::pin;
use core::task::{Context, Poll, Waker};

use orpheus_fs::{
    BlockDevice, DirCursor, DirEntry, Error, File, Locator, OpenMode, PathWalk, Removal, SyncPoll, Volume,
};

/// A volume and the task that waits for it.
pub struct Card<'a, 'c, 'w, D: BlockDevice> {
    vol: &'a mut Volume<'c, D>,
    waker: &'w Waker,
}

impl<'c, D: BlockDevice> Deref for Card<'_, 'c, '_, D> {
    type Target = Volume<'c, D>;
    fn deref(&self) -> &Self::Target {
        self.vol
    }
}

impl<D: BlockDevice> DerefMut for Card<'_, '_, '_, D> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.vol
    }
}

#[inline(always)]
fn run<F: Future>(waker: &Waker, f: F) -> F::Output {
    let _sync = SyncPoll::enter();
    let mut f = pin!(f);
    let mut cx = Context::from_waker(waker);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

type R<T, D> = Result<T, Error<<D as BlockDevice>::Error>>;

#[allow(clippy::missing_errors_doc)] // each as the method of `Volume`
impl<'a, 'c, 'w, D: BlockDevice> Card<'a, 'c, 'w, D> {
    /// `waker`: the task's (a card driver's timer needs it).
    pub fn new(vol: &'a mut Volume<'c, D>, waker: &'w Waker) -> Self {
        Self { vol, waker }
    }

    #[inline(never)]
    pub fn read_dir(&mut self, c: &mut DirCursor, e: &mut DirEntry) -> R<bool, D> {
        run(self.waker, self.vol.read_dir(c, e))
    }

    #[inline(never)]
    pub fn open_locator(&mut self, l: Locator, e: &mut DirEntry) -> R<(), D> {
        run(self.waker, self.vol.open_locator(l, e))
    }

    #[inline(never)]
    pub fn walk_step(&mut self, w: &mut PathWalk, path: &str, sets: u32) -> R<Option<Locator>, D> {
        run(self.waker, self.vol.walk_step(w, path, sets))
    }

    #[inline(never)]
    pub fn stat(&mut self, path: &str, e: &mut DirEntry) -> R<(), D> {
        run(self.waker, self.vol.stat(path, e))
    }

    #[inline(never)]
    pub fn open_dir(&mut self, path: &str) -> R<DirCursor, D> {
        run(self.waker, self.vol.open_dir(path))
    }

    #[inline(never)]
    pub fn open(&mut self, path: &str, mode: OpenMode) -> R<File, D> {
        run(self.waker, self.vol.open(path, mode))
    }

    #[inline(never)]
    pub fn create_dir(&mut self, path: &str) -> R<(), D> {
        run(self.waker, self.vol.create_dir(path))
    }

    /// Fill `b`, or up to the file's end.
    #[inline(never)]
    pub fn read(&mut self, f: &mut File, b: &mut [u8]) -> R<usize, D> {
        run(self.waker, self.vol.read_exact_or_eof(f, b))
    }

    #[inline(never)]
    pub fn write(&mut self, f: &mut File, b: &[u8]) -> R<(), D> {
        run(self.waker, self.vol.write(f, b)).map(|_| ())
    }

    #[inline(never)]
    pub fn flush_file(&mut self, f: &mut File) -> R<(), D> {
        run(self.waker, self.vol.flush_file(f))
    }

    #[inline(never)]
    pub fn remove_step(&mut self, r: &mut Removal, path: &str) -> R<bool, D> {
        run(self.waker, self.vol.remove_step(r, path))
    }

    #[inline(never)]
    pub fn write_back_one(&mut self) -> R<bool, D> {
        run(self.waker, self.vol.write_back_one())
    }

    #[inline(never)]
    pub fn rename(&mut self, from: &str, to: &str) -> R<(), D> {
        run(self.waker, self.vol.rename(from, to))
    }

    #[inline(never)]
    pub fn flush(&mut self) -> R<(), D> {
        run(self.waker, self.vol.flush())
    }
}
