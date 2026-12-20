//! Section 5 of SPKCLSF v2. Store only forward edges. Reverse indexes and
//! roots are derived on load so they cannot disagree with a forward page.
use super::super::entailments::*;
use super::*;
use crate::reasoning::memory::Memory;

fn status(k: Kept) -> u8 {
    match k {
        Kept::Available => 0,
        Kept::Unavailable => 1,
        Kept::TooLarge => 2,
        Kept::NotRequested => 3,
    }
}

pub(super) fn write<W: Write>(
    w: &mut HashingWriter<W>,
    e: &KeptEntailments,
    opts: &QueryOptions,
) -> Result<()> {
    let list = |w: &mut HashingWriter<W>, row: &[u32]| -> Result<()> {
        w.write_varint(row.len() as u64)?;
        for (i, &v) in row.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            w.write_u32(v)?;
        }
        Ok(())
    };
    for object in [true, false] {
        w.write_u8(status(e.status(Some(object))))?;
        if let Some(t) = e.properties(object) {
            w.write_str_slice(&t.names, opts)?;
            list(w, &t.empty)?;
            w.write_varint(t.groups.len() as u64)?;
            for g in &t.groups {
                list(w, &g.properties)?;
                list(w, &g.parents)?;
            }
        }
    }
    w.write_u8(status(e.individuals_kept))?;
    if let Some(t) = &e.individuals {
        w.write_str_slice(&t.individuals, opts)?;
        w.write_varint(t.types.len() as u64)?;
        for (i, pair) in t.offsets.windows(2).enumerate() {
            if i.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            list(w, &t.types[pair[0] as usize..pair[1] as usize])?;
        }
    }
    Ok(())
}

fn require(ok: bool) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::Corrupt("invalid kept browsing entailments".into()))
    }
}

struct Decoder<'a, R: Read> {
    r: &'a mut HashingReader<R>,
    mem: &'a mut Memory,
    opts: &'a QueryOptions,
}

