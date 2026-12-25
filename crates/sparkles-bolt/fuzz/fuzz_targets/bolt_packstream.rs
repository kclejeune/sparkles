#![no_main]

use libfuzzer_sys::fuzz_target;
use sparkles_bolt::Value;
use sparkles_bolt::packstream::decode_message;
use sparkles_bolt::temporal::from_bolt;

/// The bytes that a value of `n` bytes on the wire may ask for.
const FACTOR: usize = 64;

// Any input is refused or is a structure that survives another round trip.
fuzz_target!(|data: &[u8]| {
    let limit = data.len() * FACTOR + 1024;
    let mut asked = 0;
    let decoded = decode_message(data, &mut |n| {
        asked += n;
        asked <= limit
    });
    assert!(asked <= limit, "{asked} bytes for {}", data.len());
    if let Ok(s) = decoded {
        for v in &s.fields {
            if let Value::Structure(s) = v {
                let _ = from_bolt(s);
            }
        }
        let mut bytes = Vec::new();
        Value::Structure(s).encode(&mut bytes);
        let again = decode_message(&bytes, &mut |_| true).expect("an encoded value decodes");
        let mut twice = Vec::new();
        Value::Structure(again).encode(&mut twice);
        assert_eq!(bytes, twice);
    }
});
