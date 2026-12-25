//! Fact storage. A compact term retains the complete high tag nibble
//! and the low 28 bits. Any nonzero intervening bit in either endpoint
//! requires the wide representation. Predicate ordinals are always u32.
use super::{ROW, Row, Triple};

#[derive(Clone, Copy)]
pub(super) struct Row32 {
    s: u32,
    o: u32,
    ri: u32,
}

pub(crate) const COMPACT_ROW: usize = size_of::<Row32>();
const _: () = assert!(COMPACT_ROW == 12);

impl Row32 {
    const PAYLOAD: u64 = (1 << 28) - 1;
    const MASK: u64 = (15 << 60) | Self::PAYLOAD;

    #[inline]
    fn encode(x: u64) -> u32 {
        assert_eq!(x & !Self::MASK, 0, "wide term in compact row");
        ((x >> 32) | (x & Self::PAYLOAD)) as u32
    }

    #[inline]
    fn decode(x: u32) -> u64 {
        let x = u64::from(x);
        ((x & !Self::PAYLOAD) << 32) | (x & Self::PAYLOAD)
    }

    #[inline]
    fn unpack(self) -> Row {
        Row::new(Self::decode(self.s), Self::decode(self.o), self.ri)
    }
}

#[inline]
pub(crate) fn fits(t: &Triple) -> bool {
    (t[0] | t[2]) & !Row32::MASK == 0
}

/// The 32 bits of a term of a packed row. They order as the terms do: the tag is the
/// highest four bits of both, and the payload is the rest of the 32 bits.
#[inline]
pub(super) fn narrow(x: u64) -> u32 {
    Row32::encode(x)
}

/// The term [`narrow`] made `x` from.
#[inline]
pub(super) fn widen(x: u32) -> u64 {
    Row32::decode(x)
}

pub(super) enum Rows {
    Packed(Vec<Row32>),
    Wide(Vec<Row>),
}

#[derive(Clone, Copy)]
pub(crate) struct Plan {
    capacity: usize,
    packed: bool,
}

impl Plan {
    pub(crate) fn bytes(self) -> usize {
        self.capacity
            .saturating_mul(if self.packed { COMPACT_ROW } else { ROW })
    }
}

impl Rows {
    pub(super) fn new() -> Self {
        Self::Wide(Vec::new())
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Packed(v) => v.len(),
            Self::Wide(v) => v.len(),
        }
    }

    pub(super) fn capacity(&self) -> usize {
        match self {
            Self::Packed(v) => v.capacity(),
            Self::Wide(v) => v.capacity(),
        }
    }

    /// Whether every subject and object of the rows fits [`narrow`].
    #[inline]
    pub(super) fn packed(&self) -> bool {
        matches!(self, Self::Packed(_))
    }

    pub(super) fn width(&self) -> usize {
        match self {
            Self::Packed(_) => COMPACT_ROW,
            Self::Wide(_) => ROW,
        }
    }

    pub(super) fn can_pack(&self, capacity: usize) -> bool {
        matches!(self, Self::Packed(_)) || (self.capacity() == 0 && capacity >= super::PAR_MIN)
    }

    /// Enter compact storage only on an empty unallocated tier and a
    /// large first batch. A promotion is permanent and preserves row IDs.
    pub(super) fn plan(&self, capacity: usize, fits: impl FnOnce() -> bool) -> Option<Plan> {
        let packed = self.can_pack(capacity) && fits();
        (capacity > self.capacity() || packed != matches!(self, Self::Packed(_)))
            .then_some(Plan { capacity, packed })
    }

    pub(super) fn apply(&mut self, plan: Plan) {
        match (&mut *self, plan.packed) {
            (Self::Packed(old), false) => {
                let mut new = Vec::with_capacity(plan.capacity);
                new.extend(old.iter().copied().map(Row32::unpack));
                *self = Self::Wide(new);
            }
            (Self::Wide(old), true) => {
                assert!(old.is_empty());
                *self = Self::Packed(Vec::with_capacity(plan.capacity));
            }
            _ => self.reserve_exact(plan.capacity - self.len()),
        }
    }

    pub(super) fn reserve_exact(&mut self, n: usize) {
        match self {
            Self::Packed(v) => v.reserve_exact(n),
            Self::Wide(v) => v.reserve_exact(n),
        }
    }

    #[inline]
    pub(super) fn push(&mut self, row: Row) {
        match self {
            Self::Packed(v) => v.push(Row32 {
                s: Row32::encode(row.s),
                o: Row32::encode(row.o),
                ri: row.ri,
            }),
            Self::Wide(v) => v.push(row),
        }
    }

    #[inline]
    pub(super) fn get(&self, i: usize) -> Row {
        match self {
            Self::Packed(v) => v[i].unpack(),
            Self::Wide(v) => v[i],
        }
    }
}
