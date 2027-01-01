//! Cutting an RDF/XML document into pieces as it is read, for a compressed document or a
//! stream that is too large to hold in memory.
//!
//! The calling thread reads the document, cuts it between the children of `rdf:RDF` as
//! `rdfxml_split` does, and hands each piece to a Rayon task. It keeps a piece until that
//! piece and all the ones before it have parsed, and it reads on only while what it keeps
//! is within [`Limits::in_flight`]. So the pieces it still has when one fails are all
//! that come after the complete ones, and parsing them again in order finds the first
//! error of the document.
//!
//! Where the document cannot be cut, the calling thread parses the rest of it as one last
//! piece, straight from the reader and once all pieces before it are complete. That is
//! so for a child of the root that is larger than half of the limit, for markup or text
//! that does not belong between the children, and for an error of the reader. It is also so
//! for a document type declaration after the root start tag, whose entities hold from there
//! on and lower the budget of the document. The last piece then gives the quads and the
//! error that the whole document has there.
//!
//! A parse that failed stops reading before the next `read` of the reader, also when the
//! reader was interrupted. A `read` that blocks cannot be interrupted from here, so the
//! error is returned only once the reader gives bytes, its end or an error.
//!
//! Only the calling thread waits, never a Rayon task, so a sink may use the pool itself.

use super::rdfxml_split::{self, Child, MAX_HEAD, ROOT_END, Scanner};
use super::*;
use std::collections::VecDeque;

/// The most bytes that the cutter keeps, whatever the number of threads.
const MAX_IN_FLIGHT: usize = 64 << 20;

/// How a stream is cut.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    /// the most pieces that are parsed at once
    pub(super) workers: usize,
    /// the bytes read before a cut is looked for
    pub(super) chunk: usize,
    /// the most bytes kept in pieces and in the buffer that is being filled
    pub(super) in_flight: usize,
}

impl Limits {
    /// Room for two pieces for each worker, since a piece is kept until the ones before it
    /// are complete, and for the one that is being read.
    pub(super) fn new(workers: usize) -> Self {
        let chunk = XML_MIN_CHUNK;
        Limits {
            workers,
            chunk,
            in_flight: workers
                .saturating_mul(2)
                .saturating_add(2)
                .saturating_mul(chunk)
                .min(MAX_IN_FLIGHT),
        }
    }

    /// The most bytes of one piece. Twice as many are within the limit, so the buffer and
    /// a copy of a part of it always fit once the pieces before them are complete.
    fn max_piece(self) -> usize {
        self.in_flight / 2
    }
}

/// A piece that is kept: a run of children, which the last piece has with the end of the
/// document.
struct Piece {
    run: Arc<Vec<u8>>,
    /// the bytes counted for it
    reserved: usize,
    last: bool,
    complete: bool,
}

impl Piece {
    /// Free the bytes of the piece and return how many were counted for it. They may be
    /// counted for others only after this.
    fn free(self) -> usize {
        let Piece { run, reserved, .. } = self;
        let run = Arc::into_inner(run);
        // the task of a complete piece has dropped its reference
        debug_assert!(run.is_some(), "a complete piece is still in use");
        drop(run);
        reserved
    }
}

fn piece_reader<'a>(head: &'a [u8], run: &'a [u8], last: bool) -> impl Read + use<'a> {
    let tail: &[u8] = if last { b"" } else { ROOT_END };
    head.chain(run).chain(tail)
}

/// The pieces from the first one on that is not complete.
#[derive(Default)]
struct Window {
    /// the index in the document of the first of `pieces`
    first: usize,
    pieces: VecDeque<Piece>,
    /// the bytes counted for the pieces and for the buffer of the reader
    held: usize,
    /// how many pieces are being parsed
    active: usize,
}

/// What the reader and the tasks share.
struct Shared<'a, E, S> {
    src: &'a SourceRef<'a>,
    head: &'a [u8],
    fragments: oxrdfxml::RdfXmlFragments,
    limits: Limits,
    /// the pieces from this one on are to stop, which is all of them once a sink failed
    stop_from: AtomicUsize,
    sink_error: Mutex<Option<E>>,
    /// the sinks that no task uses, at most one for each worker
    sinks: Mutex<Vec<S>>,
    /// the prefixes that the last piece ended with
    prefixes: Mutex<BTreeMap<String, String>>,
    window: Mutex<Window>,
    /// notified when a piece ends
    ended: Condvar,
}

