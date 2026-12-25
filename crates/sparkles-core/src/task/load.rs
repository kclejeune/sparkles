//! Progress of a load, with an estimate of the time it still needs.
//!
//! A load reports from coarse places only: a phase that starts, a batch of quads that an
//! encoder writes, a few MiB of input that a parser takes and a batch of rows that goes
//! into the index. A report is delivered at most every 200 ms except when a phase
//! starts, so an observer needs no throttling of its own to stay cheap.
//!
//! A load of several sources also reports each of them as a [`LoadFile`]. The sources of a
//! bulk load can be parsed at the same time.

use super::Progress;
use crate::error::Error;
use crate::io::{Source, SourceData};
use parking_lot::{Mutex, MutexGuard};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The least time between two reports within a phase.
const EVERY: Duration = Duration::from_millis(200);

/// Input bytes between two looks at the clock.
const TICK_BYTES: u64 = 1 << 20;

/// The weight of a quad copied from the head state against the bytes of the input.
const COPIED_QUAD_BYTES: u64 = 80;

/// The weight of a quad of the head state that a staged load merges with its own. The
/// merge remaps the index blocks on several threads, so it costs less than a copy.
const MERGED_QUAD_BYTES: u64 = 20;

/// No estimate is given before this time has passed.
const ETA_AFTER: f64 = 1.0;

/// No estimate is given below this fraction.
const ETA_FROM: f64 = 0.02;

/// The time constant, in seconds, with which an estimate follows a changed rate.
const ETA_SMOOTHING: f64 = 3.0;

/// A phase of a load, in the order in which a load goes through them. A small load that is
/// written as a transaction skips the phases between parsing and writing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum LoadPhase {
    /// The input is read, parsed and encoded in batches.
    #[default]
    Parsing,
    /// The vocabularies of the batches are merged.
    Vocabulary,
    /// The quads get their final ids and are sorted in chunks.
    Sorting,
    /// The permutations of the index are written.
    Indexing,
    /// The statistics are written and the commit is published.
    Writing,
    /// The load has finished.
    Done,
}

impl LoadPhase {
    /// The lowercase name of the phase, such as `parsing`.
    pub fn as_str(self) -> &'static str {
        match self {
            LoadPhase::Parsing => "parsing",
            LoadPhase::Vocabulary => "vocabulary",
            LoadPhase::Sorting => "sorting",
            LoadPhase::Indexing => "indexing",
            LoadPhase::Writing => "writing",
            LoadPhase::Done => "done",
        }
    }

    /// The part of a load's fraction that the phase covers. The weights follow the phase
    /// times of bulk loads of 100 million quads and more.
    fn range(self) -> (f64, f64) {
        match self {
            LoadPhase::Parsing => (0.0, 0.45),
            LoadPhase::Vocabulary => (0.45, 0.55),
            LoadPhase::Sorting => (0.55, 0.65),
            LoadPhase::Indexing => (0.65, 0.9),
            LoadPhase::Writing => (0.9, 1.0),
            LoadPhase::Done => (1.0, 1.0),
        }
    }
}

impl std::fmt::Display for LoadPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How far one source of a load is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LoadFileState {
    /// The source waits for its turn.
    #[default]
    Pending,
    /// The source is read and parsed.
    Parsing,
    /// The source was parsed to its end. The load can still have other phases to go
    /// through, and its data is visible only once the whole load is done.
    Done,
    /// The source could not be read or parsed, which ends the load.
    Failed,
}

impl LoadFileState {
    /// The lowercase name of the state, such as `parsing`.
    pub fn as_str(self) -> &'static str {
        match self {
            LoadFileState::Pending => "pending",
            LoadFileState::Parsing => "parsing",
            LoadFileState::Done => "done",
            LoadFileState::Failed => "failed",
        }
    }
}

impl std::fmt::Display for LoadFileState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One source of a load at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct LoadFile {
    /// The [`name`](Source::name) of the source, which can be a path.
    pub name: Arc<str>,
    pub state: LoadFileState,
    /// The bytes taken so far, as stored, so before decompression.
    pub bytes: u64,
    /// The stored size, or `None` for a stream.
    pub total_bytes: Option<u64>,
    /// The quads encoded so far, duplicates included. A bulk load counts them in batches,
    /// so the count can lag behind the bytes until the source is done.
    pub quads: u64,
    /// The predicted time until the source is parsed, on the same terms as
    /// [`LoadProgress::estimated_remaining`].
    pub estimated_remaining: Option<Duration>,
}

impl LoadFile {
    /// The part of the source that was read, in `[0, 1]`. It is `None` for a stream that
    /// has not ended.
    pub fn fraction(&self) -> Option<f32> {
        if self.state == LoadFileState::Done {
            return Some(1.0);
        }
        self.total_bytes
            .map(|total| (self.bytes as f64 / total.max(1) as f64).min(1.0) as f32)
    }

