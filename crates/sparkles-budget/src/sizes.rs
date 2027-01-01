//! The allocation sizes of the standard collections, for code that reserves the bytes of
//! a growth before it happens.

/// The buckets hashbrown allocates for a table that can hold `cap` items without
/// growing (its `capacity()`).
pub fn buckets(cap: usize) -> usize {
    if cap > 0 && cap < 8 {
        (cap + 1).next_power_of_two()
    } else {
        checked_buckets(cap).unwrap_or(usize::MAX)
    }
}

/// Minimum buckets for an item count, before any extra minimum for small entries.
pub const fn checked_buckets(items: usize) -> Option<usize> {
    match items {
        0 => Some(0),
        1..4 => Some(4),
        4..8 => Some(8),
        // Divide before scaling so the intermediate cannot overflow for a valid table.
        n => match n.checked_add(n.div_ceil(7)) {
            Some(raw) => raw.checked_next_power_of_two(),
            None => None,
        },
    }
}

/// Buckets needed for a new hashbrown allocation, including the minimum that
/// lets small entries fill a control group's alignment.
pub fn buckets_for_group(width: usize, items: usize, elem: usize) -> Option<usize> {
    let minimum = match (width, elem) {
        (16, 0..=1) => 14,
        (16, 2..=3) | (8, 0..=1) => 7,
        _ => 3,
    };
    checked_buckets(items.max(minimum))
}

/// Usable capacity of a table with this many physical buckets.
pub const fn bucket_capacity(buckets: usize) -> usize {
    if buckets < 8 {
        buckets.saturating_sub(1)
    } else {
        (buckets / 8) * 7
    }
}

/// Proportional table estimate at 7/8 occupancy. The entry includes its
/// control byte. This excludes bucket rounding, padding and the trailing group.
pub fn proportional_table_bytes(cap: usize, entry: usize) -> Option<usize> {
    let bytes = cap.checked_mul(entry)?;
    bytes.checked_add(bytes / 7)
}

/// Trailing control-byte group width of pinned `hashbrown` 0.16 on this target:
/// 16 bytes on x86/x86_64 with SSE2, 8 bytes on arm64 NEON and 64-bit generic targets,
/// and 4 bytes on 32-bit generic targets.
pub const fn table_control_group_width() -> usize {
    if cfg!(all(
        target_feature = "sse2",
        any(target_arch = "x86", target_arch = "x86_64"),
        not(miri),
    )) {
        16
    } else if cfg!(any(
        // Matches hashbrown 0.16's arm64 NEON (`uint8x8_t`) and 64-bit generic (`u64`) groups.
        target_pointer_width = "64",
        target_arch = "aarch64",
        target_arch = "x86_64",
        target_arch = "wasm32",
    )) {
        8
    } else {
        4
    }
}

/// The heap of a hashbrown table with `buckets` buckets (power of two, or 0), element
/// size `elem`, element alignment `align`, and trailing control group width `group_width`,
/// matching hashbrown's `TableLayout::calculate_layout_for`.
pub const fn table_bytes_for_buckets_with_group(
    buckets: usize,
    elem: usize,
    align: usize,
    group_width: usize,
) -> usize {
    match checked_table_layout(buckets, elem, align, group_width) {
        Some(bytes) => bytes,
        None => usize::MAX,
    }
}

/// Checked form of [`table_bytes_for_buckets_with_group`]. Both alignments
/// must be powers of two.
pub const fn checked_table_layout(
    buckets: usize,
    elem: usize,
    align: usize,
    group_width: usize,
) -> Option<usize> {
    if buckets == 0 {
        return Some(0);
    }
    let alignment = if align > group_width {
        align
    } else {
        group_width
    };
    let mask = alignment.saturating_sub(1);
    let Some(raw) = elem.checked_mul(buckets) else {
        return None;
    };
    let Some(padded) = raw.checked_add(mask) else {
        return None;
    };
    let Some(end) = (padded & !mask).checked_add(buckets) else {
        return None;
    };
    end.checked_add(group_width)
}

/// Checked layout of a table of `T` with a caller-selected control group.
pub fn checked_table_bytes_for_group<T>(buckets: usize, group: usize) -> Option<u64> {
    checked_table_layout(buckets, size_of::<T>(), align_of::<T>(), group).map(|n| n as u64)
}