impl<R: Read> Decoder<'_, R> {
    fn status(&mut self, requested: bool) -> Result<Kept> {
        match (requested, self.r.read_u8()?) {
            (true, 0) => Ok(Kept::Available),
            (true, 1) => Ok(Kept::Unavailable),
            (true, 2) => Ok(Kept::TooLarge),
            (false, 3) => Ok(Kept::NotRequested),
            _ => Err(Error::Corrupt("invalid kept browsing status".into())),
        }
    }

    fn names(&mut self, max: usize) -> Result<Vec<String>> {
        let n = self.r.read_count(1)?;
        require(n <= max)?;
        self.mem.grow(checked_mul_u64(n, size_of::<String>())?)?;
        let mut names = Vec::with_capacity(n);
        for i in 0..n {
            if i.is_multiple_of(POLL_EVERY) {
                check(self.opts)?;
            }
            let name = self.r.read_string(self.mem, self.opts)?;
            require(!name.is_empty() && names.last().is_none_or(|prev| prev < &name))?;
            names.push(name);
        }
        Ok(names)
    }

    fn row(&mut self, dst: &mut Vec<u32>, bound: usize, room: usize) -> Result<()> {
        let count = self.r.read_count(4)?;
        require(count <= room && count <= bound)?;
        if dst.capacity() - dst.len() < count {
            self.mem.grow(checked_mul_u64(count, size_of::<u32>())?)?;
            dst.reserve_exact(count);
        }
        for i in 0..count {
            if i.is_multiple_of(POLL_EVERY) {
                check(self.opts)?;
            }
            let index = self.r.read_u32()?;
            require((index as usize) < bound && (i == 0 || dst.last() < Some(&index)))?;
            dst.push(index);
        }
        Ok(())
    }

    fn properties(&mut self) -> Result<(Kept, Option<PropertyTaxonomy>)> {
        let k = self.status(true)?;
        if k != Kept::Available {
            return Ok((k, None));
        }
        let names = self.names(MAX_PROPERTIES)?;
        let n = names.len();
        let mut empty = Vec::new();
        self.row(&mut empty, n, n)?;
        let count = self.r.read_count(6)?;
        require(count <= n)?;
        self.mem.grow(
            checked_mul_u64(n, 4)? + checked_mul_u64(count, size_of::<PropertyGroup>() + 24)?,
        )?;
        let mut group = vec![u32::MAX; n];
        let mut groups: Vec<PropertyGroup> = Vec::with_capacity(count);
        let mut roots = Vec::with_capacity(count);
        let mut children = vec![0usize; count];
        let mut remaining = Vec::with_capacity(count);
        let mut room = MAX_SUPERPROPERTY_ENTRIES;
        for i in 0..count {
            let mut g = PropertyGroup::default();
            self.row(&mut g.properties, n, n)?;
            require(
                !g.properties.is_empty()
                    && groups
                        .last()
                        .is_none_or(|last| last.properties[0] < g.properties[0]),
            )?;
            for &p in &g.properties {
                require(group[p as usize] == u32::MAX)?;
                group[p as usize] = i as u32;
            }
            self.row(&mut g.parents, count, room)?;
            room -= g.parents.len();
            for &p in &g.parents {
                children[p as usize] += 1;
            }
            remaining.push(g.parents.len());
            if g.parents.is_empty() {
                roots.push(i as u32);
            }
            groups.push(g);
        }
        require(!group.contains(&u32::MAX))?;
        self.mem
            .grow(checked_mul_u64(MAX_SUPERPROPERTY_ENTRIES - room, 4)?)?;
        for (g, size) in groups.iter_mut().zip(children) {
            g.children = Vec::with_capacity(size);
        }
        for i in 0..count {
            for j in 0..groups[i].parents.len() {
                if j.is_multiple_of(POLL_EVERY) {
                    check(self.opts)?;
                }
                let parent = groups[i].parents[j];
                groups[parent as usize].children.push(i as u32);
            }
        }
        let mut ready = Vec::with_capacity(count);
        ready.extend_from_slice(&roots);
        let mut cursor = 0;
        while cursor < ready.len() {
            check(self.opts)?;
            for &c in &groups[ready[cursor] as usize].children {
                remaining[c as usize] -= 1;
                if remaining[c as usize] == 0 {
                    ready.push(c);
                }
            }
            cursor += 1;
        }
        require(cursor == count)?;
        Ok((
            k,
            Some(PropertyTaxonomy {
                names,
                group,
                groups,
                roots,
                empty,
            }),
        ))
    }
}

pub(super) fn read<R: Read>(
    r: &mut HashingReader<R>,
    mem: &mut Memory,
    opts: &QueryOptions,
    assertions: bool,
    nodes: &[TaxonomyNode],
) -> Result<KeptEntailments> {
    let mut d = Decoder { r, mem, opts };
    let (object_kept, object) = d.properties()?;
    let (data_kept, data) = d.properties()?;
    let individuals_kept = d.status(assertions)?;
    let individuals = if individuals_kept == Kept::Available {
        let individuals = d.names(MAX_INDIVIDUALS)?;
        let n = individuals.len();
        let total = d.r.read_count(4)?;
        require(total <= MAX_TYPE_ENTRIES)?;
        d.mem
            .grow(checked_mul_u64(n + 1, 4)? + checked_mul_u64(total, 12)?)?;
        let mut offsets = Vec::with_capacity(n + 1);
        let mut types = Vec::with_capacity(total);
        let mut members = Vec::with_capacity(total);
        offsets.push(0);
        for i in 0..n {
            if i.is_multiple_of(POLL_EVERY) {
                check(opts)?;
            }
            let start = types.len();
            d.row(&mut types, nodes.len(), total - start)?;
            for &t in &types[start..] {
                require(type_name(&nodes[t as usize]).is_some())?;
                members.push((t, i as u32));
            }
            offsets.push(types.len() as u32);
        }
        require(types.len() == total)?;
        check(opts)?;
        members.sort_unstable();
        check(opts)?;
        Some(IndividualTypes {
            individuals,
            offsets,
            types,
            members,
        })
    } else {
        None
    };
    Ok(KeptEntailments {
        object,
        data,
        individuals,
        object_kept,
        data_kept,
        individuals_kept,
    })
}