    /// [`estimated_remaining`](Self::estimated_remaining) in whole milliseconds.
    pub fn estimated_remaining_ms(&self) -> Option<u64> {
        self.estimated_remaining.map(millis)
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The state of a load at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct LoadProgress {
    pub phase: LoadPhase,
    /// The estimated fraction done in `[0, 1]`. It never decreases during a load and is 1
    /// only once the load has finished. While the size of the input is not known, it
    /// stays at 0 until the input has been parsed.
    pub fraction: f32,
    /// The input bytes taken so far, as stored, so before decompression.
    pub bytes: u64,
    /// The stored size of the whole input, or `None` when it includes a stream.
    pub total_bytes: Option<u64>,
    /// The quads encoded so far, duplicates included.
    pub quads: u64,
    /// The time since the load started.
    pub elapsed: Duration,
    /// The predicted time to the end of the load. It is `None` while the size of the
    /// input is not known, in the first second and below 2% done.
    pub estimated_remaining: Option<Duration>,
    /// The sources of the load in their order. It is empty for a load without sources,
    /// such as one that a mapping generates.
    pub files: Vec<LoadFile>,
}

impl LoadProgress {
    /// [`estimated_remaining`](Self::estimated_remaining) in whole milliseconds.
    pub fn estimated_remaining_ms(&self) -> Option<u64> {
        self.estimated_remaining.map(millis)
    }

    /// The number of [`files`](Self::files) in `state`.
    pub fn count_files(&self, state: LoadFileState) -> usize {
        self.files.iter().filter(|f| f.state == state).count()
    }

    /// At most `max` of the [`files`](Self::files), in their order. Failed files are kept
    /// first, then those being parsed, those that wait and those that are done.
    pub fn shown_files(&self, max: usize) -> Vec<&LoadFile> {
        if self.files.len() <= max {
            return self.files.iter().collect();
        }
        let mut shown: Vec<usize> = (0..self.files.len()).collect();
        shown.sort_by_key(|&i| match self.files[i].state {
            LoadFileState::Failed => 0,
            LoadFileState::Parsing => 1,
            LoadFileState::Pending => 2,
            LoadFileState::Done => 3,
        });
        shown.truncate(max);
        shown.sort_unstable();
        shown.into_iter().map(|i| &self.files[i]).collect()
    }

    /// The phase and the number of quads, such as `indexing · 1.2M quads`. The names of
    /// the sources are left out, since a server shows the message to other users.
    pub fn message(&self) -> String {
        if self.quads == 0 {
            self.phase.to_string()
        } else {
            format!("{} · {} quads", self.phase, human_count(self.quads))
        }
    }
}

/// A count with at most one decimal and a suffix, such as `950`, `12.3k` or `1.2M`.
pub fn human_count(n: u64) -> String {
    let (div, unit) = match n {
        0..1_000 => return n.to_string(),
        // From here on, one decimal would round up to 1000.0k.
        1_000..999_950 => (1e3, "k"),
        999_950..999_950_000 => (1e6, "M"),
        _ => (1e9, "B"),
    };
    format!("{:.1}{unit}", n as f64 / div)
}

type ObserveFn = Arc<dyn Fn(&LoadProgress) + Send + Sync>;

/// Receives the progress of each load made with the
/// [`WriteOptions`](crate::guard::WriteOptions) that hold it.
///
/// The callback runs on a thread doing the work, one call at a time and in order, so it
/// should return quickly. It must not wait for the store that is being loaded.
#[derive(Clone)]
pub struct LoadObserver {
    f: ObserveFn,
    /// the load in progress
    tracker: Option<Arc<LoadTracker>>,
}

impl LoadObserver {
    pub fn new(f: impl Fn(&LoadProgress) + Send + Sync + 'static) -> LoadObserver {
        LoadObserver {
            f: Arc::new(f),
            tracker: None,
        }
    }

    /// Report the fraction and the message to `progress`, without the estimate.
    pub fn from_progress(progress: Progress) -> LoadObserver {
        LoadObserver::new(move |p| progress.report(p.fraction, &p.message()))
    }

    pub(crate) fn tracker(&self) -> Option<&Arc<LoadTracker>> {
        self.tracker.as_ref()
    }

    /// The observer of one load of `input`, and its tracker. `None` when this one is a step
    /// of a load that is already tracked.
    pub(crate) fn start(
        &self,
        input: impl FnOnce() -> LoadInput,
    ) -> Option<(LoadObserver, Arc<LoadTracker>)> {
        if self.tracker.is_some() {
            return None;
        }
        let tracker = Arc::new(LoadTracker::new(self.f.clone(), input()));
        let observer = LoadObserver {
            f: self.f.clone(),
            tracker: Some(tracker.clone()),
        };
        Some((observer, tracker))
    }
}

impl std::fmt::Debug for LoadObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadObserver")
            .field("active", &self.tracker.is_some())
            .finish_non_exhaustive()
    }
}

