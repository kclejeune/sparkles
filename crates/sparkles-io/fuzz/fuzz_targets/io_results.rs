#![no_main]

use libfuzzer_sys::fuzz_target;
use sparkles_io_fuzz::checks;

fuzz_target!(|data: &[u8]| {
    let _ = checks::sparql_results(data);
});
