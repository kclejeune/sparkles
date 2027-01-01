//! Working sets for the successive phases of a bulk build. These limits cover
//! builder buffers. They cannot limit other users of the process or the page cache.

use super::{BuildOptions, MIN_PLAN_BYTES};
use crate::error::{Budget, BudgetKind, Error, Result};
#[cfg(unix)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(unix)]
use std::path::{Component, Path, PathBuf};

pub(super) const MIB: usize = 1 << 20;
const BASE_BYTES: usize = 2816 * MIB;
const SMALL_HOST_CAP: u64 = 2560 << 20;
const AUTO_MAX_BYTES: u64 = 16 << 30;

pub(crate) fn exceeded(limit: usize, requested: usize) -> Error {
    Error::BudgetExceeded(Budget {
        kind: BudgetKind::Memory,
        limit: limit as u64,
        requested: requested as u64,
    })
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BuildPlan {
    pub bytes: usize,
    pub entries: usize,
    pub key_bytes: usize,
    pub batch_quads: usize,
    pub batch_key_bytes: usize,
    pub sort_mem_quads: usize,
    pub hot_key_bytes: usize,
    pub workers: usize,
    pub sort_workers: usize,
    pub flush_group: usize,
    pub remappers: usize,
    pub fan_in: usize,
    pub orders: usize,
}

impl BuildPlan {
    pub fn new(opts: &mut BuildOptions) -> Result<Self> {
        Self::for_capacity(opts, capacity())
    }

    pub fn for_capacity(opts: &mut BuildOptions, capacity: Option<u64>) -> Result<Self> {
        let bytes = if let Some(budget) = opts.memory_budget {
            usize::try_from(budget).unwrap_or(usize::MAX)
        } else if let Some(cap) = capacity {
            if cap <= SMALL_HOST_CAP {
                // Leave 3/16 of physical or cgroup capacity alone. Allow another
                // 512 MiB for stacks, libraries and allocator retention on small hosts,
                // capping smoothly at 1280 MiB so the transition into 50% of capacity
                // above 2.5 GiB stays monotonic.
                let target = cap * 13 / 16;
                let small = (target - (target / 4).min(512 << 20)).min(SMALL_HOST_CAP / 2);
                small as usize
            } else {
                // On hosts above 2.5 GiB (including 4–5.5 GiB hosts), stay within 50% of
                // physical/cgroup RAM, capped at 16 GiB automatically (explicit
                // `memory_budget` can override).
                let scaled = (cap / 2).min(AUTO_MAX_BYTES);
                usize::try_from(scaled).unwrap_or(usize::MAX)
            }
        } else {
            BASE_BYTES
        };
        Self::for_bytes(opts, bytes)
    }

    pub(super) fn for_bytes(opts: &mut BuildOptions, bytes: usize) -> Result<Self> {
        if bytes < MIN_PLAN_BYTES as usize {
            return Err(exceeded(bytes, MIN_PLAN_BYTES as usize));
        }
        // A full slot has 16 MiB of quads, 8 wide, 32 key bytes, 8 offsets,
        // 10 hash table, 8 rank/order and 8 hot pairs. Leave growth room,
        // plus 24 MiB of flush scratch. Scale down a lone slot on small hosts.
        // Keep parser slots and vocabulary sampling unchanged. Once parsing
        // and vocabulary merge release their buffers the sort pool can use
        // the entire CPU grant, still limited by the per-worker allowance.
        let sort_workers = opts
            .worker_limit(false)
            .min(rayon::max_num_threads())
            .min((bytes / (235 * MIB)).max(1));
        let workers = sort_workers.min(12);
        let share = |mib: usize| bytes / (BASE_BYTES / MIB) * mib;
        let remappers = (bytes / (224 * MIB)).clamp(1, 12);
        // Budget at most half the plan for parser slots at 120 bytes per
        // entry. Concurrent remappers also need one u64 per local rank,
        // with 32 shares left for read tiles. Round down so arena growth
        // cannot round a slot up past its allowance. Keep room for at least
        // two maximum-width cursors and their output even with one parser.
        let affordable = (bytes / workers / 256)
            .min(share(160) / remappers / 8)
            .min(share(1280) / 32 / 32)
            .min(1 << 24);
        let entries = match bytes / MIB {
            ..224 => 1 << 18,
            224..448 => 1 << 19,
            _ => 1 << affordable.max(1 << 20).ilog2(),
        };
        let key_bytes = entries * 32;
        let max_sort_quads = (share(1792) / 32).max(1);
        let flush_group = (bytes / (112 * MIB) / workers).clamp(1, 4);
        // Reserve the parse working set: worker slots (entries * 120 + flush scratch),
        // LabelScope (512), metadata lease (128), line streams (128), and change tap.
        // Account for HotKeys and its actual Bloom filter allocation before distributing
        // spare bytes to 2x batch_quads and expanded HotKeys (up to share(512)).
        let non_hot = workers * (entries * 120 + flush_group * 8 * MIB)
            + share(512 + 128 + 128)
            + share(128).min(128 * MIB);
        let base_hot = share(256);
        let base_hot_total = base_hot.saturating_add(super::hotkeys::bloom_bytes(base_hot));
        let spare = bytes.saturating_sub(non_hot.saturating_add(base_hot_total));
        let extra_quad_bytes = workers.saturating_mul(entries).saturating_mul(16);
        let (max_batch_quads, hot_budget_limit) = if entries >= 1 << 20 && extra_quad_bytes <= spare
        {
            (
                entries.saturating_mul(2).min(max_sort_quads),
                bytes.saturating_sub(non_hot.saturating_add(extra_quad_bytes)),
            )
        } else {
            (entries.min(max_sort_quads), bytes.saturating_sub(non_hot))
        };
        let cap = share(512);
        let mut max_hot_bytes = if hot_budget_limit >= 5 * super::hotkeys::SEEN_BYTES {
            hot_budget_limit.saturating_sub(super::hotkeys::SEEN_BYTES)
        } else {
            hot_budget_limit / 5 * 4
        }
        .min(cap);
        if max_hot_bytes > 0
            && max_hot_bytes.saturating_add(super::hotkeys::bloom_bytes(max_hot_bytes))
                > hot_budget_limit
        {
            max_hot_bytes =
                hot_budget_limit.saturating_sub(super::hotkeys::bloom_bytes(max_hot_bytes));
            if max_hot_bytes > 0
                && max_hot_bytes.saturating_add(super::hotkeys::bloom_bytes(max_hot_bytes))
                    > hot_budget_limit
            {
                max_hot_bytes = 0;
            }
        }
        #[cfg(test)]
        let sort_mem_quads = opts
            .sort_mem_quads
            .unwrap_or(max_sort_quads)
            .clamp(1, max_sort_quads);
        #[cfg(not(test))]
        let sort_mem_quads = max_sort_quads;
        #[cfg(test)]
        let batch_quads = opts
            .batch_quads
            .unwrap_or(max_batch_quads)
            .clamp(1, max_batch_quads.min(sort_mem_quads));
        #[cfg(not(test))]
        let batch_quads = max_batch_quads.min(sort_mem_quads).max(1);
        #[cfg(test)]
        let batch_key_bytes = opts.batch_key_bytes.unwrap_or(key_bytes).min(key_bytes);
        #[cfg(not(test))]
        let batch_key_bytes = key_bytes;
        #[cfg(test)]
        let hot_key_bytes = opts
            .hot_key_bytes
            .unwrap_or(max_hot_bytes)
            .min(max_hot_bytes);
        #[cfg(not(test))]
        let hot_key_bytes = max_hot_bytes;
        let plan = Self {
            bytes,
            entries,
            key_bytes,
            batch_quads,
            batch_key_bytes,
            sort_mem_quads,
            hot_key_bytes,
            workers,
            flush_group,
            sort_workers,
            // Maps need eight bytes per rank and a pair of 64 KiB tiles.
            // Bound concurrent block encoders by the same worker allowance.
            remappers: sort_workers.min((share(192) / (entries * 8 + 2 * 65536)).max(1)),
            fan_in: (bytes / (176 * MIB)).clamp(2, super::ranges::MAX_RUNS),
            orders: (bytes / (640 * MIB)).clamp(1, workers.min(4)),
        };
        opts.threads = workers;
        Ok(plan)
    }

    /// Restart samples share the metadata lease with batch descriptors.
    /// Leave at least half for descriptors, even on the smallest plan.
    pub(super) fn sample_budget(self) -> u64 {
        self.share(32).clamp(2 * MIB, 64 * MIB) as u64
    }

    /// Space for resident orders after remapping releases the hot keys
    /// and maps. POS gets 384 shares and each other regrouper gets 192.
    /// Keep 160 MiB per active order for queues, block and spill buffers.
    pub(super) fn parallel_sort_bytes(
        self,
        orders: usize,
        patterns: usize,
        metadata: usize,
    ) -> usize {
        if !(2..=3).contains(&orders) || self.orders < orders || self.workers < orders * 3 {
            return 0;
        }
        self.bytes
            .saturating_sub(self.share(512 + 384 + (orders - 1) * 192))
            .saturating_sub(orders * 160 * MIB)
            .saturating_sub(patterns.min(self.share(1024)))
            .saturating_sub(self.change_tap_bytes())
            .saturating_sub(crate::format6::LIMIT as usize)
            .saturating_sub(metadata)
    }

    /// Each final merge may reuse the unused resident-order allowance.
    /// Keep the full writer, regroup and queue reserves even for orders
    /// with no derived permutation. One reader needs an inline decoder,
    /// three queued/active blocks and its share of the merged window.
    pub(super) fn range_merge(&self, runs: usize, orders: usize, patterns: usize) -> bool {
        // Narrow merges already decode each run on its own thread.
        // Partition only wider merges, whose serial cursor would have to
        // both decode all blocks and play the tournament.
        if runs <= super::runs::MAX_READERS || self.sort_workers < 2 * orders || orders < 2 {
            return false;
        }
        let room = self
            .bytes
            .saturating_sub(self.share(512 + 128 + 384 + 2 * 192))
            .saturating_sub(patterns.min(self.share(1024)))
            .saturating_sub(self.change_tap_bytes())
            .saturating_sub(crate::format6::LIMIT as usize)
            .saturating_sub(orders * 160 * MIB);
        room / orders / (7 * MIB) >= runs
    }

    /// Captured source keys can outlive parsing through generation publication.
    pub fn change_tap_bytes(self) -> usize {
        self.share(128).min(128 * MIB)
    }

    /// What the working set of the parse leaves of the plan: the slots of the workers, the
    /// labels, the metadata, the line streams, the change tap and the hot keys.
    pub(super) fn parse_spare(self) -> usize {
        let wide_batches = self.batch_quads.saturating_sub(self.entries) * 16;
        let slot = self.entries * 120 + wide_batches + self.flush_group * 8 * MIB;
        let hot = self.hot_key_bytes + super::hotkeys::bloom_bytes(self.hot_key_bytes);
        self.bytes
            .saturating_sub(self.workers * slot)
            .saturating_sub(self.share(512 + 128 + 128) + self.change_tap_bytes())
            .saturating_sub(hot)
    }

    /// Phase allocation in proportion to a 2816 MiB build.
    pub fn share(self, mib: usize) -> usize {
        self.bytes / (BASE_BYTES / MIB) * mib
    }
}

/// Physical memory limited by the tightest visible v1 or v2 ancestor.
pub fn capacity() -> Option<u64> {
    detect(false)
}

/// Server sizing also discounts the working set of each constrained ancestor.
/// Bulk builds keep their capacity-based plan, independent of transient usage.
pub fn headroom() -> Option<u64> {
    detect(true)
}

// Non-Unix hosts have neither procfs cgroup paths nor the macOS sysctl.
// Use the existing fallback plan when capacity is unknown.
#[cfg(not(unix))]
fn detect(_: bool) -> Option<u64> {
    None
}

#[cfg(unix)]
fn detect(account_usage: bool) -> Option<u64> {
    #[cfg(target_os = "macos")]
    let physical = {
        let mut bytes = 0u64;
        let mut len = size_of::<u64>();
        // SAFETY: the name is NUL-terminated, the output points to a writable
        // u64 of the supplied size, and the null input requests a read only.
        let rc = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut bytes).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0 && len == size_of::<u64>() && bytes > 0).then_some(bytes)
    };
    #[cfg(not(target_os = "macos"))]
    let physical = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
        s.lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    });
    detect_with(physical, account_usage, |path| std::fs::read(path).ok())
}

