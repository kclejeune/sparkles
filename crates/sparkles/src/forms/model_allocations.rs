//! Caller-attributed allocation in an already prepared model. Decoder work is excluded.
use super::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

thread_local! {
    static TRACK: Cell<bool> = const { Cell::new(false) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}
static WINDOW: AtomicBool = AtomicBool::new(false);
static OUTSIDE: AtomicUsize = AtomicUsize::new(0);
struct Allocator;
#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

fn record(bytes: usize) {
    if TRACK.try_with(Cell::get).unwrap_or(false) {
        let _ = LARGEST.try_with(|largest| largest.set(largest.get().max(bytes)));
    } else if WINDOW.load(Ordering::Acquire) {
        OUTSIDE.fetch_max(bytes, Ordering::Relaxed);
    }
}
// SAFETY: every operation delegates directly to `System` with the caller's exact layout and
// pointer, updating only `const`-initialized TLS `Cell`s and atomics without re-entering allocation.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc` layout preconditions.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            record(layout.size());
        }
        pointer
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc_zeroed` layout preconditions.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            record(layout.size());
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: caller upholds `GlobalAlloc::dealloc` preconditions (`pointer` from `System` with `layout`).
        unsafe { System.dealloc(pointer, layout) };
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, bytes: usize) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::realloc` preconditions (`pointer` from `System` with `layout`).
        let pointer = unsafe { System.realloc(pointer, layout, bytes) };
        if !pointer.is_null() {
            record(bytes);
        }
        pointer
    }
}

pub(super) fn measured<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            WINDOW.store(false, Ordering::Release);
            TRACK.set(false);
        }
    }
    LARGEST.set(0);
    OUTSIDE.store(0, Ordering::Relaxed);
    TRACK.set(true);
    WINDOW.store(true, Ordering::Release);
    let reset = Reset;
    let value = run();
    drop(reset);
    (value, LARGEST.get(), OUTSIDE.load(Ordering::Relaxed))
}

#[test]
fn prepared_group_labels_are_admitted_before_model_copy() {
    let large = "group".repeat(210_000);
    let ds = Dataset::memory();
    ds.load_str_into(
        &format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> .
          ex:R sh:targetNode ex:root ; sh:node ex:Grouped .
          ex:Grouped sh:name \"{large}\" ; sh:property [ sh:path ex:p ] ."
        ),
        crate::io::RdfFormat::Turtle,
        "urn:shapes",
    )
    .unwrap();
    ds.update("INSERT DATA { <http://ex/root> <http://ex/p> \"value\" }")
        .unwrap();
    let forms = ds.forms();
    let request = FormRequest::new(
        "http://ex/root",
        FormSettings {
            shapes: ShapesSource::Graphs,
            graphs: vec!["urn:shapes".into()],
            ..Default::default()
        },
    );
    // Shapes, dictionaries and source prefixes are prepared before this scope.
    let mut built = forms
        .prepare_model(&request, &Default::default(), None)
        .unwrap();
    let (ordinary, baseline, baseline_outside) = measured(|| built.model(true, "main"));
    assert!(
        baseline >= large.len(),
        "the ordinary model did not exercise the label copy"
    );
    drop(ordinary.unwrap());
    built.limits.controls.preparation = Some(nested::Preparation::of(&QueryOptions {
        max_memory_bytes: Some(128_000),
        ..Default::default()
    }));
    let (limited, refused, outside) = measured(|| built.model(true, "main"));
    assert!(
        refused < 16 * 1024,
        "unadmitted model copy allocated {refused} bytes"
    );
    let error = limited.unwrap_err();
    assert!(error.to_string().contains("preparation allowance"));
    eprintln!(
        "prepared adapter allocation: baseline_largest={baseline}, refused_largest={refused}, baseline_outside_thread_largest={baseline_outside}, refused_outside_thread_largest={outside}"
    );
}

#[test]
fn c29_flat_values_admit_relocation_before_allocating() {
    let ds = Dataset::memory();
    let values = (0..2048)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(",");
    ds.update(&format!("INSERT DATA {{ <urn:focus> <urn:p> {values} }}"))
        .unwrap();
    let limits = Limits::of(&QueryOptions {
        max_memory_bytes: Some(4 << 20),
        ..Default::default()
    })
    .unwrap();
    let _other = limits.read.reserve((4 << 20) - (300 << 10)).unwrap();
    let read = Reader::new(&ds.store().snapshot(), None, &limits).unwrap();
    let focus = Term::NamedNode(NamedNode::new_unchecked("urn:focus"));
    let path = FieldPath::Predicate(NamedNode::new_unchecked("urn:p"));
    let (result, largest, _) = measured(|| read.values(&focus, &path));
    assert!(
        largest < size_of::<FormValue>() * 1024,
        "unadmitted flat field allocation of {largest}"
    );
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
}

