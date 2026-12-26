//! `set:photocard=1` (AU-14b): a card with real photographs in `/Pictures`
//! for the thumbnail grid and the viewer: a folder, one on its side with an
//! EXIF thumbnail, a progressive JPEG, a damaged one, every format.

use std::sync::{Arc, OnceLock};

use orpheus_fs::host::{Base, RamDisk, block_on};
use orpheus_fs::{CacheSlot, FsKind, MountOptions, OpenMode, Volume};

use crate::pictures;

macro_rules! demo {
    ($f:literal) => {
        include_bytes!(concat!("../web/demo/card/Pictures/", $f))
    };
}

/// The files, in the order of their names.
#[must_use]
pub fn files() -> Vec<(&'static str, Vec<u8>)> {
    let corot = demo!("Corot - Orpheus Leading Eurydice.jpg");
    vec![
        ("/Pictures/Trip/1 Corot.jpg", corot.to_vec()),
        ("/Pictures/Trip/2 Lake.bmp", pictures::bmp(160, 96, &pictures::lake(160, 96))),
        ("/Music/Podcasts/One.mp3", Vec::new()),
        ("/Pictures/Broken.jpg", vec![0xFF, 0xD8, 0xFF, 0xE0]),
        ("/Pictures/Corot - Orpheus Leading Eurydice.jpg", corot.to_vec()),
        ("/Pictures/Corot turned.jpg", include_bytes!("../cards/turned.jpg").to_vec()),
        ("/Pictures/Earthrise.qoi", demo!("Earthrise.qoi").to_vec()),
        ("/Pictures/Hokusai - The Great Wave.bmp", demo!("Hokusai - The Great Wave.bmp").to_vec()),
        ("/Pictures/Lake.bmp", pictures::bmp(160, 96, &pictures::lake(160, 96))),
        (
            "/Pictures/Muybridge - The Horse in Motion.gif",
            demo!("Muybridge - The Horse in Motion.gif").to_vec(),
        ),
        ("/Pictures/Ring Nebula in Lyra.png", demo!("Ring Nebula in Lyra.png").to_vec()),
        ("/Pictures/Ring Nebula progressive.jpg", include_bytes!("../cards/progressive.jpg").to_vec()),
        ("/Pictures/Sunset.qoi", pictures::qoi(72, 120, &pictures::tree(72, 120))),
    ]
}

/// A FAT32 card of 40 MB with `files`.
#[must_use]
pub fn with(files: &[(&str, Vec<u8>)]) -> Base<'static> {
    let mut disk = RamDisk::new(80 * 2048);
    let mut buf = [[0u8; 512]; 32];
    block_on(orpheus_fs::format::format(&mut disk, Some(FsKind::Fat32), 0x5048_4F54, &mut buf))
        .expect("format");
    let mut cache = vec![CacheSlot::EMPTY; 16];
    let mut vol = block_on(Volume::mount(disk, &mut cache, MountOptions::default())).expect("mount");
    for (path, data) in files {
        for (i, _) in path.match_indices('/').skip(1) {
            let _ = block_on(vol.create_dir(&path[..i]));
        }
        let mut f = block_on(vol.open(path, OpenMode::CreateNew)).unwrap_or_else(|e| panic!("{path}: {e:?}"));
        block_on(vol.write(&mut f, data)).expect("write");
        block_on(vol.close(f)).expect("close");
    }
    block_on(vol.flush()).expect("flush");
    let (disk, _) = vol.into_parts();
    Base::Shared(Arc::from(disk.data.into_boxed_slice()))
}

/// The photo card.
#[must_use]
pub fn image() -> Base<'static> {
    static IMG: OnceLock<Base<'static>> = OnceLock::new();
    IMG.get_or_init(|| with(&files())).clone()
}