#[cfg(unix)]
fn detect_with(
    physical: Option<u64>,
    account_usage: bool,
    read: impl Fn(&Path) -> Option<Vec<u8>>,
) -> Option<u64> {
    let limit = read(Path::new("/proc/self/cgroup")).and_then(|cg| {
        cgroup_bound(
            &cg,
            read(Path::new("/proc/self/mountinfo")).as_deref(),
            account_usage,
            |p| String::from_utf8(read(p)?).ok(),
        )
    });
    physical.into_iter().chain(limit).min()
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn macos_reports_physical_capacity() {
    assert!(capacity().is_some_and(|bytes| bytes > 0));
}

#[cfg(unix)]
fn mount_path(bytes: &[u8]) -> PathBuf {
    let mut path = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&b, tail)) = rest.split_first() {
        if b == b'\\'
            && let [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', more @ ..] = tail
        {
            path.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            rest = more;
        } else {
            path.push(b);
            rest = tail;
        }
    }
    OsString::from_vec(path).into()
}

#[cfg(unix)]
fn has_memory(controllers: &[u8]) -> bool {
    controllers.split(|&b| b == b',').any(|c| c == b"memory")
}

// Resolve mount roots before walking ancestors. A namespace can expose an
// ancestor as /.. without exposing the intermediate path to the process.
#[cfg(unix)]
fn cgroup_bound(
    cg: &[u8],
    mounts: Option<&[u8]>,
    account_usage: bool,
    read: impl Fn(&Path) -> Option<String>,
) -> Option<u64> {
    let mut unified = None;
    let mut legacy = None;
    for line in cg.split(|&b| b == b'\n') {
        let mut fields = line.splitn(3, |&b| b == b':');
        let (Some(id), Some(controllers), Some(name)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let group = Path::new(OsStr::from_bytes(name));
        if !group.is_absolute() || group.components().any(|c| c == Component::ParentDir) {
            continue;
        }
        if id == b"0" && controllers.is_empty() {
            unified = Some(group);
        } else if has_memory(controllers) {
            legacy = Some(group);
        }
    }
    let mut limit = None;
    for line in mounts
        .unwrap_or(
            b"0 0 0 / /sys/fs/cgroup rw - cgroup2 none rw\n\
                     0 0 0 / /sys/fs/cgroup/memory rw - cgroup none rw,memory",
        )
        .split(|&b| b == b'\n')
    {
        let Some(sep) = memchr::memmem::find(line, b" - ") else {
            continue;
        };
        let mut fs = line[sep + 3..].split(|&b| b == b' ');
        let (group, v2) = match (fs.next(), unified, legacy) {
            (Some(b"cgroup2"), Some(group), _) => (group, true),
            (Some(b"cgroup"), _, Some(group)) if fs.nth(1).is_some_and(has_memory) => {
                (group, false)
            }
            _ => continue,
        };
        let mut fields = line[..sep].split(|&b| b == b' ').skip(3);
        let (Some(root), Some(mount)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (root, mount) = (mount_path(root), mount_path(mount));
        let suffix = match group.strip_prefix(&root) {
            Ok(s) => s,
            _ if root.starts_with("/..")
                && root.components().skip(1).all(|c| c == Component::ParentDir) =>
            {
                Path::new("")
            }
            _ => continue,
        };
        for ancestor in suffix.ancestors() {
            let base = mount.join(ancestor);
            let number = |file: &str| read(&base.join(file))?.trim().parse::<u64>().ok();
            let stats = if v2 {
                None
            } else {
                read(&base.join("memory.stat"))
            };
            let bounds = if v2 {
                [number("memory.max"), number("memory.high")]
            } else {
                // A v1 mount may hide a tighter ancestor above its root.
                [
                    number("memory.limit_in_bytes"),
                    stat(stats.as_deref(), "hierarchical_memory_limit"),
                ]
            };
            // The unlimited v1 value is LONG_MAX rounded down to a page.
            let Some(mut bound) = bounds
                .into_iter()
                .flatten()
                .filter(|&n| n < (1 << 63) - 65536)
                .min()
            else {
                continue;
            };
            if account_usage
                && let Some(usage) = number(if v2 {
                    "memory.current"
                } else {
                    "memory.usage_in_bytes"
                })
            {
                // Usage includes descendants. On v1 prefer the corresponding
                // hierarchical count and fall back to local reclaimable pages.
                let inactive = if v2 {
                    stat(read(&base.join("memory.stat")).as_deref(), "inactive_file")
                } else {
                    stat(stats.as_deref(), "total_inactive_file")
                        .or_else(|| stat(stats.as_deref(), "inactive_file"))
                };
                bound = bound.saturating_sub(usage.saturating_sub(inactive.unwrap_or(0)));
            }
            limit = Some(limit.map_or(bound, |old: u64| old.min(bound)));
        }
    }
    limit
}

#[cfg(unix)]
fn stat(stats: Option<&str>, name: &str) -> Option<u64> {
    stats?.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        if fields.next()? == name {
            fields.next()?.parse().ok()
        } else {
            None
        }
    })
}

