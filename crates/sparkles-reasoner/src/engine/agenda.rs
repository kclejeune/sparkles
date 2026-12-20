//! Immediate propagation for positive, single-atom rules. A fact that wins
//! insertion is its own work item. There is no round delta or worker barrier.
//! Other programs use the ordinary engine, including runs recording witnesses.

use super::*;

/// A relabeling preserves the subject and either preserves the object or
/// maps a constant object to another constant. Each rule can fire at most
/// once per starting subject/object along a path. With a tighter iteration
/// cap leave enforcement of shortest proof depths to the round engine.
pub(crate) fn eligible(rules: &[CRule], limits: &Limits) -> bool {
    !rules.is_empty()
        && rules.len() < limits.max_iterations
        && rules.iter().all(|r| {
            let [a] = r.atoms.as_slice() else {
                return false;
            };
            let [CHead::Triple(s, Slot::Const(_), o)] = r.head.as_slice() else {
                return false;
            };
            r.builtins.is_empty()
                && matches!(a.p, Slot::Const(_))
                && matches!(a.s, Slot::Var(_))
                && a.s == *s
                && (matches!((a.o, o), (Slot::Const(_), Slot::Const(_)))
                    || matches!(a.o, Slot::Var(_)) && a.o != a.s && a.o == *o)
        })
}

pub(crate) fn run(g: &mut Graph, rules: &[CRule], limits: &Limits) -> anyhow::Result<Outcome> {
    let base = g.base_arc().expect("materialization base");
    let check = || {
        if limits.stopped() {
            return Err(limits.stop_error());
        }
        limits.budget.check()?;
        Ok(())
    };
    let mut iterations = 1;
    let mut propagate = |seed: Triple| -> anyhow::Result<()> {
        let mut next = g.len();
        let mut fact = seed;
        let mut end = next;
        let mut depth = 1;
        loop {
            check()?;
            for r in rules {
                let a = &r.atoms[0];
                if a.p != Slot::Const(fact[1]) || matches!(a.o,Slot::Const(x) if x!=fact[2]) {
                    continue;
                }
                let CHead::Triple(_, Slot::Const(p), o) = r.head[0] else {
                    unreachable!()
                };
                let t = [fact[0], p, if let Slot::Const(x) = o { x } else { fact[2] }];
                if g.try_contains(&t)? {
                    continue;
                }
                if g.derived_len() >= limits.max_inferred {
                    return Err(crate::InferredLimitExceeded {
                        limit: limits.max_inferred,
                        context: r.name.clone(),
                    }
                    .into());
                }
                g.try_add_batch([t])?;
            }
            if next == g.len() {
                break;
            }
            if next == end {
                end = g.len();
                depth += 1;
                iterations = iterations.max(depth);
            }
            fact = g.triple(next);
            next += 1;
        }
        Ok(())
    };
    let mut failure = None;
    base.for_each_metered(None, None, None, &mut |_| check(), |t| match propagate(t) {
        Ok(()) => true,
        Err(e) => {
            failure = Some(e);
            false
        }
    })?;
    if let Some(e) = failure {
        return Err(e);
    }
    check()?;
    Ok(Outcome {
        iterations,
        closure: Default::default(),
    })
}