/// The stored size of `src`, unless it is a stream.
fn stored_len(src: &Source) -> Option<u64> {
    match &src.data {
        SourceData::Bytes(b) => Some(b.len() as u64),
        SourceData::File(p) => std::fs::metadata(p)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len()),
        SourceData::Reader(_) => None,
    }
}

/// What a load reads. The default is a load without sources, whose size is not known.
#[derive(Default)]
pub(crate) struct LoadInput {
    /// the stored size of all sources, unless one is a stream
    total: Option<u64>,
    /// the address of the first source
    first: usize,
    files: Vec<FileMeter>,
}

impl LoadInput {
    /// The input of a load of `sources`, which stay borrowed until the load returns.
    pub(crate) fn of(sources: &[Source]) -> LoadInput {
        let files: Vec<_> = sources
            .iter()
            .map(|s| FileMeter {
                name: s.name.as_str().into(),
                total: stored_len(s),
                ..Default::default()
            })
            .collect();
        LoadInput {
            total: files.iter().try_fold(0u64, |n, f| n.checked_add(f.total?)),
            first: sources.as_ptr().addr(),
            files,
        }
    }
}

/// The counters of one source.
#[derive(Default)]
struct FileMeter {
    name: Arc<str>,
    total: Option<u64>,
    /// the state, and how long after the start of the load the parsing began
    stage: Mutex<(LoadFileState, Duration)>,
    /// the bytes taken from a file or a buffer
    bytes: AtomicU64,
    /// the bytes taken from a stream, which a restart keeps
    streamed: AtomicU64,
    quads: AtomicU64,
}

impl FileMeter {
    fn state(&self) -> LoadFileState {
        self.stage.lock().0
    }

    fn end(&self, state: LoadFileState) {
        self.stage.lock().0 = state;
    }

    /// The source ended with `error`, unless its load was stopped.
    fn fail(&self, error: &Error) {
        if !matches!(error, Error::Cancelled | Error::Timeout) {
            self.end(LoadFileState::Failed);
        }
    }

    fn restart(&self) {
        *self.stage.lock() = Default::default();
        self.bytes.store(0, Ordering::Relaxed);
        self.quads.store(0, Ordering::Relaxed);
    }

    /// The source after `elapsed` of its load.
    fn show(&self, elapsed: Duration, eta: &mut Eta) -> LoadFile {
        let (state, began) = *self.stage.lock();
        let bytes = self.bytes.load(Ordering::Relaxed) + self.streamed.load(Ordering::Relaxed);
        let estimated_remaining = self
            .total
            .filter(|&total| state == LoadFileState::Parsing && total > 0)
            .and_then(|total| {
                let elapsed = elapsed.saturating_sub(began).as_secs_f64();
                eta.update(elapsed, bytes as f64 / total as f64)
            })
            .and_then(|s| Duration::try_from_secs_f64(s).ok());
        LoadFile {
            name: self.name.clone(),
            state,
            bytes,
            total_bytes: self.total,
            quads: self.quads.load(Ordering::Relaxed),
            estimated_remaining,
        }
    }
}

/// The time left, smoothed so that one fast or slow batch does not move it much.
#[derive(Default)]
pub(super) struct Eta {
    /// when the last estimate was made and what it was, in seconds
    last: Option<(f64, f64)>,
}

impl Eta {
    /// The estimate at `fraction` done after `elapsed` seconds.
    pub(super) fn update(&mut self, elapsed: f64, fraction: f64) -> Option<f64> {
        if elapsed < ETA_AFTER || !(ETA_FROM..1.0).contains(&fraction) {
            return None;
        }
        let raw = elapsed * (1.0 - fraction) / fraction;
        let left = match self.last {
            None => raw,
            Some((at, before)) => {
                let dt = (elapsed - at).max(0.0);
                // Time that has passed counts down the old estimate first.
                let aged = (before - dt).max(0.0);
                aged + (1.0 - (-dt / ETA_SMOOTHING).exp()) * (raw - aged)
            }
        };
        self.last = Some((elapsed, left));
        Some(left)
    }
}

struct State {
    phase: LoadPhase,
    fraction: f64,
    /// where the parsing ends and the merge starts in a staged load
    split: Option<f64>,
    reported: Instant,
    eta: Eta,
    /// the estimate of each source
    file_etas: Vec<Eta>,
    /// the load has returned, so nothing more is reported
    ended: bool,
}

impl State {
    fn range(&self, phase: LoadPhase) -> (f64, f64) {
        let whole = LoadPhase::Indexing.range().1;
        match (self.split, phase) {
            (Some(split), LoadPhase::Parsing) => (0.0, split * whole),
            (Some(split), LoadPhase::Indexing) => (split * whole, whole),
            _ => phase.range(),
        }
    }
}