/// Credit shared by independently growing buffers in one phase. A lease
/// travels with a queued result until its consumer releases the allocation.
pub(super) fn pool(bytes: usize) -> sparkles_budget::ParentHandle {
    use sparkles_budget::{MemoryDomain, ParentRefused, Scope};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let limit = bytes as u64;
    let used = Arc::new(AtomicU64::new(0));
    let release = used.clone();
    MemoryDomain::new().parent(
        move |n| {
            used.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                v.checked_add(n).filter(|&v| v <= limit)
            })
            .map(|_| ())
            .map_err(|v| ParentRefused::Limit {
                limit,
                requested: v.saturating_add(n),
                scope: Scope::Work,
            })
        },
        move |n| {
            release.fetch_sub(n, Ordering::Relaxed);
        },
    )
}

pub(super) fn refused(e: sparkles_budget::ParentRefused) -> Error {
    match e {
        sparkles_budget::ParentRefused::Limit {
            limit, requested, ..
        } => Error::BudgetExceeded(Budget {
            kind: BudgetKind::Memory,
            limit,
            requested,
        }),
        _ => Error::Corrupt(format!("builder memory accounting: {e}")),
    }
}

#[cfg(all(test, unix))]
mod cgroup_tests {
    use super::*;

    fn cgroup_limit(
        cg: &[u8],
        mounts: Option<&[u8]>,
        read: impl Fn(&Path) -> Option<String>,
    ) -> Option<u64> {
        cgroup_bound(cg, mounts, false, read)
    }