#[test]
fn c29_covered_predicates_do_not_accumulate_copy_charges() {
    let ds = Dataset::memory();
    let iri = format!("urn:{}", "x".repeat(8192));
    let values = (0..100)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(",");
    ds.update(&format!("INSERT DATA {{ <urn:focus> <{iri}> {values} }}"))
        .unwrap();
    let limits = Limits::of(&QueryOptions {
        max_memory_bytes: Some(128 << 10),
        ..Default::default()
    })
    .unwrap();
    let read = Reader::new(&ds.store().snapshot(), None, &limits).unwrap();
    let focus = Term::NamedNode(NamedNode::new_unchecked("urn:focus"));
    let before = limits.read.used();
    assert!(
        read.others(&focus, &BTreeSet::from([iri]))
            .unwrap()
            .is_empty()
    );
    assert_eq!(before, limits.read.used());
}

#[test]
fn c29_flat_retention_accepts_deep_triple_terms() {
    let limits = Limits::of(&QueryOptions {
        max_memory_bytes: Some(4 << 20),
        ..Default::default()
    })
    .unwrap();
    let mut term = Term::Literal(oxrdf::Literal::from(1));
    for _ in 0..crate::nesting::MAX_TRIPLE_TERMS {
        term = Term::Triple(Box::new(oxrdf::Triple::new(
            NamedNode::new_unchecked("urn:s"),
            NamedNode::new_unchecked("urn:p"),
            term,
        )));
    }
    limits.retained_term(&term).unwrap();
}

#[test]
fn c29_flat_sort_refuses_before_rendering_a_large_key() {
    let ds = Dataset::memory();
    let limits = Limits::of(&QueryOptions {
        max_memory_bytes: Some(4 << 20),
        ..Default::default()
    })
    .unwrap();
    let _other = limits.read.reserve((4 << 20) - 8192).unwrap();
    let read = Reader::new(&ds.store().snapshot(), None, &limits).unwrap();
    let mut values = ["x".repeat(512 << 10), "y".into()]
        .into_iter()
        .map(|value| FormValue {
            term: Term::Literal(oxrdf::Literal::new_simple_literal(value)),
            graph: None,
            label: None,
            read_only: false,
            reason: None,
            items: None,
        })
        .collect();
    let before = limits.read.used();
    let (result, largest, _) = measured(|| read.sort_values(&mut values));
    assert!(largest < 8192, "unadmitted sort key of {largest} bytes");
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
    assert_eq!(limits.read.used(), before);
}

#[test]
fn c29_render_formats_once_and_transfers_live_capacity() {
    struct Key(Cell<usize>);
    impl std::fmt::Display for Key {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.set(self.0.get() + 1);
            for _ in 0..25 {
                f.write_str("é☃")?;
            }
            Ok(())
        }
    }
    let limits = Limits::of(&QueryOptions::default()).unwrap();
    let before = limits.read.used();
    let mut held = limits.read.reserve(7).unwrap();
    let key = Key(Cell::new(0));
    let text = render(&key, &limits.read, &mut held).unwrap();
    assert_eq!(key.0.get(), 1);
    assert_eq!(text, "é☃".repeat(25));
    assert_eq!(held.bytes(), 7 + text.capacity() as u64);
    assert_eq!(limits.read.used(), before + held.bytes());
    drop(text);
    drop(held);
    assert_eq!(limits.read.used(), before);
}

#[test]
fn c29_render_fits_a_large_literal_in_tight_headroom() {
    let limits = Limits::of(&QueryOptions {
        max_memory_bytes: Some(4 << 20),
        ..Default::default()
    })
    .unwrap();
    let read = &limits.read;
    let _other = read.reserve(read.available_bytes() - (768 << 10)).unwrap();
    let before = read.used();
    let mut held = read.reserve(0).unwrap();
    let term = Term::Literal(oxrdf::Literal::new_simple_literal("x".repeat(512 << 10)));
    let text = render(&term, read, &mut held).unwrap();
    assert_eq!(text, term.to_string());
    assert_eq!(held.bytes(), (512 << 10) + 2);
    assert_eq!(read.used(), before + text.capacity() as u64);
    drop(text);
    drop(held);
    assert_eq!(read.used(), before);
}

#[test]
fn c29_render_two_large_literals_releases_excess_capacity() {
    for headroom in [1_408 << 10, 1_664 << 10] {
        let limits = Limits::of(&QueryOptions {
            max_memory_bytes: Some(4 << 20),
            ..Default::default()
        })
        .unwrap();
        let read = &limits.read;
        let _other = read.reserve(read.available_bytes() - headroom).unwrap();
        let before = read.used();
        let mut held = read.reserve(0).unwrap();
        let first = Term::Literal(oxrdf::Literal::new_simple_literal("a".repeat(512 << 10)));
        let second = Term::Literal(oxrdf::Literal::new_simple_literal("b".repeat(768 << 10)));
        let first_text = render(&first, read, &mut held).unwrap();
        let second_text = render(&second, read, &mut held).unwrap();
        assert_eq!(first_text, first.to_string());
        assert_eq!(second_text, second.to_string());
        assert_eq!(held.bytes(), ((512 << 10) + 2) + ((768 << 10) + 2));
        assert_eq!(
            read.used(),
            before + first_text.capacity() as u64 + second_text.capacity() as u64
        );
        drop(second_text);
        drop(first_text);
        drop(held);
        assert_eq!(read.used(), before);
    }
}