/// The heap of a hashbrown table (`HashMap`, `HashSet` or `HashTable`) of capacity
/// `cap` with elements (keys with values) of `elem` bytes: one element and one control
/// byte per bucket, alignment padding and a trailing control group.
pub fn table_bytes(cap: usize, elem: usize) -> usize {
    table_bytes_for_buckets_with_group(buckets(cap), elem, 1, table_control_group_width())
}

/// The exact heap allocation of a hashbrown table of capacity `cap` with elements of
/// type `T` on the current target.
pub fn table_bytes_for<T>(cap: usize) -> usize {
    table_bytes_for_buckets_with_group(
        buckets(cap),
        std::mem::size_of::<T>(),
        std::mem::align_of::<T>(),
        table_control_group_width(),
    )
}

/// The capacity a table of capacity `cap` and `len` items has after room for `add`
/// more is reserved: unchanged when they fit, otherwise that of the smallest table
/// holding `len + add` items and more than `cap` (hashbrown's growth rule).
pub fn table_grown(cap: usize, len: usize, add: usize) -> usize {
    let want = len.saturating_add(add);
    if want <= cap {
        return cap;
    }
    table_capacity(want.max(cap.saturating_add(1)))
}

/// The capacity of a table made for `items` items (hashbrown's `with_capacity`).
pub fn table_capacity(items: usize) -> usize {
    checked_buckets(items).map_or(usize::MAX, bucket_capacity)
}

/// The capacity a vector of capacity `cap` with `len` elements of `elem` bytes grows to
/// when `add` more do not fit, or `cap` when they fit (the standard library's doubling
/// rule).
pub fn vec_grown(cap: usize, len: usize, add: usize, elem: usize) -> usize {
    let Some(need) = len.checked_add(add) else {
        return usize::MAX;
    };
    if need <= cap {
        return cap;
    }
    next_vec_cap(cap, elem).unwrap_or(usize::MAX).max(need)
}

/// Capacity after one push to a full vector.
pub fn next_vec_cap(cap: usize, elem: usize) -> Option<usize> {
    let min = match elem {
        1 => 8,
        0..=1024 => 4,
        _ => 1,
    };
    doubled_capacity(cap, min, 0)
}

/// Double a buffer with an explicit initial capacity and required length.
pub fn doubled_capacity(cap: usize, minimum: usize, need: usize) -> Option<usize> {
    Some(cap.checked_mul(2)?.max(minimum).max(need))
}

/// Full replacement allocation for a reservation, or zero if it fits.
/// Keep the old buffer charged separately until the reservation completes.
pub fn checked_vec_growth(cap: usize, len: usize, add: usize, elem: usize) -> Option<usize> {
    let need = len.checked_add(add)?;
    if need <= cap {
        return Some(0);
    }
    next_vec_cap(cap, elem)?.max(need).checked_mul(elem)
}

/// Saturating form of [`checked_vec_growth`].
pub fn vec_growth(cap: usize, len: usize, add: usize, elem: usize) -> usize {
    checked_vec_growth(cap, len, add, elem).unwrap_or(usize::MAX)
}

/// Charges held for a vector's backing allocation. Failed charges leave the
/// account unchanged.
pub trait VecCharge {
    type Error;
    fn try_grow(&mut self, bytes: usize) -> Result<(), Self::Error>;
    fn shrink(&mut self, bytes: usize);
    fn overflow(&self) -> Self::Error;
}

/// Reserve a slot with the standard growth rule and an optional larger minimum.
/// Return the net retained increase. A refusal leaves the original vector and
/// its charge intact, even if the allocator supplied more space than requested.
/// Growth uses a separate buffer so that the old contents remain available
/// until the entire new allocation is admitted. The account must already
/// cover the vector's existing capacity.
pub fn reserve_charged<T, C: VecCharge>(
    v: &mut Vec<T>,
    charge: &mut C,
    minimum: usize,
) -> Result<usize, C::Error> {
    if v.len() < v.capacity() {
        return Ok(0);
    }
    let next = next_vec_cap(v.capacity(), size_of::<T>())
        .ok_or_else(|| charge.overflow())?
        .max(minimum);
    replace_buffer(v, charge, next, Vec::try_reserve_exact)
}