    #[test]
    fn v2_headroom_uses_each_ancestors_own_working_set() {
        let read = |path: &Path| {
            Some(
                match path.to_str()? {
                    "/proc/self/cgroup" => "0::/tenant x/job\n",
                    "/proc/self/mountinfo" => {
                        "malformed\n1 2 3 /tenant\\040x /cg\\040v2 rw shared:1 - cgroup2 none rw\n"
                    }
                    "/cg v2/job/memory.max" => "512",
                    "/cg v2/job/memory.current" => "100",
                    "/cg v2/memory.max" => "max",
                    "/cg v2/memory.high" => "900",
                    "/cg v2/memory.current" => "850",
                    "/cg v2/memory.stat" => {
                        "active_file 800\ntotal_inactive_file 666\ninactive_file 150\n"
                    }
                    _ => return None,
                }
                .as_bytes()
                .to_vec(),
            )
        };
        assert_eq!(detect_with(Some(4096), false, read), Some(512));
        assert_eq!(detect_with(Some(4096), true, read), Some(200));
        assert_eq!(detect_with(Some(128), true, read), Some(128));
    }

    #[test]
    fn v1_headroom_uses_hierarchical_limit_and_total_inactive_file() {
        for (stats, usage, expected) in [
            ("inactive_file 10\ntotal_inactive_file 60", "80", 80),
            ("inactive_file 10", "80", 30),
            ("inactive_file bad", "80", 20),
            ("inactive_file 120", "90", 100),
            ("", "110", 0),
            ("", "missing", 100),
        ] {
            let room = cgroup_bound(
                b"4:memory,cpu:/pod/x",
                Some(b"1 2 3 /pod /m rw - cgroup none rw,memory,cpu"),
                true,
                |path| match path.to_str()? {
                    "/m/x/memory.limit_in_bytes" => Some("9223372036854771712".into()),
                    "/m/x/memory.usage_in_bytes" => Some(usage.into()),
                    "/m/x/memory.stat" => Some(format!("hierarchical_memory_limit 100\n{stats}")),
                    _ => None,
                },
            );
            assert_eq!(room, Some(expected), "{stats}");
        }
    }

