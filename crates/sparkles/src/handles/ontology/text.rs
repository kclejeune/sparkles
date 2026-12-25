//! Text rendered under the stop and the memory budget of a request. An axiom of an
//! ontology can name every class of it and an IRI has no length limit, so each buffer is
//! charged before it grows.

use super::check;
use super::classify::Working;
use crate::error::{Error, Result};
use crate::sparql::QueryOptions;
use sparkles_owl::Axiom;
use sparkles_owl::ofn::Renderer;
use std::fmt::{self, Display, Write};

/// The pieces of a text between two checks of the request's controls.
const POLL_EVERY: usize = 64;

/// Charges the buffer of a string that grows as `String` grows it, with the old buffer
/// held while it is copied.
struct Growth<'w> {
    opts: &'w QueryOptions,
    work: &'w Working,
    len: usize,
    capacity: usize,
    pieces: usize,
}

impl<'w> Growth<'w> {
    fn new(opts: &'w QueryOptions, work: &'w Working) -> Self {
        Growth {
            opts,
            work,
            len: 0,
            capacity: 0,
            pieces: 0,
        }
    }

    /// Admits `n` more bytes before they are written.
    fn add(&mut self, n: usize) -> Result<()> {
        if self.pieces.is_multiple_of(POLL_EVERY) || n >= 4096 {
            check(self.opts)?;
        }
        self.pieces += 1;
        self.len = self.len.saturating_add(n);
        if self.len > self.capacity {
            self.capacity = self.len.max(self.capacity.saturating_mul(2)).max(8);
            self.work.lock().grow(self.capacity as u64)?;
        }
        Ok(())
    }
}

/// Leaves `text` alone charged on top of `base`.
fn settle(text: &mut String, base: u64, work: &Working) -> Result<()> {
    text.shrink_to_fit();
    let held = base.saturating_add(text.capacity() as u64);
    let mut work = work.lock();
    work.cover(held)?;
    work.shrink_to(held);
    Ok(())
}

/// `a` in functional-style syntax. The text stays charged to `work`.
pub(super) fn axiom(
    r: &Renderer,
    a: &Axiom,
    opts: &QueryOptions,
    work: &Working,
) -> Result<String> {
    let base = work.lock().bytes();
    let mut growth = Growth::new(opts, work);
    let mut text = r.axiom_controlled(a, &mut |n| growth.add(n))?;
    settle(&mut text, base, work)?;
    Ok(text)
}

/// `d` as text, which stays charged to `work`. A text of more than `limit` bytes is cut at
/// a character boundary and ends with `…`, and no more than that is ever held.
pub(super) fn display(
    d: &dyn Display,
    limit: usize,
    opts: &QueryOptions,
    work: &Working,
) -> Result<String> {
    struct Charged<'w> {
        out: String,
        growth: Growth<'w>,
        limit: usize,
        cut: bool,
        refused: Option<Error>,
    }
    impl Write for Charged<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            let end = boundary(s, self.limit - self.out.len());
            if let Err(e) = self.growth.add(end) {
                self.refused = Some(e);
                return Err(fmt::Error);
            }
            self.out.push_str(&s[..end]);
            self.cut = end < s.len();
            if self.cut { Err(fmt::Error) } else { Ok(()) }
        }
    }
    let base = work.lock().bytes();
    let mut w = Charged {
        out: String::new(),
        growth: Growth::new(opts, work),
        limit,
        cut: false,
        refused: None,
    };
    let written = write!(w, "{d}");
    if let Some(e) = w.refused.take() {
        return Err(e);
    }
    let mut out = w.out;
    if w.cut {
        out.truncate(boundary(&out, limit.saturating_sub('…'.len_utf8())));
        out.push('…');
    } else {
        written.map_err(|_| Error::invalid("a text could not be written"))?;
    }
    settle(&mut out, base, work)?;
    Ok(out)
}

/// The last character boundary of `s` that is at most `at`.
fn boundary(s: &str, at: usize) -> usize {
    let mut at = at.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reasoning::memory::Memory;
    use sparkles_owl::{Class, ClassExpression};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn working(limit: Option<u64>) -> Working {
        Arc::new(parking_lot::Mutex::new(Memory::new(limit, None)))
    }

    fn large() -> Axiom {
        let class = |i: usize| ClassExpression::Class(Class::new(format!("http://ex.org/C{i}")));
        Axiom::equivalent_classes((0..3000).map(class))
    }

    #[test]
    fn a_large_axiom_is_charged_before_it_is_written() {
        let (r, a, opts) = (Renderer::default(), large(), QueryOptions::default());
        let work = working(None);
        let text = axiom(&r, &a, &opts, &work).unwrap();
        assert_eq!(text, r.axiom(&a));
        assert_eq!(work.lock().bytes(), text.capacity() as u64);
        // a budget the text alone fits leaves no room for the copy that grows it
        for limit in [0, 1000, text.len() as u64] {
            let e = axiom(&r, &a, &opts, &working(Some(limit))).unwrap_err();
            assert!(matches!(e, Error::BudgetExceeded(_)), "{limit}: {e}");
        }
        let polls = Arc::new(AtomicUsize::new(0));
        let seen = polls.clone();
        let stopped = QueryOptions {
            cancellation: Some(crate::task::Cancellation::from_check(move || {
                seen.fetch_add(1, Ordering::Relaxed) >= 5
            })),
            ..Default::default()
        };
        let e = axiom(&r, &a, &stopped, &working(None)).unwrap_err();
        assert!(matches!(e, Error::Cancelled), "{e}");
        assert_eq!(polls.load(Ordering::Relaxed), 6);
    }

    #[test]
    fn a_long_text_is_cut_and_never_held_whole() {
        let opts = QueryOptions::default();
        let long = "é".repeat(1 << 20);
        // the two bytes of a character straddle the limit of an odd length
        for limit in [99, 100] {
            let work = working(Some(1024));
            let text = display(&long, limit, &opts, &work).unwrap();
            assert!(text.len() <= limit && text.len() > limit - 5, "{text}");
            assert!(text.ends_with("é…"), "{text}");
            assert!(work.lock().bytes() <= 2 * limit as u64);
        }
        let work = working(Some(1024));
        assert_eq!(display(&"short", 5, &opts, &work).unwrap(), "short");
        let e = display(&long, usize::MAX, &opts, &work).unwrap_err();
        assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
        let cancelled = QueryOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        };
        let e = display(&"short", 5, &cancelled, &work).unwrap_err();
        assert!(matches!(e, Error::Cancelled), "{e}");
    }
}
