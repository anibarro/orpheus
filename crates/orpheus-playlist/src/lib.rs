//! Playlists on the card (AU-12, UI-4b; 04 §6.6, 05 §7.1): `.m3u`,
//! `.m3u8`, `.pls` and `.cue` files read in bounded memory, their paths
//! resolved to files of the card, and the player's own lists written so
//! that a power cut leaves either the old list or the new one.
//!
//! * [`scan`]: a pull parser over a window of the file. Nothing is kept of
//!   the list but where the scan is; a row is found again through
//!   [`Marks`], a handful of offsets that thin out as the list grows.
//! * [`path`]: an entry's text to an absolute path of the card (relative
//!   and absolute, both slashes, drive letters, `file:` addresses, UTF-8
//!   or the tag code page), and a card path to one relative to a playlist.
//! * [`tree`]: the card's folders walked in bounded steps, to find the
//!   playlists and to turn a file's locator into its path.
//! * [`edit`]: append, remove, create.
//! * [`names`]: which names on the card stay (TXT-1).
//! * [`desk`]: all of it in bounded pieces of work, for the screens.
//!
//! No allocation, no formatting machinery, no `unsafe`. The formats come
//! from their public descriptions: M3U and its `#EXTINF` lines and PLS from
//! the files players write, CUE from the CDRWIN user's guide's command
//! list. No source code was used.

#![no_std]
#![forbid(unsafe_code)]

pub mod card;
pub mod desk;
pub mod edit;
pub mod names;
pub mod path;
pub mod scan;
pub mod tree;

pub use path::{Path, Unusable, relative, resolve};
pub use scan::{Entry, Format, MARKS, Marks, Scan, Span, Step, WINDOW, label};
pub use tree::{Tree, Visit};
