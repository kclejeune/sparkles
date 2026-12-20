//! EntityIndex drives all segments synchronously on the calling thread.
//! Tantivy's owned Query/Weight/Scorer objects cannot borrow the request.
//! Scope the callback to that traversal, including nested calls and unwinds.
//! A refused operation is sticky since DocSet methods can only signal EOF.
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy)]
struct Control<'a> {
    admit: &'a dyn Fn(usize) -> bool,
    steps: &'a Cell<u8>,
}
scoped_tls_hkt::scoped_thread_local!(static ACTIVE: for<'a> Control<'a>);

pub(super) fn run<T, E>(
    control: impl FnMut(usize) -> Result<(), E>,
    search: impl FnOnce() -> T,
) -> Result<T, E> {
    let control = RefCell::new(control);
    let failure = RefCell::new(None);
    let admit = |bytes| {
        if failure.borrow().is_some() {
            return false;
        }
        if let Err(error) = control.borrow_mut()(bytes) {
            *failure.borrow_mut() = Some(error);
            return false;
        }
        true
    };
    let result = ACTIVE.set(
        Control {
            admit: &admit,
            steps: &Cell::new(0),
        },
        search,
    );
    match failure.into_inner() {
        Some(error) => Err(error),
        None => Ok(result),
    }
}

fn refused() -> tantivy::TantivyError {
    tantivy::TantivyError::InvalidArgument("entity search interrupted".into())
}

pub(super) fn admit(bytes: usize) -> tantivy::Result<()> {
    if ACTIVE.is_set() && !ACTIVE.with(|c| (c.admit)(bytes)) {
        return Err(refused());
    }
    Ok(())
}

/// Tantivy builds one bitset per automaton or inverted range. All filters
/// for a segment coexist, but entity search scores one segment at a time.
/// Include deleted document slots and round up to whole 64-bit buckets.
pub(super) fn admit_bitset(searcher: &tantivy::Searcher) -> tantivy::Result<()> {
    if !ACTIVE.is_set() {
        return Ok(());
    }
    let words = searcher
        .segment_readers()
        .iter()
        .map(|s| (s.max_doc() as usize).div_ceil(64))
        .max()
        .unwrap_or(0);
    admit(words * size_of::<u64>())
}

pub(super) fn check() -> tantivy::Result<()> {
    admit(0)
}

#[inline]
pub(super) fn poll() -> tantivy::Result<()> {
    if ACTIVE.is_set() {
        ACTIVE.with(|c| {
            let step = c.steps.get().wrapping_add(1);
            c.steps.set(step);
            if step == 0 && !(c.admit)(0) {
                return Err(refused());
            }
            Ok(())
        })?;
    }
    Ok(())
}
