#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| orpheus_jack_fuzz::jack_profile(data));
