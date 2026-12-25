#![no_std]

/// Exercise the candidate C ABI, 32-bit loads and MIPS32r2 byte swapping.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_toolchain_check(words: &[u32; 4], seed: u32) -> u32 {
    words.iter().fold(seed, |sum, word| sum.wrapping_add(word.swap_bytes()))
}