    #[test]
    fn absent_or_unlimited_controllers_leave_host_capacity_intact() {
        for limit in [
            None,
            Some("max"),
            Some("invalid"),
            Some("-1"),
            Some("9223372036854771712"),
        ] {
            let read = |path: &Path| {
                Some(
                    match path.to_str()? {
                        "/proc/self/cgroup" => "0::/x\n1:memory:/x",
                        "/sys/fs/cgroup/x/memory.max"
                        | "/sys/fs/cgroup/memory/x/memory.limit_in_bytes" => limit?,
                        _ => return None,
                    }
                    .as_bytes()
                    .to_vec(),
                )
            };
            assert_eq!(detect_with(Some(100), true, read), Some(100));
            assert_eq!(detect_with(None, true, read), None);
        }
        assert_eq!(detect_with(Some(100), true, |_| None), Some(100));
    }

    #[test]
    fn process_capacity_keeps_raw_names_and_does_not_follow_a_sibling_mount() {
        let mounts = b"1 2 3 /tenant\\040 /cg rw - cgroup2 none rw\n2 2 3 /../other /wrong rw - cgroup2 none rw";
        let limit = cgroup_limit(b"0::/tenant /child\r\n", Some(mounts), |path| {
            match path.as_os_str().as_bytes() {
                b"/cg/child\r/memory.max" => Some("67108864".into()),
                b"/cg/memory.high" => Some("134217728".into()),
                p if p.starts_with(b"/wrong") => panic!("unrelated mount"),
                _ => None,
            }
        });
        assert_eq!(limit, Some(64 << 20));
        assert_eq!(
            cgroup_limit(b"0::/tenant /child\r\n", Some(mounts), |_| None),
            None
        );
    }