impl<E: FromIoError, S: QuadSink<E>> Shared<'_, E, S> {
    /// Whether the document is refused or a sink failed, so that no more of it is read.
    fn failed(&self) -> bool {
        self.stop_from.load(Ordering::Relaxed) != usize::MAX
            || self.fragments.repeats_id_in().is_some()
    }

    fn stopped(&self, i: usize) -> bool {
        is_stopped(&self.stop_from, &self.fragments, i)
    }

    /// Count `bytes` more for the reader once they fit. Returns `false` when the parse
    /// failed instead.
    fn reserve(&self, bytes: usize) -> bool {
        let mut window = self.window.lock();
        while !self.failed() && window.held + bytes > self.limits.in_flight {
            self.ended.wait(&mut window);
        }
        window.held += bytes;
        !self.failed()
    }

    /// Keep `run`, for which the reader has counted `reserved` bytes, as the next piece once
    /// a worker is free, and return its index. Returns `None` when the parse failed.
    fn admit(&self, run: &Arc<Vec<u8>>, reserved: usize, last: bool) -> Option<usize> {
        let mut window = self.window.lock();
        while !self.failed() && window.active >= self.limits.workers {
            self.ended.wait(&mut window);
        }
        if self.failed() {
            return None;
        }
        window.active += 1;
        window.pieces.push_back(Piece {
            run: Arc::clone(run),
            reserved,
            last,
            complete: false,
        });
        Some(window.first + window.pieces.len() - 1)
    }

    /// Parse the piece at `i` on a worker.
    fn parse(&self, i: usize, run: Arc<Vec<u8>>, last: bool, make_sink: impl Fn() -> S) {
        let mut task = Task {
            shared: self,
            i,
            complete: false,
        };
        if self.stopped(i) {
            return;
        }
        let spare = self.sinks.lock().pop();
        let mut sink = spare.unwrap_or_else(make_sink);
        let parsed = parse_rdfxml_piece(
            self.src,
            &self.fragments,
            i,
            piece_reader(self.head, &run, last),
            || self.stopped(i),
            |q| sink.quad(q),
        );
        drop(run);
        match parsed {
            ParsedPiece::Complete(prefixes) => {
                if last {
                    *self.prefixes.lock() = prefixes;
                }
                task.complete = true;
            }
            ParsedPiece::Stopped => {}
            // the piece is parsed again to find the first error of the document
            ParsedPiece::Invalid(_) => {
                self.stop_from.fetch_min(i + 1, Ordering::Relaxed);
            }
            ParsedPiece::SinkFailed(e) => {
                self.sink_error.lock().get_or_insert(e);
                self.stop_from.store(0, Ordering::Relaxed);
                return;
            }
        }
        // before the worker is free, so that the next task takes this sink
        self.sinks.lock().push(sink);
    }

    /// Free the worker of the piece at `i`, and drop the pieces up to the first one that is
    /// not complete or repeats an `rdf:ID`. The uses before it are all known by then. The
    /// pieces are freed without the lock, and the reader gets their bytes only after that,
    /// so what is in memory stays within the limit.
    fn end(&self, i: usize, complete: bool) {
        let mut dropped = Vec::new();
        let mut window = self.window.lock();
        window.active -= 1;
        if complete {
            let at = i - window.first;
            window.pieces[at].complete = true;
        }
        while window.pieces.front().is_some_and(|p| p.complete)
            && self.fragments.repeats_id_in() != Some(window.first)
            && let Some(piece) = window.pieces.pop_front()
        {
            window.first += 1;
            dropped.push(piece);
        }
        // the worker is free
        self.ended.notify_all();
        drop(window);
        if dropped.is_empty() {
            return;
        }
        let freed: usize = dropped.into_iter().map(Piece::free).sum();
        self.window.lock().held -= freed;
        self.ended.notify_all();
    }
}

