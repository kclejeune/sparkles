//! The live memory of the block reader of N-Triples streams, counted by the shared
//! global allocator.
use super::caller_allocations::{large_peak, reset_large_peak, serial};
use sparkles_core::io::{QuadSink, RdfFormat, Source, parse_lines_in_blocks};

struct Slow(usize);

impl QuadSink for Slow {
    fn quad(&mut self, _: oxrdf::Quad) -> sparkles_core::Result<()> {
        self.0 += 1;
        if self.0.is_multiple_of(4) {
            // the parser falls behind the reader
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(())
    }
    fn finish(self) -> sparkles_core::Result<()> {
        Ok(())
    }
}

#[test]
fn block_buffers_and_the_carried_line_stay_within_two_blocks() {
    let _serial = serial();
    let block = 64 << 10;
    // lines of 40 to 60 KB, shorter than a block, so that most blocks end in the middle of
    // a long line, padded with the spaces N-Triples allows between terms so that the
    // parser itself allocates nothing large
    let mut data = Vec::new();
    for i in 0..80 {
        let pad = " ".repeat(40_000 + i * 250);
        data.extend_from_slice(format!("<http://e/s{i}>{pad}<http://e/p> \"{i}\" .\n").as_bytes());
    }
    let src = Source::from_reader(std::io::Cursor::new(data), RdfFormat::NTriples, None);
    let base = reset_large_peak();
    parse_lines_in_blocks(&src, 1, block, || Slow(0)).unwrap();
    let peak = (large_peak() - base) as usize;
    eprintln!("peak of large allocations: {peak}");
    assert!(
        peak <= 2 * block,
        "large allocations peaked at {peak}, past two blocks of {block}"
    );
}
