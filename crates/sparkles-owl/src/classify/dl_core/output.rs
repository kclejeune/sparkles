//! Taxonomy from the closed, certified named rows. Every membership probe,
//! parent comparison and published link belongs to the certificate allowance.
use super::*;

impl Answers {
    pub(super) fn taxonomy(&self, sig: &Signature, b: &mut Budget) -> Result<Taxonomy> {
        let empty = || TaxonomyNode {
            classes: vec![],
            parents: vec![],
            children: vec![],
        };
        let mut nodes = vec![];
        for _ in 0..2 {
            b.push(&mut nodes, empty())?;
        }
        let mut names_bytes = 0;
        let mut member = |node: &mut TaxonomyNode, c: &Class, b: &mut Budget| -> Result<()> {
            if !b.memory.grow(c.as_str().len()) {
                return Err(Stop::Limit);
            }
            names_bytes += c.as_str().len();
            b.push(&mut node.classes, c.clone())
        };
        if self.consistent {
            member(&mut nodes[TOP_NODE], &Class::thing(), b)?;
        }
        member(&mut nodes[BOTTOM_NODE], &Class::nothing(), b)?;
        if !self.consistent {
            member(&mut nodes[BOTTOM_NODE], &Class::thing(), b)?;
        }

        let mut supers = b.zeros(sig.classes.len(), Vec::<usize>::new())?;
        if self.consistent {
            for col in 2..self.cols {
                for word in sig.names.len() / 64..self.words {
                    b.read()?;
                    let mut bits = self.positive[col * self.words + word];
                    while bits != 0 {
                        b.read()?;
                        let point = word * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        if let Some(i) = point.checked_sub(sig.names.len() + 2) {
                            b.push(&mut supers[i], col)?;
                        }
                    }
                }
            }
        }
        let mut at: Vec<(u32, u32)> = Vec::new();
        let mut representatives = Vec::new();
        for (i, &c) in sig.classes.iter().enumerate() {
            b.read()?;
            let row = i + 2;
            let node = if !self.consistent || self.proved(row, 1) {
                BOTTOM_NODE
            } else if self.proved(0, row) {
                TOP_NODE
            } else {
                let mut equivalent = None;
                for &other in &supers[i] {
                    b.read()?;
                    if other >= row {
                        break;
                    }
                    if self.proved(other, row) {
                        equivalent = Some(at[other - 2].0 as usize);
                        break;
                    }
                }
                match equivalent {
                    Some(node) => node,
                    None => {
                        b.push(&mut representatives, row)?;
                        b.push(&mut nodes, empty())?;
                        nodes.len() - 1
                    }
                }
            };
            let slot = nodes[node].classes.len();
            member(&mut nodes[node], c, b)?;
            b.push(
                &mut at,
                (
                    u32::try_from(node).map_err(|_| Stop::Limit)?,
                    u32::try_from(slot).map_err(|_| Stop::Limit)?,
                ),
            )?;
        }
        let mut candidates = Vec::new();
        for (i, &row) in representatives.iter().enumerate() {
            b.read()?;
            let node = i + 2;
            candidates.clear();
            for &other in &supers[row - 2] {
                b.read()?;
                let (parent, slot) = at[other - 2];
                if slot == 0 && parent >= 2 && parent as usize != node {
                    b.push(&mut candidates, other)?;
                }
            }
            for &parent in &candidates {
                let mut direct = true;
                for &other in &candidates {
                    b.read()?;
                    if other != parent && self.proved(other, parent) {
                        direct = false;
                        break;
                    }
                }
                if direct {
                    let p = at[parent - 2].0 as usize;
                    b.push(&mut nodes[node].parents, p)?;
                    b.push(&mut nodes[p].children, node)?;
                }
            }
            if candidates.is_empty() {
                b.push(&mut nodes[node].parents, TOP_NODE)?;
                b.push(&mut nodes[TOP_NODE].children, node)?;
            }
        }
        let header = taxonomy::TAXONOMY_ARC_OVERHEAD + size_of::<Taxonomy>();
        if !b.memory.grow(header) {
            return Err(Stop::Limit);
        }
        let mut bytes = header + vec_bytes(&at) + vec_bytes(&nodes) + names_bytes;
        for node in &nodes {
            b.read()?;
            bytes +=
                vec_bytes(&node.classes) + vec_bytes(&node.parents) + vec_bytes(&node.children);
        }
        Ok(Taxonomy::from_arc(std::sync::Arc::new(
            taxonomy::TaxonomyData::new(nodes, at, bytes),
        )))
    }
}