/// Ends a piece when its task does, also in a panic, which stops the others.
struct Task<'a, 'b, E: FromIoError, S: QuadSink<E>> {
    shared: &'a Shared<'b, E, S>,
    i: usize,
    complete: bool,
}

impl<E: FromIoError, S: QuadSink<E>> Drop for Task<'_, '_, E, S> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.shared.stop_from.store(0, Ordering::Relaxed);
        }
        self.shared.end(self.i, self.complete);
    }
}

/// The rest of a document that is not cut: bytes that were read and the error that the
/// reader gave after them.
type Rest = (Vec<u8>, Option<std::io::Error>);

/// How [`fill`] ended.
enum Filled {
    Full,
    /// the reader is at its end
    End,
    Failed(std::io::Error),
    /// the parse failed, so nothing more is to be read
    Stopped,
}

/// Read from `r` until `buf`, which has room for them, holds `target` bytes. `stopped` is
/// asked before each `read`, also after one that was interrupted, where `read_to_end` would
/// go on by itself.
fn fill(r: &mut impl Read, buf: &mut Vec<u8>, target: usize, stopped: impl Fn() -> bool) -> Filled {
    let mut len = buf.len();
    buf.resize(target, 0);
    let filled = loop {
        if len >= target {
            break Filled::Full;
        }
        if stopped() {
            break Filled::Stopped;
        }
        let step = (target - len).min(INPUT_BUFFER_BYTES);
        match r.read(&mut buf[len..len + step]) {
            Ok(0) => break Filled::End,
            Ok(n) => len += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => break Filled::Failed(e),
        }
    };
    buf.truncate(len);
    filled
}

/// Whether `bytes` may have a document type declaration, which the parser takes in any case
/// of its letters. One in a comment or a CDATA section counts too.
fn may_have_doctype(bytes: &[u8]) -> bool {
    memchr::memmem::find_iter(bytes, b"<!").any(|i| matches!(bytes.get(i + 2), Some(b'D' | b'd')))
}

/// Read the children of the root from `r` and hand them to `spawn` in pieces, each with the
/// bytes counted for it and whether it is the last one. Returns the rest of a document that
/// cannot be cut up to its end, or `None` when it was or the parse failed.
fn cut<E: FromIoError, S: QuadSink<E>>(
    shared: &Shared<'_, E, S>,
    r: &mut impl Read,
    spawn: impl Fn(Vec<u8>, usize, bool),
) -> Option<Rest> {
    let limits = shared.limits;
    let max = limits.max_piece();
    let mut buf = Vec::new();
    let mut reserved = 0;
    let mut target = limits.chunk.min(max);
    // where the scanner is, and the end of the last child it found
    let (mut i, mut depth, mut end) = (0, 0, 0);
    // whether the end of the root follows, after which there is nothing to cut
    let mut root_ended = false;
    let mut is_cut = false;
    loop {
        if target > reserved {
            if !shared.reserve(target - reserved) {
                return None;
            }
            reserved = target;
            buf.reserve_exact(target - buf.len());
        }
        match fill(r, &mut buf, target, || shared.failed()) {
            Filled::Full => {}
            Filled::Stopped => return None,
            // the scanner has not seen all of it, or has passed the end of the root
            Filled::End if is_cut && !may_have_doctype(&buf) => {
                spawn(buf, reserved, true);
                return None;
            }
            // a document of one piece needs no task
            Filled::End => return Some((buf, None)),
            Filled::Failed(e) => return Some((buf, Some(e))),
        }
        let mut other = false;
        while !root_ended {
            let mut scanner = Scanner::new(&buf, i, depth);
            let child = scanner.child();
            (i, depth) = (scanner.i, scanner.depth);
            match child {
                Child::Element => end = i,
                Child::End => root_ended = true,
                Child::More => break,
                Child::Other => {
                    other = true;
                    break;
                }
            }
        }
        if end > 0 {
            // what is after the last child starts the next piece
            let carried = buf.len() - end;
            if !shared.reserve(carried) {
                return None;
            }
            let next = buf[end..].to_vec();
            buf.truncate(end);
            spawn(std::mem::replace(&mut buf, next), reserved, false);
            reserved = carried;
            i -= end;
            end = 0;
            is_cut = true;
        }
        if other || buf.len() >= max {
            return Some((buf, None));
        }
        // a child that is not complete is read on in growing steps, since the scanner goes
        // back to the start of markup that is cut off
        target = buf
            .len()
            .saturating_add(buf.len().max(limits.chunk))
            .min(max);
    }
}

