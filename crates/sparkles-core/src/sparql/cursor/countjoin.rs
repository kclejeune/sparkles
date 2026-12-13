//! A cursor counts a join through a grouping. The join can answer with
//! run lengths or hash multiplicities without emitting its matching pairs.
use crate::access::Reservation;
use crate::error::Result;
use crate::sparql::checked_layout::Layout;
use crate::sparql::ctx::Ctx;
use crate::sparql::plan::{Agg, Kind, Node, join_bound, mk_join};
use crate::sparql::table::VarId;
use spargebra::algebra::AggregateFunction;

/// What the plan calls the operator, which the cursor keeps for the grouping it runs.
pub(super) const OPERATOR: &str = "CountJoin";

/// Admit the temporary plan before constructing it. The caller keeps the
/// reservation until the operators have consumed the rewritten nodes.
pub(super) fn rewrite(ctx: &Ctx, node: Node) -> Result<(Option<Reservation>, Node)> {
    let [left, right] = node.children.as_slice() else {
        return Ok((None, node));
    };
    let var = match &node.kind {
        Kind::CountJoin { var, .. } | Kind::CountHalfJoin { var, .. } => *var,
        _ => return Ok((None, node)),
    };
    let held = if let Some(preparation) = &ctx.source_preparation {
        let mut layout = Layout::new(preparation);
        match &node.kind {
            // Move the existing key vector into the join.
            Kind::CountJoin { .. } => join_bound(&mut layout, left, right)?,
            Kind::CountHalfJoin { .. } => {
                // Reuse the children vector and copy the left metadata with
                // the counted operator's description.
                layout.slice(&left.vars)?;
                layout.slice(&left.certain)?;
                layout.slice(&left.sorted)?;
                layout.map::<VarId, f64>(left.dist.capacity())?;
                layout.add(node.desc.len())?;
            }
            _ => unreachable!(),
        }
        layout.slots::<Node>(1)?;
        layout.slots::<(VarId, Agg)>(1)?;
        Some(preparation.reserve(layout.bytes())?)
    } else {
        None
    };
    let Node {
        kind,
        mut children,
        vars,
        certain,
        sorted,
        est,
        cost,
        dist,
        desc,
    } = node;
    let join = match kind {
        Kind::CountJoin { algo, keys, .. } => {
            let right = children.pop().expect("two count inputs");
            let left = children.pop().expect("two count inputs");
            mk_join(left, right, algo, keys, ctx)
        }
        Kind::CountHalfJoin { anti, .. } => {
            let (left, right) = (&children[0], &children[1]);
            Node {
                kind: Kind::HalfJoin { anti },
                vars: left.vars.clone(),
                certain: left.certain.clone(),
                sorted: left.sorted.clone(),
                est: (left.est * 0.5).max(1.0),
                cost: left.cost + left.est + (right.cost + right.est),
                dist: left.dist.clone(),
                desc: desc.clone(),
                children,
            }
        }
        _ => unreachable!(),
    };
    Ok((
        held,
        Node {
            kind: Kind::Group {
                keys: Vec::new(),
                aggs: vec![(
                    var,
                    Agg {
                        func: AggregateFunction::Count,
                        expr: None,
                        distinct: false,
                        fold: None,
                        registered: None,
                    },
                )],
            },
            vars,
            certain,
            sorted,
            est,
            cost,
            dist,
            desc,
            children: vec![join],
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::Preparation;
    use crate::sparql::plan::JoinAlgo;
    use crate::store::Store;
    use crate::task::Control;

    #[test]
    fn checked_countjoin_admits_rewrite_before_construction() {
        let store = Store::in_memory(Default::default());
        for kind in [
            Kind::CountJoin {
                algo: JoinAlgo::Merge,
                var: 2,
                keys: vec![0, 1],
            },
            Kind::CountHalfJoin { anti: true, var: 2 },
        ] {
            let mut node = Node::leaf(kind, vec![2], 1.0, String::new());
            node.children = vec![Node::empty(vec![0, 1]), Node::empty(vec![0, 1])];
            let prep = Preparation::new(Control::none(), 1 << 20).unwrap();
            let mut ctx = Ctx::new(store.snapshot());
            ctx.source_preparation = Some(prep.clone());
            let baseline = prep.inner_used();
            let (credit, group) = rewrite(&ctx, node.clone()).unwrap();
            let required = prep.inner_used() - baseline;
            assert!(required >= (size_of::<Node>() + size_of::<Agg>()) as u64);
            assert!(matches!(group.kind, Kind::Group { .. }));
            drop(group);
            drop(credit);
            assert_eq!(prep.inner_used(), baseline);

            let tight = Preparation::new(Control::none(), baseline + required - 1).unwrap();
            ctx.source_preparation = Some(tight.clone());
            let mut result = None;
            let largest = crate::test_alloc::record_largest(|| {
                result = Some(rewrite(&ctx, node));
            });
            assert!(
                matches!(result.unwrap(), Err(crate::Error::BudgetExceeded(b))
                if b.kind == crate::BudgetKind::Memory)
            );
            assert!(
                largest < size_of::<Node>(),
                "allocated {largest} bytes before refusal"
            );
            assert_eq!(tight.inner_used(), baseline);
        }
    }
}