/// The counters of one load.
pub(crate) struct LoadTracker {
    f: ObserveFn,
    started: Instant,
    total: Option<u64>,
    /// the address of the first source
    first: usize,
    files: Vec<FileMeter>,
    /// the bytes taken from files and buffers
    bytes: AtomicU64,
    /// The bytes taken from streams. A stream is read once, partly before the load's path
    /// is chosen, so a restart keeps them.
    streamed: AtomicU64,
    quads: AtomicU64,
    /// whether encoded quads are copied from the head state
    copying: AtomicBool,
    copy_total: AtomicU64,
    copied: AtomicU64,
    index_total: AtomicU64,
    indexed: AtomicU64,
    state: Mutex<State>,
}

impl LoadTracker {
    fn new(f: ObserveFn, input: LoadInput) -> LoadTracker {
        let started = Instant::now();
        let file_etas = input.files.iter().map(|_| Eta::default()).collect();
        LoadTracker {
            f,
            started,
            total: input.total,
            first: input.first,
            files: input.files,
            bytes: AtomicU64::new(0),
            streamed: AtomicU64::new(0),
            quads: AtomicU64::new(0),
            copying: AtomicBool::new(false),
            copy_total: AtomicU64::new(0),
            copied: AtomicU64::new(0),
            index_total: AtomicU64::new(0),
            indexed: AtomicU64::new(0),
            state: Mutex::new(State {
                phase: LoadPhase::Parsing,
                fraction: 0.0,
                split: None,
                reported: started,
                eta: Eta::default(),
                file_etas,
                ended: false,
            }),
        }
    }

    /// The position of `src` among the sources of the load. It is found by address, since
    /// two sources can have the same name, and is `None` for any other source.
    pub(crate) fn file(&self, src: &Source) -> Option<usize> {
        let offset = std::ptr::from_ref(src).addr().checked_sub(self.first)?;
        let i = offset / size_of::<Source>();
        (i < self.files.len()).then_some(i)
    }

    /// Start `phase` and report it. A phase that has passed is not entered again.
    pub(crate) fn begin(&self, phase: LoadPhase) {
        let state = self.state.lock();
        if phase >= state.phase {
            let from = state.range(phase).0;
            self.report(state, phase, from);
        }
    }

    /// Report that `part` of `phase` is done, unless a report was made just before or
    /// another thread is making one.
    pub(crate) fn step(&self, phase: LoadPhase, part: f64) {
        let Some(state) = self.state.try_lock() else {
            return;
        };
        // A straggler of an earlier phase says nothing about the current one.
        if phase == state.phase && state.reported.elapsed() >= EVERY {
            let (from, to) = state.range(phase);
            self.report(state, phase, from + part.clamp(0.0, 1.0) * (to - from));
        }
    }

    /// The load has finished.
    pub(crate) fn done(&self) {
        self.report(self.state.lock(), LoadPhase::Done, 1.0);
        self.end();
    }

    /// The load has failed. This is reported when a source is the reason, so that an
    /// observer can tell which one it was.
    pub(crate) fn fail(&self) {
        if self
            .files
            .iter()
            .any(|f| f.state() == LoadFileState::Failed)
        {
            let state = self.state.lock();
            let (phase, fraction) = (state.phase, state.fraction);
            self.report(state, phase, fraction);
        }
        self.end();
    }

    /// The load has returned.
    fn end(&self) {
        self.state.lock().ended = true;
    }

    /// The load is staged: its input is parsed alone and then merged with the `quads` of
    /// the head state, which can take far longer than the parsing.
    pub(crate) fn staged(&self, quads: u64) {
        if let Some(total) = self.total {
            let merge = quads as f64 * MERGED_QUAD_BYTES as f64;
            let split = total as f64 / (total as f64 + merge).max(1.0);
            self.state.lock().split = Some(split);
        }
    }

    /// The load falls back to another path, which reads its sources from the start. The
    /// fraction holds its value until the new path has come as far.
    pub(crate) fn restart(&self) {
        let bytes = self.bytes.swap(0, Ordering::Relaxed);
        let quads = self.quads.swap(0, Ordering::Relaxed);
        let mut state = self.state.lock();
        state.split = None;
        for (file, eta) in self.files.iter().zip(&mut state.file_etas) {
            file.restart();
            *eta = Eta::default();
        }
        if bytes == 0 && quads == 0 {
            return;
        }
        state.phase = LoadPhase::Parsing;
        let fraction = state.fraction;
        self.report(state, LoadPhase::Parsing, fraction);
    }