    #[test]
    fn visible_ancestors_and_pressure_bound_the_plan() {
        let mounts = b"1 2 0:4 /pod /sys/a\\040b rw - cgroup2 none rw\n";
        let limit = cgroup_limit(b"0::/pod/child/\xff \n", Some(mounts), |p| {
            match p.as_os_str().as_bytes() {
                b"/sys/a b/child/\xff /memory.max" => Some((10u64 << 30).to_string()),
                b"/sys/a b/child/memory.high" => Some((1u64 << 30).to_string()),
                b"/sys/a b/memory.max" => Some((2u64 << 30).to_string()),
                _ => None,
            }
        });
        assert_eq!(limit, Some(1 << 30));
        assert_eq!(cgroup_limit(b"0::/other", Some(mounts), |_| panic!()), None);
        assert_eq!(
            cgroup_limit(b"0::/pod/../sibling", Some(mounts), |_| panic!()),
            None
        );
        assert_eq!(
            cgroup_limit(
                b"0::/app",
                Some(b"1 2 3 /.. /cg rw - cgroup2 none rw"),
                |p| { (p == Path::new("/cg/memory.max")).then(|| "42".into()) }
            ),
            Some(42)
        );
        assert_eq!(
            cgroup_limit(b"0::/foo", None, |p| {
                (p == Path::new("/sys/fs/cgroup/memory.max")).then(|| "10".into())
            }),
            Some(10)
        );
    }

    #[test]
    fn legacy_memory_controller_and_hybrid_mounts_obey_the_tightest_ancestor() {
        let cg = b"2:cpu:/ignored\n4:cpuacct,memory:/pod/a/b\n0::/unified\n";
        let mounts = b"1 2 3 /pod /legacy rw - cgroup cgroup rw,cpuacct,memory\n\
                       2 2 3 / /cpu rw - cgroup memory rw,cpu\n\
                       3 2 3 / /unified rw - cgroup2 none rw\n";
        let limit = cgroup_limit(cg, Some(mounts), |p| match p.to_str().unwrap() {
            "/legacy/a/b/memory.limit_in_bytes" => Some((8u64 << 30).to_string()),
            "/legacy/a/memory.limit_in_bytes" => Some((2u64 << 30).to_string()),
            "/legacy/memory.limit_in_bytes" => Some((4u64 << 30).to_string()),
            "/unified/unified/memory.high" => Some((3u64 << 30).to_string()),
            p if p.starts_with("/cpu/") => panic!("unrelated controller"),
            _ => None,
        });
        assert_eq!(limit, Some(2 << 30));
    }

