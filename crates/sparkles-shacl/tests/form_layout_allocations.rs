//! Admission of layout copies and component expansion during shape parsing.

use oxrdf::NamedNode;
use sparkles_core::io::RdfFormat;
use sparkles_shacl::Shapes;
use sparkles_shacl::form::{form_layout, form_layout_with};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

thread_local! {
    static TRACK: Cell<bool> = const { Cell::new(false) };
    static LARGE_BYTES: Cell<usize> = const { Cell::new(0) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}
static OUTSIDE_LARGEST: AtomicUsize = AtomicUsize::new(0);
static WINDOW: std::sync::Mutex<()> = std::sync::Mutex::new(());
static MEASURING: AtomicBool = AtomicBool::new(false);

struct Allocator;
#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

fn allocation(bytes: usize) {
    if TRACK.try_with(Cell::get).unwrap_or(false) {
        if bytes >= 32 * 1024 {
            let _ = LARGE_BYTES.try_with(|total| total.set(total.get().saturating_add(bytes)));
        }
        let _ = LARGEST.try_with(|largest| largest.set(largest.get().max(bytes)));
    } else if MEASURING.load(Ordering::Acquire) {
        OUTSIDE_LARGEST.fetch_max(bytes, Ordering::Relaxed);
    }
}

// SAFETY: delegates every operation to `System` with the caller's exact layout and pointer,
// updating only `const`-initialized TLS `Cell`s and atomics without re-entering allocation.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc` layout preconditions.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            allocation(layout.size());
        }
        pointer
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds `GlobalAlloc::alloc_zeroed` layout preconditions.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            allocation(layout.size());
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
            allocation(bytes);
        }
        pointer
    }
}

fn measured<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
    LARGE_BYTES.set(0);
    LARGEST.set(0);
    OUTSIDE_LARGEST.store(0, Ordering::Relaxed);
    TRACK.set(true);
    MEASURING.store(true, Ordering::Release);
    let value = run();
    MEASURING.store(false, Ordering::Release);
    TRACK.set(false);
    (
        value,
        LARGEST.get(),
        OUTSIDE_LARGEST.load(Ordering::Relaxed),
    )
}

fn assert_copy_is_admitted(text: &str) {
    let bytes = 1024 * 1024;
    let shapes = Shapes::parse(text, RdfFormat::Turtle, None).unwrap();
    let root = shapes
        .shape_id(&NamedNode::new("http://ex.org/S").unwrap().into())
        .unwrap();
    let (ordinary, old_largest, old_outside) = measured(|| form_layout(&shapes, &[root]));
    assert_eq!(ordinary.fields.len(), 1);
    assert!(
        old_largest >= bytes,
        "ordinary witness did not copy its label"
    );
    drop(ordinary);

    let (_, _, other_thread) = measured(|| {
        std::thread::spawn(|| std::hint::black_box(vec![0_u8; 32 * 1024]))
            .join()
            .unwrap()
    });
    assert!(other_thread >= 32 * 1024);
    // Preparation on the caller outside a measured window is not another thread.
    std::hint::black_box(vec![0_u8; 64 * 1024]);
    assert_eq!(OUTSIDE_LARGEST.load(Ordering::Relaxed), other_thread);

    let mut work = 0;
    let (limited, largest, outside) = measured(|| {
        form_layout_with(&shapes, &[root], &mut || {
            work += 1;
            anyhow::ensure!(work <= 20, "layout allowance exhausted");
            Ok(())
        })
    });
    assert!(
        largest < 16 * 1024,
        "refused producer allocated {largest} bytes under a 20-unit allowance"
    );
    let error = match limited {
        Err(error) => error,
        Ok(_) => panic!("an unadmitted producer returned a layout"),
    };
    assert_eq!(error.to_string(), "layout allowance exhausted");
    eprintln!(
        "layout allocation: ordinary_largest={old_largest}, refused_largest={largest}, ordinary_outside_thread_largest={old_outside}, refused_outside_thread_largest={outside}"
    );
}

#[test]
fn large_labels_and_custom_components_are_admitted_before_copy() {
    let _window = WINDOW.lock().unwrap();
    let large = "x".repeat(1024 * 1024);
    assert_copy_is_admitted(&format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         <http://ex.org/S> sh:property [ sh:path <http://ex.org/p> ; sh:name \"{large}\" ] ."
    ));
    assert_copy_is_admitted(&format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         @prefix ex: <http://ex.org/> .\n\
         <http://ex.org/{large}> a sh:ConstraintComponent ;\n\
           sh:parameter [ sh:path ex:flag ] ;\n\
           sh:validator [ a sh:SPARQLAskValidator ; sh:ask \"ASK {{ FILTER(true) }}\" ] .\n\
         ex:S sh:property [ sh:path ex:p ; ex:flag true ] ."
    ));
}