    // The callback runs under the lock, which keeps the reports in order.
    fn report(&self, mut state: MutexGuard<'_, State>, phase: LoadPhase, fraction: f64) {
        if state.ended {
            return;
        }
        let elapsed = self.started.elapsed();
        let most = if phase == LoadPhase::Done { 1.0 } else { 0.999 };
        state.phase = phase;
        state.fraction = fraction.min(most).max(state.fraction);
        state.reported = Instant::now();
        let fraction = state.fraction;
        let estimated_remaining = self
            .total
            .and_then(|_| state.eta.update(elapsed.as_secs_f64(), fraction))
            .and_then(|s| Duration::try_from_secs_f64(s).ok());
        let files = self
            .files
            .iter()
            .zip(&mut state.file_etas)
            .map(|(file, eta)| file.show(elapsed, eta))
            .collect();
        (self.f)(&LoadProgress {
            phase,
            fraction: fraction as f32,
            bytes: self.taken(),
            total_bytes: self.total,
            quads: self.quads.load(Ordering::Relaxed),
            elapsed,
            estimated_remaining,
            files,
        });
    }

    /// The input bytes taken so far.
    fn taken(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed) + self.streamed.load(Ordering::Relaxed)
    }

    /// The part of the parsing that is done, by input bytes and copied quads.
    fn parsed(&self) -> f64 {
        let Some(total) = self.total else { return 0.0 };
        let copied = |n: &AtomicU64| n.load(Ordering::Relaxed) as f64 * COPIED_QUAD_BYTES as f64;
        let all = total as f64 + copied(&self.copy_total);
        if all == 0.0 {
            return 0.0;
        }
        (self.taken() as f64 + copied(&self.copied)) / all
    }

    /// `n` more input bytes were taken from a file or a buffer.
    fn read(&self, n: u64) {
        self.take(&self.bytes, n);
    }

    /// `n` more stored bytes were taken from a stream, the source at `file`.
    pub(crate) fn streamed(&self, n: u64, file: Option<usize>) {
        if let Some(file) = file {
            self.files[file].streamed.fetch_add(n, Ordering::Relaxed);
        }
        self.take(&self.streamed, n);
    }

    fn take(&self, counter: &AtomicU64, n: u64) {
        let before = counter.fetch_add(n, Ordering::Relaxed);
        if before / TICK_BYTES != before.wrapping_add(n) / TICK_BYTES {
            self.step(LoadPhase::Parsing, self.parsed());
        }
    }

    /// `n` more quads were encoded, from the source at `file` when they have one.
    pub(crate) fn encoded(&self, n: u64, file: Option<usize>) {
        if self.copying.load(Ordering::Relaxed) {
            self.copied.fetch_add(n, Ordering::Relaxed);
        } else {
            self.quads.fetch_add(n, Ordering::Relaxed);
            if let Some(file) = file {
                self.files[file].quads.fetch_add(n, Ordering::Relaxed);
            }
        }
        self.step(LoadPhase::Parsing, self.parsed());
    }

    /// The quads encoded until [`copied`](Self::copied) are the `quads` of the head state,
    /// which the new generation takes over.
    pub(crate) fn copying(&self, quads: u64) {
        self.copied.store(0, Ordering::Relaxed);
        self.copy_total.store(quads, Ordering::Relaxed);
        self.copying.store(true, Ordering::Relaxed);
    }

    pub(crate) fn copied(&self) {
        self.copying.store(false, Ordering::Relaxed);
        self.copied
            .store(self.copy_total.load(Ordering::Relaxed), Ordering::Relaxed);
        self.step(LoadPhase::Parsing, self.parsed());
    }

    /// Start [`LoadPhase::Indexing`], which writes `rows` rows over all sort orders.
    pub(crate) fn begin_index(&self, rows: u64) {
        self.indexed.store(0, Ordering::Relaxed);
        self.index_total.store(rows, Ordering::Relaxed);
        self.begin(LoadPhase::Indexing);
    }

    /// `rows` more rows of a sort order went into the index.
    pub(crate) fn indexed(&self, rows: u64) {
        let done = self.indexed.fetch_add(rows, Ordering::Relaxed) + rows;
        let total = self.index_total.load(Ordering::Relaxed).max(1);
        self.step(LoadPhase::Indexing, done as f64 / total as f64);
    }

    /// `src` ended with `error`. A cancelled or late load says nothing about the source.
    pub(crate) fn failed(&self, src: &Source, error: &Error) {
        if let Some(file) = self.file(src) {
            self.files[file].fail(error);
        }
    }

    /// Meter the bytes of `src` while it is parsed.
    pub(crate) fn document(&self, src: &Source) -> DocumentMeter<'_> {
        let file = self.file(src).map(|i| &self.files[i]);
        if let Some(file) = file {
            *file.stage.lock() = (LoadFileState::Parsing, self.started.elapsed());
        }
        DocumentMeter {
            tracker: self,
            file,
            len: match file {
                Some(file) => file.total,
                None => self.total.and_then(|_| stored_len(src)),
            },
            counts: !matches!(&src.data, SourceData::Reader(r) if r.metered()),
            seen: AtomicU64::new(0),
            finished: false,
        }
    }
}

