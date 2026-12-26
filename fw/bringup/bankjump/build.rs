fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg-bins=-T{dir}/../../atj2157-hal/link/ram.ld");
    // `a_leaf` of `store.s` at its link address (bank 0 of 02 §3.7).
    println!("cargo:rustc-link-arg-bins=--defsym=BANK_A_LEAF=0x400001");
    println!("cargo:rerun-if-changed={dir}/../../atj2157-hal/link/ram.ld");
}
