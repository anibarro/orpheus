//! Embeds the reader (`fw/payloads/norread`) that `cargo xtask backup-tool`
//! built. Without it the program still builds and says what is missing.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=ORPHEUS_NORREAD");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("norread.bin");
    let data = std::env::var_os("ORPHEUS_NORREAD").map_or_else(Vec::new, |p| {
        println!("cargo:rerun-if-changed={}", PathBuf::from(&p).display());
        std::fs::read(&p).expect("ORPHEUS_NORREAD names the reader's image")
    });
    std::fs::write(out, data).expect("write OUT_DIR");
}