/// Counts the bytes of one document, up to its stored size. The count of the load is taken
/// back when the document is dropped before [`finish`](Self::finish), since its load
/// failed. The document's own count still shows how far it was read.
pub(crate) struct DocumentMeter<'a> {
    tracker: &'a LoadTracker,
    file: Option<&'a FileMeter>,
    len: Option<u64>,
    /// false for a stream that counts its raw bytes itself
    counts: bool,
    seen: AtomicU64,
    finished: bool,
}

impl DocumentMeter<'_> {
    /// Whether [`read`](Self::read) is to be called while the document is parsed.
    pub(crate) fn counts(&self) -> bool {
        self.counts
    }

    pub(crate) fn read(&self, n: u64) {
        let before = self.seen.fetch_add(n, Ordering::Relaxed);
        let n = match self.len {
            Some(len) => n.min(len.saturating_sub(before)),
            None => n,
        };
        if n > 0 {
            self.take(n);
        }
    }

    fn take(&self, n: u64) {
        if let Some(file) = self.file {
            file.bytes.fetch_add(n, Ordering::Relaxed);
        }
        self.tracker.read(n);
    }

    /// The document was parsed to its end.
    pub(crate) fn finish(mut self) {
        self.finished = true;
        if let Some(file) = self.file {
            file.end(LoadFileState::Done);
        }
        if let Some(len) = self.len {
            let rest = len.saturating_sub(self.seen.load(Ordering::Relaxed));
            if rest > 0 {
                self.take(rest);
            }
        }
    }

    /// The parsing ended with `error`. A cancelled or late load says nothing about the
    /// document, and neither does a refusal of its quads, which stops the parser with
    /// [`Error::Cancelled`].
    pub(crate) fn fail(self, error: &Error) {
        if let Some(file) = self.file {
            file.fail(error);
        }
    }
}

