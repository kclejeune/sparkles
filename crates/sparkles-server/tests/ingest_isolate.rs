//! Child-process isolation tests that spawn the real `sparkles` binary.
#![cfg(all(unix, feature = "mcp", feature = "office"))]

use sparkles_mcp::ingest::isolate::binary_tests;
use std::path::PathBuf;

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparkles"))
}

#[test]
fn the_child_runs_under_its_limits() {
    binary_tests::the_child_runs_under_its_limits(&binary());
}

#[test]
fn the_child_gets_no_secrets_from_the_environment() {
    binary_tests::the_child_gets_no_secrets_from_the_environment(&binary());
}

#[test]
fn the_child_bounds_what_its_threads_reserve() {
    binary_tests::the_child_bounds_what_its_threads_reserve(&binary());
}

#[cfg(feature = "pdf")]
#[test]
fn a_pdf_converts_in_a_child_on_a_host_with_many_cores() {
    binary_tests::a_pdf_converts_in_a_child_on_a_host_with_many_cores(&binary());
}

#[test]
fn the_probe_checks_the_child() {
    binary_tests::the_probe_checks_the_child(binary(), &sparkles_office::fixtures::docx());
}

#[test]
fn the_binary_converts_in_a_child() {
    binary_tests::the_binary_converts_in_a_child(binary(), &sparkles_office::fixtures::docx());
}

#[cfg(feature = "pdf")]
#[test]
fn the_binary_converts_pdfs_and_sheets_in_a_child() {
    binary_tests::the_binary_converts_pdfs_and_sheets_in_a_child(
        binary(),
        &sparkles_office::fixtures::xlsx(),
    );
}

#[test]
#[ignore = "a measurement, run by hand"]
fn overhead() {
    let exe = std::env::var_os("SPARKLES_CHILD_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(binary);
    binary_tests::overhead(exe, &sparkles_office::fixtures::docx());
}