/// A reader that only fails.
struct Failed(Option<std::io::Error>);

impl Read for Failed {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(self
            .0
            .take()
            .unwrap_or_else(|| std::io::ErrorKind::Other.into()))
    }
}

/// Parse an RDF/XML document on several threads as it is read, and return the prefixes it
/// ends with. The sinks are reused, so there is at most one for each worker.
///
/// The quads, the prefixes and the error are those of one parse of the document. A sink
/// that fails stops the others, and its error is returned whatever else is wrong. A
/// document whose root cannot be read on its own, such as one that is not `rdf:RDF`, is
/// parsed whole on the calling thread. That thread waits for the pool, so it must not be
/// one of the pool's.
pub(super) fn parse<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    mut r: impl Read,
    limits: Limits,
    make_sink: F,
) -> std::result::Result<BTreeMap<String, String>, E> {
    let mut start = Vec::new();
    let read = (&mut r).take(MAX_HEAD as u64).read_to_end(&mut start);
    let head = rdfxml_split::head(&start).filter(|_| read.is_ok());
    let fragments = head.and_then(|head| {
        let parser = rdfxml_parser(src)?;
        Some((head, parser.for_streamed_fragments(&start[..head]).ok()?))
    });
    let Some((head, fragments)) = fragments else {
        let mut sink = make_sink();
        let rest: Box<dyn Read + '_> = match read {
            Ok(_) => Box::new(r),
            Err(e) => Box::new(Failed(Some(e))),
        };
        let reader = Cursor::new(start).chain(rest);
        let prefixes = parse_reader(src, source_parser(src)?, reader, |q| sink.quad(q))?;
        sink.finish()?;
        return Ok(prefixes);
    };
    let children = start.split_off(head);
    let shared = Shared {
        src,
        head: &start,
        fragments,
        limits,
        stop_from: AtomicUsize::new(usize::MAX),
        sink_error: Mutex::new(None),
        sinks: Mutex::new(Vec::new()),
        prefixes: Mutex::new(BTreeMap::new()),
        window: Mutex::new(Window::default()),
        ended: Condvar::new(),
    };
    let mut r = PrefixReader {
        prefix: Some(Cursor::new(children)),
        reader: r,
    };
    let rest = rayon::in_place_scope(|scope| {
        let (shared, make_sink) = (&shared, &make_sink);
        cut(shared, &mut r, |run, reserved, last| {
            let run = Arc::new(run);
            if let Some(i) = shared.admit(&run, reserved, last) {
                scope.spawn(move |_| shared.parse(i, run, last, make_sink));
            }
        })
    });

    let failed = shared.failed();
    let Shared {
        fragments,
        sink_error,
        sinks,
        prefixes,
        window,
        ..
    } = shared;
    if let Some(e) = sink_error.into_inner() {
        return Err(e);
    }
    let Window { first, pieces, .. } = window.into_inner();
    let mut sinks = sinks.into_inner();
    let mut prefixes = prefixes.into_inner();
    if failed {
        let sink = sinks.pop().unwrap_or_else(&make_sink);
        return Err(first_rdfxml_error(
            src,
            &fragments,
            first..first + pieces.len(),
            |i| {
                let piece = &pieces[i - first];
                piece_reader(&start, &piece.run, piece.last)
            },
            sink,
        ));
    }
    if let Some((read, error)) = rest {
        // all pieces before it are complete, so this one is parsed as in the whole document
        let mut sink = sinks.pop().unwrap_or_else(&make_sink);
        let rest: Box<dyn Read + '_> = match error {
            None => Box::new(r),
            Some(e) => Box::new(Failed(Some(e))),
        };
        prefixes = match parse_rdfxml_piece(
            src,
            &fragments,
            first,
            start.chain(PrefixReader {
                prefix: Some(Cursor::new(read)),
                reader: rest,
            }),
            || false,
            |q| sink.quad(q),
        ) {
            ParsedPiece::Complete(prefixes) => prefixes,
            ParsedPiece::Invalid(e) | ParsedPiece::SinkFailed(e) => return Err(e),
            ParsedPiece::Stopped => return Err(E::from(Error::Cancelled)),
        };
        sinks.push(sink);
    }
    sinks.into_par_iter().try_for_each(QuadSink::finish)?;
    Ok(prefixes)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Discard;
    impl QuadSink for Discard {
        fn quad(&mut self, _: Quad) -> Result<()> {
            Ok(())
        }

        fn finish(self) -> Result<()> {
            Ok(())
        }
    }

    /// Whenever the reader gets bytes of the limit, the pieces they were counted for are no
    /// longer in memory.
    #[test]
    fn pieces_are_freed_before_their_bytes_are_given_back() {
        const PIECES: usize = 32;
        const BYTES: usize = 1 << 20;
        let head = b"<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">";
        let src = Source::from_bytes(Vec::new(), RdfFormat::RdfXml, None);
        let src = src.as_source_ref();
        let parser = rdfxml_parser(&src).unwrap();
        let shared: Shared<'_, Error, Discard> = Shared {
            src: &src,
            head,
            fragments: parser.for_streamed_fragments(head).unwrap(),
            limits: Limits {
                workers: PIECES,
                chunk: BYTES,
                in_flight: PIECES * BYTES,
            },
            stop_from: AtomicUsize::new(usize::MAX),
            sink_error: Mutex::new(None),
            sinks: Mutex::new(Vec::new()),
            prefixes: Mutex::new(BTreeMap::new()),
            window: Mutex::new(Window::default()),
            ended: Condvar::new(),
        };
        for round in 0..50 {
            let pieces: Vec<_> = (0..PIECES)
                .map(|_| {
                    assert!(shared.reserve(BYTES));
                    let run = Arc::new(vec![1; BYTES]);
                    let i = shared.admit(&run, BYTES, false).unwrap();
                    (i, Arc::downgrade(&run))
                })
                .collect();
            std::thread::scope(|scope| {
                let (shared, pieces) = (&shared, &pieces);
                scope.spawn(move || {
                    // the first piece is the last to end, and gives back all the bytes
                    for (i, _) in pieces.iter().rev() {
                        shared.end(*i, true);
                    }
                });
                assert!(shared.reserve(BYTES));
                let kept = pieces.iter().filter(|(_, run)| run.strong_count() > 0);
                assert_eq!(kept.count(), 0, "round {round}");
            });
            let mut window = shared.window.lock();
            assert_eq!((window.held, window.active), (BYTES, 0));
            window.held = 0;
        }
    }

    #[test]
    fn a_reader_is_asked_before_each_read_whether_to_go_on() {
        // gives a byte, is interrupted and so on
        struct Slow(usize);
        impl Read for Slow {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0 += 1;
                if self.0.is_multiple_of(2) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                buf[0] = b'x';
                Ok(1)
            }
        }
        for reads in 0..6 {
            let asked = std::cell::Cell::new(0);
            let (mut r, mut buf) = (Slow(0), b"ab".to_vec());
            let filled = fill(&mut r, &mut buf, 100, || {
                asked.set(asked.get() + 1);
                asked.get() > reads
            });
            assert!(matches!(filled, Filled::Stopped));
            assert_eq!(r.0, reads);
            assert_eq!(buf.len(), 2 + reads.div_ceil(2));
        }
        let mut buf = Vec::new();
        assert!(matches!(
            fill(&mut Slow(0), &mut buf, 9, || false),
            Filled::Full
        ));
        assert_eq!(buf, [b'x'; 9]);
        let filled = fill(&mut &b"yz"[..], &mut buf, 20, || false);
        assert!(matches!(filled, Filled::End));
        assert_eq!(buf, b"xxxxxxxxxyz");
    }
}