impl Drop for DocumentMeter<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let seen = self.seen.load(Ordering::Relaxed);
            let counted = self.len.map_or(seen, |len| seen.min(len));
            self.tracker.bytes.fetch_sub(counted, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::RdfFormat;

    fn recorded(total: Option<u64>) -> (Arc<LoadTracker>, Arc<Mutex<Vec<LoadProgress>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let to = seen.clone();
        let observer = LoadObserver::new(move |p| to.lock().push(p.clone()));
        let input = LoadInput {
            total,
            ..Default::default()
        };
        let (_, tracker) = observer.start(|| input).unwrap();
        (tracker, seen)
    }

    fn recorded_sources(sources: &[Source]) -> (Arc<LoadTracker>, Arc<Mutex<Vec<LoadProgress>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let to = seen.clone();
        let observer = LoadObserver::new(move |p| to.lock().push(p.clone()));
        let (_, tracker) = observer.start(|| LoadInput::of(sources)).unwrap();
        (tracker, seen)
    }

    fn named(name: &str, len: usize) -> Source {
        let mut src = Source::from_bytes(vec![0; len], RdfFormat::NTriples, None);
        src.name = name.into();
        src
    }

    fn states(p: &LoadProgress) -> Vec<&'static str> {
        p.files.iter().map(|f| f.state.as_str()).collect()
    }

    #[test]
    fn each_source_has_its_own_counts() {
        // Two sources can have the same name.
        let sources = [named("a.nt", 100), named("a.nt", 300), named("c.nt", 0)];
        let (t, seen) = recorded_sources(&sources);
        let last = || seen.lock().last().unwrap().clone();
        t.begin(LoadPhase::Parsing);
        assert_eq!(states(&last()), ["pending"; 3]);

        let first = t.document(&sources[0]);
        first.read(40);
        let second = t.document(&sources[1]);
        second.read(5000);
        t.encoded(7, t.file(&sources[1]));
        t.begin(LoadPhase::Parsing);
        let p = last();
        assert_eq!(states(&p), ["parsing", "parsing", "pending"]);
        let counts: Vec<_> = p
            .files
            .iter()
            .map(|f| (f.bytes, f.total_bytes, f.quads))
            .collect();
        assert_eq!(
            counts,
            [(40, Some(100), 0), (300, Some(300), 7), (0, Some(0), 0)]
        );
        assert_eq!((p.bytes, p.total_bytes, p.quads), (340, Some(400), 7));

        first.finish();
        second.finish();
        t.document(&sources[2]).finish();
        t.done();
        let p = last();
        assert_eq!(states(&p), ["done"; 3]);
        assert_eq!(p.count_files(LoadFileState::Done), 3);
        assert!(p.files.iter().all(|f| f.fraction() == Some(1.0)));
        assert!(p.files.iter().all(|f| Some(f.bytes) == f.total_bytes));

        // A source of another slice is none of the load's.
        let other = named("a.nt", 100);
        assert_eq!(t.file(&other), None);
    }

    #[test]
    fn a_source_that_fails_is_reported_and_one_that_is_cancelled_is_not() {
        let sources = [named("a.nt", 100), named("b.nt", 100)];
        for (error, end) in [
            (Error::invalid("syntax"), Some("failed")),
            (Error::Cancelled, None),
            (Error::Timeout, None),
        ] {
            let (t, seen) = recorded_sources(&sources);
            t.begin(LoadPhase::Parsing);
            let document = t.document(&sources[0]);
            document.read(60);
            document.fail(&error);
            t.fail();
            t.begin(LoadPhase::Writing);
            let seen = seen.lock();
            assert_eq!(seen.len(), if end.is_some() { 2 } else { 1 });
            if let Some(end) = end {
                assert_eq!(states(&seen[1]), [end, "pending"]);
                // The load gives the bytes back, and the source shows how far it came.
                assert_eq!((seen[1].bytes, seen[1].files[0].bytes), (0, 60));
                assert_eq!(seen[1].phase, LoadPhase::Parsing);
            }
        }
    }

    #[test]
    fn a_restart_reads_every_source_again_but_keeps_a_stream() {
        let sources = [
            named("a.nt", 100),
            Source::from_reader(std::io::empty(), RdfFormat::NTriples, None),
        ];
        let (t, seen) = recorded_sources(&sources);
        t.document(&sources[0]).finish();
        t.encoded(5, t.file(&sources[0]));
        t.streamed(30, t.file(&sources[1]));
        t.restart();
        let p = seen.lock().last().unwrap().clone();
        assert_eq!(states(&p), ["pending", "pending"]);
        assert_eq!((p.files[0].bytes, p.files[0].quads), (0, 0));
        assert_eq!((p.files[1].bytes, p.files[1].total_bytes), (30, None));
        assert_eq!(p.files[1].fraction(), None);
        assert_eq!(p.total_bytes, None);
    }

    #[test]
    fn the_estimate_of_a_source_starts_with_its_parsing() {
        let file = FileMeter {
            total: Some(100),
            ..Default::default()
        };
        let mut eta = Eta::default();
        file.bytes.store(50, Ordering::Relaxed);
        let mut left = |secs| {
            file.show(Duration::from_secs(secs), &mut eta)
                .estimated_remaining
        };
        assert_eq!(left(20), None);
        *file.stage.lock() = (LoadFileState::Parsing, Duration::from_secs(20));
        assert_eq!(left(20), None);
        assert_eq!(left(30), Some(Duration::from_secs(10)));
        file.end(LoadFileState::Done);
        assert_eq!(left(31), None);
    }

    #[test]
    fn a_short_list_keeps_the_files_that_matter() {
        use LoadFileState::{Done, Failed, Parsing, Pending};
        let mut p = LoadProgress::default();
        for (i, state) in [Done, Parsing, Done, Pending, Failed, Pending]
            .into_iter()
            .enumerate()
        {
            p.files.push(LoadFile {
                name: i.to_string().into(),
                state,
                ..Default::default()
            });
        }
        let names = |max| -> Vec<String> {
            p.shown_files(max)
                .iter()
                .map(|f| f.name.to_string())
                .collect()
        };
        assert_eq!(names(6), ["0", "1", "2", "3", "4", "5"]);
        assert_eq!(names(5), ["0", "1", "3", "4", "5"]);
        assert_eq!(names(3), ["1", "3", "4"]);
        assert_eq!(names(1), ["4"]);
        assert!(names(0).is_empty());
    }

    #[test]
    fn fractions_never_decrease_and_only_a_commit_reaches_one() {
        let (t, seen) = recorded(Some(100));
        for phase in [
            LoadPhase::Parsing,
            LoadPhase::Indexing,
            // passed, so ignored
            LoadPhase::Vocabulary,
            LoadPhase::Writing,
        ] {
            t.begin(phase);
        }
        t.read(1);
        t.restart();
        t.begin(LoadPhase::Writing);
        t.done();
        let seen = seen.lock();
        let phases: Vec<_> = seen.iter().map(|p| p.phase.as_str()).collect();
        assert_eq!(
            phases,
            [
                "parsing", "indexing", "writing", "parsing", "writing", "done"
            ]
        );
        assert!(seen.windows(2).all(|w| w[0].fraction <= w[1].fraction));
        assert!(seen[..5].iter().all(|p| p.fraction < 1.0));
        assert_eq!(seen[5].fraction, 1.0);
        assert_eq!(seen[5].estimated_remaining, None);
    }

    #[test]
    fn steps_are_throttled_and_stragglers_are_dropped() {
        let (t, seen) = recorded(Some(100));
        t.begin(LoadPhase::Vocabulary);
        for i in 0..1000 {
            t.step(LoadPhase::Vocabulary, f64::from(i) / 1000.0);
        }
        // Far fewer than one report per step, however slow the host is.
        assert!(seen.lock().len() < 500);
        let before = seen.lock().len();
        std::thread::sleep(EVERY);
        t.step(LoadPhase::Parsing, 1.0);
        assert_eq!(seen.lock().len(), before);
        t.step(LoadPhase::Vocabulary, 1.0);
        assert_eq!(seen.lock().len(), before + 1);
    }

    #[test]
    fn an_estimate_needs_time_progress_and_an_end() {
        let mut eta = Eta::default();
        assert_eq!(eta.update(0.9, 0.5), None);
        assert_eq!(eta.update(5.0, 0.01), None);
        assert_eq!(eta.update(5.0, 1.0), None);
        assert_eq!(eta.update(5.0, 0.0), None);
        assert_eq!(eta.update(10.0, 0.5), Some(10.0));
        // A steady rate counts the estimate down.
        let left = eta.update(12.0, 0.6).unwrap();
        assert!((left - 8.0).abs() < 1e-9, "{left}");
        // A stall moves the estimate towards the slower rate, but not at once.
        let left = eta.update(13.0, 0.6).unwrap();
        assert!(left > 7.0 && left < 13.0 * 0.4 / 0.6, "{left}");
    }

    #[test]
    fn an_estimate_is_never_negative() {
        let mut eta = Eta::default();
        eta.update(1.0, 0.9).unwrap();
        for i in 2..50 {
            assert!(eta.update(f64::from(i), 0.9).unwrap() >= 0.0);
        }
    }

    #[test]
    fn a_stream_has_no_total_and_no_estimate() {
        let bytes = Source::from_bytes(vec![0; 7], RdfFormat::NTriples, None);
        let total = |sources: &[Source]| LoadInput::of(sources).total;
        assert_eq!(total(std::slice::from_ref(&bytes)), Some(7));
        assert_eq!(total(&[]), Some(0));
        let stream = Source::from_reader(std::io::empty(), RdfFormat::NTriples, None);
        assert_eq!(total(&[bytes, stream]), None);

        let (t, seen) = recorded(None);
        t.read(5 << 20);
        assert_eq!(t.parsed(), 0.0);
        t.begin(LoadPhase::Writing);
        assert_eq!(seen.lock()[0].estimated_remaining, None);
        assert_eq!(seen.lock()[0].total_bytes, None);
    }

    #[test]
    fn a_restart_keeps_the_bytes_of_streams_and_an_ended_load_is_silent() {
        let (t, seen) = recorded(None);
        t.streamed(10, None);
        t.read(5);
        t.restart();
        t.streamed(20, None);
        t.begin(LoadPhase::Writing);
        assert_eq!(seen.lock().last().unwrap().bytes, 30);
        t.end();
        let before = seen.lock().len();
        std::thread::sleep(EVERY);
        t.streamed(5 << 20, None);
        t.begin(LoadPhase::Writing);
        t.done();
        assert_eq!(seen.lock().len(), before);
    }

    #[test]
    fn a_document_counts_its_stored_size_once() {
        let src = Source::from_bytes(vec![0; 1000], RdfFormat::NTriples, None);
        let (t, _) = recorded(Some(2000));
        let doc = t.document(&src);
        doc.read(5000);
        doc.read(5000);
        doc.finish();
        assert_eq!(t.bytes.load(Ordering::Relaxed), 1000);
        // One that fails is taken back, and one that reports little is topped up.
        let doc = t.document(&src);
        doc.read(5000);
        drop(doc);
        assert_eq!(t.bytes.load(Ordering::Relaxed), 1000);
        t.document(&src).finish();
        assert_eq!(t.bytes.load(Ordering::Relaxed), 2000);
        assert_eq!(t.parsed(), 1.0);
    }

    #[test]
    fn copied_quads_are_work_but_not_loaded_quads() {
        let (t, _) = recorded(Some(800));
        t.copying(10);
        t.encoded(5, None);
        assert_eq!(t.parsed(), 0.25);
        t.copied();
        assert_eq!(t.parsed(), 0.5);
        t.encoded(3, None);
        assert_eq!(t.quads.load(Ordering::Relaxed), 3);
        assert_eq!(t.parsed(), 0.5);
    }

    #[test]
    fn a_staged_load_weighs_its_merge_by_the_head() {
        let (t, seen) = recorded(Some(1000));
        t.staged(450);
        t.begin(LoadPhase::Indexing);
        // 1000 bytes to parse and 9000 to merge.
        assert!((seen.lock()[0].fraction - 0.09).abs() < 1e-6);
        t.begin(LoadPhase::Writing);
        assert!((seen.lock()[1].fraction - 0.9).abs() < 1e-6);
    }

    #[test]
    fn an_empty_input_has_no_fraction_to_divide_by() {
        let (t, seen) = recorded(Some(0));
        t.encoded(0, None);
        assert_eq!(t.parsed(), 0.0);
        t.done();
        assert_eq!(seen.lock().last().unwrap().fraction, 1.0);
    }

    #[test]
    fn counts_are_short() {
        for (n, text) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1.0k"),
            (999_949, "999.9k"),
            (999_950, "1.0M"),
            (1_234_567, "1.2M"),
            (2_500_000_000, "2.5B"),
        ] {
            assert_eq!(human_count(n), text);
        }
    }
}
