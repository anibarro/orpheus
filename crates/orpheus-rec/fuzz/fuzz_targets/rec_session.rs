#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| orpheus_rec_fuzz::rec_session(data));