fn replace_buffer<T, C: VecCharge>(
    v: &mut Vec<T>,
    charge: &mut C,
    next: usize,
    reserve: impl FnOnce(&mut Vec<T>, usize) -> Result<(), std::collections::TryReserveError>,
) -> Result<usize, C::Error> {
    let bytes = next
        .checked_mul(size_of::<T>())
        .ok_or_else(|| charge.overflow())?;
    let old = v.capacity() * size_of::<T>();
    charge.try_grow(bytes)?;
    let mut replacement = Vec::new();
    if reserve(&mut replacement, next).is_err() {
        charge.shrink(bytes);
        return Err(charge.overflow());
    }
    let actual = replacement.capacity() * size_of::<T>();
    if actual > bytes
        && let Err(err) = charge.try_grow(actual - bytes)
    {
        drop(replacement);
        charge.shrink(bytes);
        return Err(err);
    }
    replacement.append(v);
    *v = replacement;
    charge.shrink(old);
    Ok(actual - old)
}

/// Push with [`reserve_charged`], keeping the actual backing capacity charged.
pub fn push_charged<T, C: VecCharge>(
    v: &mut Vec<T>,
    value: T,
    charge: &mut C,
    minimum: usize,
) -> Result<(), C::Error> {
    reserve_charged(v, charge, minimum)?;
    v.push(value);
    Ok(())
}

/// Safe upper bound on heap bytes owned by a `BTreeMap<K, V>` of `len` entries at any height.
///
/// Only `len <= 10` is guaranteed to occupy a single leaf; `len == 11` can retain a 3-node
/// shape (5 + 1 + 5) after removal and across `clone()`.
#[inline]
pub fn btree_map_bytes<K, V>(len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let entry = std::mem::size_of::<K>().saturating_add(std::mem::size_of::<V>());
    let leaf = 32usize.saturating_add(11usize.saturating_mul(entry));
    if len <= 10 {
        return leaf;
    }
    let leaves = len.div_ceil(5);
    let internals = (leaves / 4).saturating_add(1);
    leaves.saturating_mul(leaf).saturating_add(
        internals.saturating_mul(128usize.saturating_add(11usize.saturating_mul(entry))),
    )
}

