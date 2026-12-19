//! In-process SELECT driver for timing-kit.py execution. The parent attaches
//! inherited counters before sending the first line. Only query execution and
//! consumption of the batches run between the second and third handshakes.
use sparkles_core::sparql::{CursorOptions, QueryOptions, select_cursor};
use sparkles_core::store::{Store, StoreOptions};
use std::io::{self, Write};

fn handshake() {
    let mut line = String::new();
    assert!(io::stdin().read_line(&mut line).unwrap() > 0);
}

fn main() {
    handshake();
    let args: Vec<_> = std::env::args().collect();
    let store = Store::open(
        std::path::Path::new(&args[1]),
        StoreOptions {
            result_cache_bytes: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let reps: usize = args[2].parse().unwrap();
    for path in &args[3..] {
        let query = std::fs::read_to_string(path).unwrap();
        let run = |check: bool| {
            let mut cursor = select_cursor(
                store.snapshot(),
                &query,
                &QueryOptions::default(),
                &CursorOptions::default(),
            )
            .unwrap();
            let mut count = 0;
            if check {
                println!("columns {:?}", cursor.variables());
            }
            while let Some(batch) = cursor.next_batch().unwrap() {
                count += batch.len();
                if check {
                    for i in 0..batch.len() {
                        println!("row {:?}", batch.row(i).unwrap().values());
                    }
                }
                std::hint::black_box(batch);
            }
            count
        };
        let expected = run(true);
        println!("ready {expected}");
        io::stdout().flush().unwrap();
        handshake();
        for _ in 0..reps {
            assert_eq!(run(false), expected);
        }
        println!("done");
        io::stdout().flush().unwrap();
        handshake();
    }
}
