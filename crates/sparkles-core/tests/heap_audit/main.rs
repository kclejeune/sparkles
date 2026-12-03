//! Consolidated heap-audit integration test harness sharing `common::heap::Counting`.

#[path = "../common/mod.rs"]
mod common;

#[global_allocator]
static A: common::heap::Counting = common::heap::Counting;

mod cursor_alloc_audit;
mod cursor_memory_audit;
