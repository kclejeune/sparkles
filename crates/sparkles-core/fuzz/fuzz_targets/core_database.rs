#![no_main]

use libfuzzer_sys::fuzz_target;
use sparkles_core_fuzz::checks;

fuzz_target!(|data: &[u8]| {
    let _ = checks::database(data);
});
