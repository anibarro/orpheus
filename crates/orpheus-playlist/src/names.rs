//! Which names on the card stay as they are (TXT-1): the player would lose
//! sight of what they name.

/// Folders the player looks for by their path; those inside another one here
/// follow it.
pub const FOLDERS: [&str; 10] = [
    "/Books",
    "/DCIM",
    "/Images",
    "/IR",
    "/Peripherals",
    "/Photos",
    "/Pictures",
    "/Playlists",
    "/Recordings",
    "/Recordings/Radio",
];
/// The player's own files, all of it.
pub const OWN: &str = "/.orpheus";
/// Everything in it is a book's: its place goes by its path.
pub const BOOKS: &str = "/Books";

/// Why a name stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// A book or a folder with books: the reading place and the bookmarks
    /// go by the path.
    Book,
    /// A folder the player looks for by its name, or its own files.
    ByName,
}

/// `path` is `folder` or in it.
fn within(path: &str, folder: &str) -> bool {
    path.get(..folder.len()).is_some_and(|p| p.eq_ignore_ascii_case(folder))
        && matches!(path.as_bytes().get(folder.len()), None | Some(b'/'))
}

/// `path` is one of the player's own files or folders.
#[must_use]
pub fn own(path: &str) -> bool {
    within(path, OWN)
}

/// Why the file or folder at `path` (absolute) keeps its name; `None`: it
/// may be renamed.
#[must_use]
pub fn stays(path: &str) -> Option<Why> {
    if own(path) || FOLDERS.iter().any(|f| path.eq_ignore_ascii_case(f)) {
        Some(Why::ByName)
    } else if within(path, BOOKS) {
        Some(Why::Book)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_stays() {
        for p in ["/.orpheus", "/.Orpheus/games/x", "/books", "/IR", "/Recordings/radio", "/DCIM"] {
            assert_eq!(stays(p), Some(Why::ByName), "{p}");
        }
        for p in ["/Books/a.epub", "/BOOKS/Series/b.txt", "/Books/Series"] {
            assert_eq!(stays(p), Some(Why::Book), "{p}");
        }
        for p in [
            "/Music",
            "/Bookshelf",
            "/Music/Books/a.txt",
            "/.orpheus2",
            "/Recordings/REC-1.wav",
            "/Recordings/Radio/2026-11-24",
            "/IR/tv.ir",
            "/ä",
            "/",
            "",
        ] {
            assert_eq!(stays(p), None, "{p}");
        }
    }
}
