#![no_main]

use libfuzzer_sys::fuzz_target;
use sparkles_bolt::frame::{Dechunker, Event};

const LIMIT: usize = 1000;

/// Read the input in steps of `step` bytes.
fn read(data: &[u8], step: usize) -> (Vec<Event>, bool) {
    let mut chunks = Dechunker::default();
    let mut out = Vec::new();
    for mut part in data.chunks(step) {
        loop {
            match chunks.next(&mut part, LIMIT) {
                Ok(Some(Event::Message(m))) => {
                    assert!(!m.is_empty() && m.len() <= LIMIT);
                    out.push(Event::Message(m));
                }
                Ok(Some(e)) => out.push(e),
                Ok(None) => break,
                Err(_) => return (out, true),
            }
            // a vector doubles its room at most
            assert!(chunks.held() <= 2 * LIMIT);
        }
        assert!(part.is_empty());
    }
    (out, false)
}

// The first byte is the size of a read, which must not change what is read.
fuzz_target!(|data: &[u8]| {
    if let Some((step, data)) = data.split_first() {
        let whole = read(data, usize::MAX);
        assert_eq!(whole, read(data, usize::from(*step).max(1)));
    }
});
