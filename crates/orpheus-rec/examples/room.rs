//! `room IMAGE [CLUSTERS]`: room found ahead of a recording as the writer does
//! it (`orpheus_rec::reserve`), for `cargo xtask per-step`
//! (xtask/src/perstep.rs): each piece is one step (`room`) between two calls
//! of [`orpheus_step_mark`]. Nothing in it waits for the card, so it is also
//! the longest stretch in which the capture gets no turn. CLUSTERS: steps of
//! another size, for a comparison. IMAGE is a freshly formatted card.

use orpheus_fs::host::{FileDisk, block_on};
use orpheus_fs::{CacheSlot, MountOptions, OpenMode, Volume};
use orpheus_rec::reserve::{PIECE, Reserve};

/// Between two steps.
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn orpheus_step_mark(n: u32) {
    std::hint::black_box(n);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let img = args.next().expect("room IMAGE [CLUSTERS]");
    let clusters = args.next().map_or(PIECE, |n| n.parse().expect("a number of clusters"));
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let dev = FileDisk::open(std::path::Path::new(&img)).unwrap();
    let mut vol = block_on(Volume::mount(dev, &mut cache, MountOptions::default())).unwrap();
    let mut f = block_on(vol.open("/REC.WAV", OpenMode::Truncate)).unwrap();
    let cluster = vol.cluster_size() * clusters / PIECE;
    let mut room = Reserve::new(176_400, 1 << 30, cluster);
    let mut had = 0;
    for n in 0..24u32 {
        let Some(len) = room.due(0) else { break };
        // (The first steps are smaller where a cluster is large.)
        let whole = len - had == u64::from(cluster * PIECE);
        had = len;
        if whole {
            println!("{n} room");
            orpheus_step_mark(n);
        }
        let ok = block_on(vol.reserve(&mut f, len)).is_ok();
        room.done(len, ok);
        if whole {
            orpheus_step_mark(u32::MAX);
        }
    }
    block_on(vol.close(f)).unwrap();
}
