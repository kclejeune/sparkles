//! A cursor counts a join through a grouping. The join can answer with
//! run lengths or hash multiplicities without emitting its matching pairs.
use crate::sparql::ctx::Ctx;
use crate::sparql::plan::{Agg, Kind, Node, mk_join};
use spargebra::algebra::AggregateFunction;

/// What the plan calls the operator, which the cursor keeps for the grouping it runs.
pub(super) const OPERATOR: &str = "CountJoin";

/// Rewrite a count as an ungrouped COUNT(*) over the native join.
pub(super) fn rewrite(ctx: &Ctx, node: Node) -> Node {
    if let Kind::CountHalfJoin { anti, var } = node.kind
        && node.children.len() == 2
    {
        let Node {
            mut children,
            vars,
            certain,
            sorted,
            est,
            cost,
            dist,
            desc,
            ..
        } = node;
        let right = children.pop().expect("a count half-join's right input");
        let left = children.pop().expect("a count half-join's left input");
        let mut hj = Node::unary(Kind::HalfJoin { anti }, left, desc.clone());
        hj.est = (hj.est * 0.5).max(1.0);
        hj.cost += right.cost + right.est;
        hj.children.push(right);
        return Node {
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
            children: vec![hj],
        };
    }
    let Kind::CountJoin { algo, var, keys } = &node.kind else {
        return node;
    };
    if node.children.len() != 2 {
        return node;
    }
    let (algo, var, keys) = (algo.clone(), *var, keys.clone());
    let Node {
        mut children,
        vars,
        certain,
        sorted,
        est,
        cost,
        dist,
        desc,
        ..
    } = node;
    let right = children.pop().expect("a count join's right input");
    let left = children.pop().expect("a count join's left input");
    let join = mk_join(left, right, algo, keys, ctx);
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
    }
}
