//! Embeds the images `cargo xtask backup-tool` built. Without them the
//! programs still build and say what is missing.

use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    for (var, name) in [
        ("ORPHEUS_MONITOR", "monitor.bin"),
        ("ORPHEUS_NORREAD", "norread.bin"),
        ("ORPHEUS_NORWRITE", "norwrite.bin"),
        ("ORPHEUS_NORWRITE0", "norwrite0.bin"),
        ("ORPHEUS_RAMTEST", "ramtest.bin"),
        ("ORPHEUS_STAGE1", "stage1.bin"),
        ("ORPHEUS_STAGE2", "stage2.bin"),
    ] {
        println!("cargo:rerun-if-env-changed={var}");
        let data = std::env::var_os(var).map_or_else(Vec::new, |p| {
            println!("cargo:rerun-if-changed={}", PathBuf::from(&p).display());
            std::fs::read(&p).unwrap_or_else(|e| panic!("{var}: {e}"))
        });
        std::fs::write(dir.join(name), data).expect("write OUT_DIR");
    }
}
