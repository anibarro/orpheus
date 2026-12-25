#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| orpheus_ir_fuzz::ir_file(data));