/// Safe upper bound on heap bytes owned by a `BTreeSet<T>` of `len` elements at any height.
///
/// With Rust's `B = 6` (`MIN_LEN = 5`, `CAPACITY = 11`), inserting 12 ordered items and
/// removing one leaves 5 + 1 + 5 keys across 2 leaves and 1 internal root, a 3-node shape
/// preserved by `clone()`. Only `len <= 10` is guaranteed to fit in a single leaf.
#[inline]
pub fn btree_set_bytes<T>(len: usize) -> usize {
    btree_map_bytes::<T, ()>(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_growth_covers_minima_spare_capacity_and_overflow() {
        assert_eq!(next_vec_cap(0, 1), Some(8));
        assert_eq!(next_vec_cap(1, 1024), Some(4));
        assert_eq!(next_vec_cap(0, 1025), Some(1));
        assert_eq!(checked_vec_growth(4, 2, 2, 8), Some(0));
        assert_eq!(checked_vec_growth(4, 2, 3, 8), Some(64));
        assert_eq!(checked_vec_growth(4, 2, 9, 8), Some(88));
        assert_eq!(checked_vec_growth(usize::MAX, usize::MAX, 1, 0), None);
        assert_eq!(next_vec_cap(usize::MAX, 8), None);
        assert_eq!(checked_vec_growth(2, 2, 1, usize::MAX), None);
        assert_eq!(vec_growth(2, 2, 1, usize::MAX), usize::MAX);
        assert_eq!(checked_buckets(usize::MAX), None);
        assert_eq!(table_capacity(usize::MAX), usize::MAX);
        assert_eq!(checked_table_layout(4, usize::MAX, 1, 16), None);
        assert_eq!(checked_table_layout(4, usize::MAX / 4, 1, 16), None);
        assert_eq!(
            table_bytes_for_buckets_with_group(4, usize::MAX, 1, 16),
            usize::MAX
        );
        assert_eq!(checked_buckets(14), Some(16));
        assert_eq!(checked_buckets(15), Some(32));
        assert_eq!(buckets_for_group(16, 1, 1), Some(16));
        assert_eq!(buckets_for_group(8, 1, 1), Some(8));
    }

    struct Charge {
        held: usize,
        peak: usize,
        limit: usize,
    }

    impl VecCharge for Charge {
        type Error = &'static str;
        fn try_grow(&mut self, bytes: usize) -> Result<(), Self::Error> {
            if bytes > self.limit - self.held {
                return Err("limit");
            }
            self.held += bytes;
            self.peak = self.peak.max(self.held);
            Ok(())
        }

        fn shrink(&mut self, bytes: usize) {
            self.held -= bytes;
        }

        fn overflow(&self) -> Self::Error {
            "overflow"
        }
    }

    #[test]
    fn allocator_excess_must_fit_alongside_the_old_buffer() {
        let mut v = vec![1u16, 2];
        let mut charge = Charge {
            held: 4,
            peak: 4,
            limit: 12,
        };
        let extra = |v: &mut Vec<u16>, n| v.try_reserve_exact(n + 1);
        assert_eq!(replace_buffer(&mut v, &mut charge, 4, extra), Err("limit"));
        assert_eq!((v.capacity(), charge.held), (2, 4));
        assert_eq!(v, [1, 2]);
        charge.limit = 14;
        assert_eq!(replace_buffer(&mut v, &mut charge, 4, extra), Ok(6));
        assert_eq!((v.capacity(), charge.held, charge.peak), (5, 10, 14));
        push_charged(&mut v, 3, &mut charge, 0).unwrap();
        assert_eq!(v, [1, 2, 3]);
        assert_eq!(charge.held, 10);
        assert_eq!(
            replace_buffer(&mut v, &mut charge, usize::MAX, extra),
            Err("overflow")
        );
        assert_eq!(charge.held, 10);
    }

    #[test]
    fn refused_reservation_and_zero_sized_push_leave_no_charge() {
        let mut charge = Charge {
            held: 0,
            peak: 0,
            limit: usize::MAX,
        };
        let mut v = Vec::<u8>::new();
        assert_eq!(
            reserve_charged(&mut v, &mut charge, usize::MAX),
            Err("overflow")
        );
        assert_eq!((v.capacity(), charge.held), (0, 0));
        let mut units = Vec::new();
        push_charged(&mut units, (), &mut charge, 16).unwrap();
        assert_eq!((units.len(), charge.held), (1, 0));
    }

    /// The estimate of a table's heap is what hashbrown allocates: checked against
    /// the capacities a `HashSet` reports as it grows.
    #[test]
    fn table_sizes_follow_hashbrown() {
        let mut s: std::collections::HashSet<u64> = Default::default();
        for i in 0..100_000u64 {
            let (cap, len) = (s.capacity(), s.len());
            s.insert(i);
            if s.capacity() != cap {
                assert_eq!(s.capacity(), table_grown(cap, len, 1), "at {i}");
            }
            assert!(buckets(s.capacity()) >= s.capacity());
        }
        let group = table_control_group_width();
        assert_eq!(table_bytes(0, 8), 0);
        assert_eq!(table_bytes(3, 1), table_bytes_for::<u8>(3));
        assert_eq!(table_bytes(3, 8), 4 * 9 + group);
        assert_eq!(table_bytes(7, 8), 8 * 9 + group);
        assert_eq!(table_bytes(14, 8), 16 * 9 + group);
        // Verify exact layout formulas for both SSE2 (16-byte group) and arm64 NEON (8-byte group).
        assert_eq!(table_bytes_for_buckets_with_group(0, 16, 8, 8), 0);
        assert_eq!(table_bytes_for_buckets_with_group(4, 16, 8, 8), 76);
        assert_eq!(table_bytes_for_buckets_with_group(8, 16, 8, 8), 144);
        assert_eq!(table_bytes_for_buckets_with_group(4, 16, 8, 16), 84);
        assert_eq!(table_bytes_for_buckets_with_group(8, 16, 8, 16), 152);
        assert_eq!(table_bytes_for_buckets_with_group(4, 1, 1, 8), 20);
        assert_eq!(table_bytes_for_buckets_with_group(4, 1, 1, 16), 36);
    }

    /// A vector grown by one push reaches the capacity `vec_grown` gives.
    #[test]
    fn vector_sizes_follow_the_standard_library() {
        let mut v: Vec<[u64; 3]> = Vec::new();
        for i in 0..10_000u64 {
            let (cap, len) = (v.capacity(), v.len());
            v.push([i; 3]);
            assert_eq!(v.capacity(), vec_grown(cap, len, 1, 24), "at {i}");
        }
    }
}
