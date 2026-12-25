//! The plan of `EXPLAIN` and `PROFILE` as a Bolt value (spec F29 §7.1).

use sparkles::sparql::PlanInfo;
use sparkles_bolt::Value;
use sparkles_bolt::status::entries;

/// The most levels of a plan that a client gets. It reads them by recursion.
const LEVELS: usize = 60;

/// A plan with the generated query. A profile has the rows of each operator. Database
/// hits are not measured, so the plan has none.
pub(super) fn plan(info: &PlanInfo, profile: bool, sparql: String, algebra: String) -> Value {
    let mut root = operator(info, profile, 1);
    if let Value::Dictionary(members) = &mut root
        && let Some((_, Value::Dictionary(args))) = members.iter_mut().find(|(k, _)| &**k == "args")
    {
        args.push(("sparql".into(), Value::string(sparql)));
        args.push(("algebra".into(), Value::string(algebra)));
    }
    root
}

fn operator(info: &PlanInfo, profile: bool, level: usize) -> Value {
    let mut args = vec![
        ("Details".into(), Value::string(&*info.description)),
        ("EstimatedRows".into(), Value::Float(info.estimated_rows)),
    ];
    let children = if level < LEVELS {
        info.children
            .iter()
            .map(|c| operator(c, profile, level + 1))
            .collect()
    } else {
        if !info.children.is_empty() {
            args.push(("Truncated".into(), Value::Boolean(true)));
        }
        Vec::new()
    };
    if profile {
        args.push(("Time".into(), Value::Float(info.time_ms)));
    }
    let columns = info.columns.iter().map(|c| Value::string(&**c)).collect();
    let node = entries([
        ("operatorType", Value::string(&*info.operator)),
        ("identifiers", Value::List(columns)),
        ("args", Value::Dictionary(args)),
        ("children", Value::List(children)),
    ]);
    match node {
        Value::Dictionary(mut members) if profile => {
            members.push(("rows".into(), Value::Integer(info.actual_rows)));
            Value::Dictionary(members)
        }
        node => node,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deep_plan_is_cut() {
        let mut info = PlanInfo::default();
        for _ in 0..200 {
            info = PlanInfo {
                children: vec![info],
                ..Default::default()
            };
        }
        let mut v = plan(&info, true, "q".into(), "a".into());
        let mut levels = 0;
        loop {
            let Value::Dictionary(members) = v else {
                panic!("an operator is a dictionary");
            };
            levels += 1;
            let children = members.into_iter().find(|(k, _)| &**k == "children");
            let Some((_, Value::List(mut children))) = children else {
                panic!("an operator has children");
            };
            match children.pop() {
                Some(c) => v = c,
                None => break,
            }
        }
        assert_eq!(levels, LEVELS);
    }
}