    #[test]
    fn legacy_hierarchy_above_mount_root_and_unlimited_values() {
        let cg = b"7:memory:/pod/worker\n0::/worker";
        let mounts = b"1 2 3 /pod /mem rw - cgroup none rw,memory\n\
                       2 2 3 / /cg rw - cgroup2 none rw";
        for (hierarchy, expected) in [
            ("9223372036854771712", None),
            ("18446744073709551615", None),
            ("536870912", Some(512 << 20)),
        ] {
            assert_eq!(
                cgroup_limit(cg, Some(mounts), |p| match p.to_str()? {
                    "/mem/worker/memory.limit_in_bytes" => Some("9223372036854771712\n".into()),
                    "/mem/worker/memory.stat" => Some(format!(
                        "cache 42\nhierarchical_memsw_limit 1\nhierarchical_memory_limit {hierarchy}\n"
                    )),
                    "/mem/memory.limit_in_bytes" => Some("-1".into()),
                    "/cg/worker/memory.max" | "/cg/memory.high" => Some("max\n".into()),
                    _ => None,
                }),
                expected
            );
        }
        assert_eq!(
            cgroup_limit(b"1:memory:/a", None, |p| (p
                == Path::new("/sys/fs/cgroup/memory/a/memory.limit_in_bytes"))
            .then(|| "123".into())),
            Some(123)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_limits_scale_and_respect_smaller_options() {
        for (capacity, expected_bytes) in [
            (None, 2816 * MIB),
            (Some(4 << 30), 2048 * MIB),
            (Some((4 << 30) + (512 << 20)), 2304 * MIB),
            (Some((5 << 30) + (512 << 20)), 2816 * MIB),
            (Some(12 << 30), 6144 * MIB),
            (Some(64 << 30), 16 * 1024 * MIB),
        ] {
            let mut opts = BuildOptions {
                threads: 20,
                ..Default::default()
            };
            let p = BuildPlan::for_capacity(&mut opts, capacity).unwrap();
            assert_eq!(p.bytes, expected_bytes, "{capacity:?}");
            if let Some(cap) = capacity {
                assert!(
                    (p.bytes as u64) <= cap / 2,
                    "host >= 4 GiB must stay <= 50% of capacity: {capacity:?} -> {}",
                    p.bytes
                );
            }
            assert!(
                p.workers * (120 * MIB + p.flush_group * 8 * MIB)
                    + p.share(512 + 320 + 96 + 128)
                    + p.change_tap_bytes()
                    <= p.bytes,
                "{capacity:?}: {p:?}"
            );
            assert!(p.change_tap_bytes() <= 128 * MIB);
        }
        // Explicit memory_budget overrides host capacity detection.
        let mut explicit = BuildOptions::default().with_memory_budget(512 << 20);
        let p = BuildPlan::for_capacity(&mut explicit, Some(64 << 30)).unwrap();
        assert_eq!(p.bytes, 512 * MIB);
        let mut opts = BuildOptions {
            threads: 32,
            sort_mem_quads: Some(33),
            hot_key_bytes: Some(0),
            ..Default::default()
        };
        let p = BuildPlan::for_capacity(&mut opts, Some(256 << 20)).unwrap();
        assert_eq!(p.bytes, 156 * MIB);
        assert_eq!((p.workers, p.orders, p.remappers, p.fan_in), (1, 1, 1, 2));
        assert_eq!(
            (p.batch_quads, p.sort_mem_quads, p.hot_key_bytes),
            (33, 33, 0)
        );
        assert!(matches!(
            BuildPlan::for_capacity(&mut opts, Some(64 << 20)),
            Err(Error::BudgetExceeded(_))
        ));
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn parse_and_sort_limits_under_a_14_gib_cap() {
        // Twelve available CPUs give eleven offline workers unless overridden.
        for workers in [11, 12] {
            let mut opts = BuildOptions::default().with_threads(workers);
            let p = BuildPlan::for_capacity(&mut opts, Some(14 << 30)).unwrap();
            assert_eq!(p.bytes, 7 << 30);
            assert_eq!(p.workers, workers);
            assert_eq!(p.sample_budget(), 64 << 20);
            assert!(p.sample_budget() as usize <= p.share(128) / 2);
            assert_eq!(p.entries, 1 << 21);
            assert_eq!(p.batch_quads, 1 << 22);
            assert_eq!(p.batch_key_bytes, 64 * MIB);
            assert_eq!(p.hot_key_bytes, p.share(512));
            assert_eq!(p.sort_mem_quads, p.share(1792) / 32);
            assert!(p.batch_quads < p.sort_mem_quads);
            assert!(p.entries * 120 * workers <= p.bytes / 2);
            assert!(p.remappers * (8 * p.entries + 2 * 65536) <= p.share(192));
            assert!(p.key_bytes * 32 <= p.share(1280));
            assert!(
                workers
                    * (p.entries * 120
                        + p.batch_quads.saturating_sub(p.entries) * 16
                        + p.flush_group * 8 * MIB)
                    + p.share(512 + 128 + 128)
                    + p.hot_key_bytes
                    + crate::builder::hotkeys::bloom_bytes(p.hot_key_bytes)
                    + p.change_tap_bytes()
                    <= p.bytes
            );
        }
    }

    #[test]
    fn tight_explicit_budgets_account_for_full_metadata_and_actual_bloom() {
        for (mib, expected_workers) in [
            (470usize, 2),
            (512, 2),
            (705, 3),
            (1024, 4),
            (2048, 8),
            (2816, 11),
            (2820, 12),
        ] {
            let mut opts = BuildOptions {
                threads: 20,
                memory_budget: Some((mib * MIB) as u64),
                ..Default::default()
            };
            let p = BuildPlan::for_capacity(&mut opts, None).unwrap();
            assert_eq!(p.workers, expected_workers, "{mib} MiB");
            let total = p.workers
                * (p.entries * 120
                    + p.batch_quads.saturating_sub(p.entries) * 16
                    + p.flush_group * 8 * MIB)
                + p.share(512 + 128 + 128)
                + p.hot_key_bytes
                + crate::builder::hotkeys::bloom_bytes(p.hot_key_bytes)
                + p.change_tap_bytes();
            assert!(
                total <= p.bytes,
                "{mib} MiB ({expected_workers} workers): parse total {total} > plan {} ({p:?})",
                p.bytes
            );
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn parallel_default_graph_orders_fit_only_with_writer_headroom() {
        let mut opts = BuildOptions::default().with_threads(11);
        let p = BuildPlan::for_capacity(&mut opts, Some(14 << 30)).unwrap();
        let room = p.parallel_sort_bytes(2, opts.pattern_bytes, 4 * MIB);
        assert!(room >= (50_143_058 + 41_127_700) * 32);
        assert!(room < 2 * 50_143_058 * 32);
        assert_eq!(p.parallel_sort_bytes(2, opts.pattern_bytes, usize::MAX), 0);
        let three = p.parallel_sort_bytes(3, opts.pattern_bytes, 4 * MIB);
        assert!(three >= (50_143_058 + 2 * 41_127_700) * 16);
        assert!(three < (50_143_058 + 2 * 41_127_700) * 32);
        assert_eq!(room - three, p.share(192) + 160 * MIB);
        assert_eq!(
            BuildPlan { workers: 8, ..p }.parallel_sort_bytes(3, 0, 0),
            0
        );
        let small = BuildPlan::for_bytes(&mut opts, 128 * MIB).unwrap();
        assert_eq!(small.parallel_sort_bytes(2, 0, 0), 0);
    }

    #[test]
    fn large_batches_fit_parser_slots_and_simultaneous_map_reads() {
        for threads in [1, 4, 12, 32] {
            let mut opts = BuildOptions {
                threads,
                ..Default::default()
            };
            let plan = BuildPlan::for_capacity(&mut opts, Some(28 << 30)).unwrap();
            assert!(plan.batch_quads > 1 << 20);
            assert_eq!(plan.batch_key_bytes, plan.entries * 32);
            assert!(plan.entries * 120 * plan.workers <= plan.bytes / 2);
            assert!(plan.remappers * (8 * plan.entries + 2 * 65536) <= plan.share(192));
            assert!(plan.key_bytes * 32 <= plan.share(1280));
            assert!(
                plan.workers
                    * (plan.entries * 120
                        + plan.batch_quads.saturating_sub(plan.entries) * 16
                        + plan.flush_group * 8 * MIB)
                    + plan.share(512 + 128 + 128)
                    + plan.hot_key_bytes
                    + crate::builder::hotkeys::bloom_bytes(plan.hot_key_bytes)
                    + plan.change_tap_bytes()
                    <= plan.bytes
            );
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn extra_sort_workers_preserve_parser_slots_and_fit_map_reads() {
        for mib in [128, 235, 512, 2816, 3055, 4096, 5120, 7168, 16384] {
            let plan = |threads| {
                BuildPlan::for_bytes(&mut BuildOptions::new().with_threads(threads), mib * MIB)
                    .unwrap()
            };
            let old = plan(12);
            let new = plan(64);
            assert_eq!(old.workers, new.workers);
            assert_eq!(old.entries, new.entries);
            assert_eq!(old.batch_quads, new.batch_quads);
            assert_eq!(old.hot_key_bytes, new.hot_key_bytes);
            assert_eq!(new.sort_workers, (mib / 235).clamp(1, 64));
            assert!(new.remappers <= new.sort_workers);
            assert!(new.remappers * (new.entries * 8 + 2 * 65536) <= new.share(192));
            assert!(!new.range_merge(8, 3, 0));
            assert_eq!(new.range_merge(11, 4, 1 << 30), mib >= 5120);
        }
    }

    #[test]
    fn simultaneous_leases_cannot_overcommit_or_leak() {
        let pool = pool(100);
        let mut a = pool.reserve(64).unwrap();
        let b = pool.reserve(36).unwrap();
        assert!(a.try_grow(1).is_err());
        drop(b);
        a.try_grow(36).unwrap();
        assert!(pool.reserve(1).is_err());
        drop(a);
        assert!(pool.reserve(100).is_ok());
    }

    #[test]
    fn tiny_slot_flushes_whole_quads_before_growth() {
        use crate::builder::{Builder, Slot};
        use crate::id::Id;
        let dir = tempfile::tempdir().unwrap();
        let mut opts = BuildOptions {
            threads: 1,
            ..Default::default()
        };
        let mut plan = BuildPlan::for_capacity(&mut opts, Some(256 << 20)).unwrap();
        plan.entries = 8;
        plan.key_bytes = 32;
        let builder = Builder::with_plan(dir.path(), opts, plan).unwrap();
        let mut sink = builder.encoder(builder.new_scope());
        for i in 0..31 {
            let k = format!("<urn:{i}");
            sink.push_slots([
                Slot::Key(k.as_bytes()),
                Slot::Key(b"<urn:p"),
                Slot::Id(Id::bnode(i)),
                Slot::Id(Id::DEFAULT_GRAPH),
            ])
            .unwrap();
            assert!(sink.keys.bytes.capacity() <= plan.key_bytes);
            assert!(sink.keys.len() <= plan.entries);
            assert!(sink.quads.wide.capacity() <= plan.entries);
        }
        sink.flush().unwrap();
        drop(sink);
        assert!(builder.batches.lock().len() > 1);
        assert_eq!(builder.finish().unwrap().quads, 31);
    }
}