#[test]
fn component_expansion_is_admitted_before_the_parameter_product_is_allocated() {
    let _window = WINDOW.lock().unwrap();
    let values = (0..20).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    let text = format!(
        r#"
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix ex: <http://ex.org/> .
        ex:Component a sh:ConstraintComponent ;
            sh:parameter [ sh:path ex:first ], [ sh:path ex:second ], [ sh:path ex:third ] ;
            sh:validator [ a sh:SPARQLAskValidator ; sh:ask "ASK {{ FILTER(true) }}" ] .
        ex:S a sh:NodeShape ; sh:targetNode ex:a ;
            ex:first {values} ; ex:second {values} ; ex:third {values} .
    "#
    );
    let graph = Shapes::read_graph(&text, RdfFormat::Turtle, None).unwrap();
    let left = Cell::new(64 * 1024_u64);
    let (result, largest, _) =
        measured(|| {
            Shapes::from_form_source(&graph, None, None, &|bytes| {
                left.set(left.get().checked_sub(bytes).ok_or_else(|| {
                    sparkles_core::Error::invalid("component allowance exhausted")
                })?);
                Ok(())
            })
        });
    assert!(
        largest < 128 * 1024,
        "component expansion allocated {largest} bytes"
    );
    let err = result.expect_err("20 cubed instances must exceed 64 KiB");
    assert!(
        format!("{err:#}").contains("component allowance exhausted"),
        "{err:#}"
    );
}

/// Count large allocations cumulatively. Each individual copy can fit while
/// the collection of copies made for one small source exceeds the allowance.
fn validator_allocations(source: &str, allowance: u64) -> (anyhow::Result<Shapes>, usize) {
    let _window = WINDOW.lock().unwrap();
    let graph = Shapes::read_graph(source, RdfFormat::Turtle, None).unwrap();
    let left = Cell::new(allowance);
    let (result, _, _) =
        measured(|| {
            Shapes::from_form_source(&graph, None, None, &|bytes| {
                left.set(left.get().checked_sub(bytes).ok_or_else(|| {
                    sparkles_core::Error::invalid("validator allowance exhausted")
                })?);
                Ok(())
            })
        });
    (result, LARGE_BYTES.get())
}

#[test]
fn validator_declarations_charge_each_reference_before_copying() {
    let large = "x".repeat(64 * 1024);
    let components: String = (0..24)
        .map(|i| {
            format!("ex:C{i} a sh:ConstraintComponent ; sh:parameter ex:P ; sh:validator ex:V .\n")
        })
        .collect();
    for payload in [
        format!(r#"sh:ask "ASK {{ FILTER(true) }} #{large}""#),
        format!(r#"sh:ask "ASK {{}}" ; sh:message "{large}""#),
        format!(
            r#"sh:ask "ASK {{}}" ; sh:prefixes [ sh:declare [ sh:prefix "v" ; sh:namespace "urn:{large}:" ] ]"#
        ),
    ] {
        let source = format!(
            r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix ex: <http://ex.org/> .
            ex:P sh:path ex:flag .
            ex:V a sh:SPARQLAskValidator ; {payload} .
            {components}
        "#
        );
        // No shape uses the components. Admission must happen at declaration
        // time, before even the first copy when it cannot fit.
        for allowance in [32 * 1024, 256 * 1024] {
            let (result, bytes) = validator_allocations(&source, allowance);
            assert!(
                bytes <= allowance as usize,
                "validator copies allocated {bytes} bytes for {allowance}"
            );
            let err = result.expect_err("repeated validator copies must exhaust the allowance");
            assert!(
                format!("{err:#}").contains("validator allowance exhausted"),
                "{err:#}"
            );
        }
    }
}

#[test]
fn validator_resolved_iris_are_bounded_before_expansion() {
    let namespace = "x".repeat(32 * 1024);
    // Leave enough room in the plan estimate for one resolved IRI. A
    // per-IRI length check alone cannot stop the cumulative expansion.
    let padding = " ".repeat(8 * 1024);
    let patterns: String = (0..96).map(|i| format!("$this v:p{i} ?o . ")).collect();
    let source = format!(
        r#"
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix ex: <http://ex.org/> .
        ex:C a sh:ConstraintComponent ; sh:parameter [ sh:path ex:flag ] ;
            sh:validator [ a sh:SPARQLAskValidator ;
                sh:prefixes [ sh:declare [ sh:prefix "v" ; sh:namespace "urn:{namespace}:" ] ] ;
                sh:ask "ASK {{ {padding} {patterns} }}" ] .
        ex:S a sh:NodeShape ; sh:targetNode ex:a ; ex:flag true .
    "#
    );
    let single = source.replace(&patterns, "$this v:p0 ?o .");
    validator_allocations(&single, 512 * 1024).0.unwrap();
    let (result, bytes) = validator_allocations(&source, 512 * 1024);
    assert!(bytes < 512 * 1024, "IRI expansions allocated {bytes} bytes");
    let err = result.expect_err("repeated namespace expansion must be bounded");
    assert!(
        format!("{err:#}").contains("maximum resolved IRI size"),
        "{err:#}"
    );
}
