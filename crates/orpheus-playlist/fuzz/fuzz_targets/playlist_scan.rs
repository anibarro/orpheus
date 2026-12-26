#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| orpheus_playlist_fuzz::playlist_scan(data));
