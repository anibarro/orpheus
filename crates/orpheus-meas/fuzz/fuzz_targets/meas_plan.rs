#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| orpheus_meas_fuzz::meas_plan(data));
