//! Consolidated integration test harness.

#[allow(dead_code)]
#[path = "../../examples/common/lubm.rs"]
mod lubm;

mod demand_lubm;
mod demand_reuse;
mod diagnostics;
mod explain;
mod geosparql;
mod hybrid_rules;
mod incremental;
mod inputs;
mod inspect;
mod owl_rl_chains_keys;
mod owl_rl_literal_values;
mod owl_rl_rules;
mod parse_identity;
mod ql_rewrite;
mod reasoner;
mod rule_programs;
mod shacl_af;
mod w3c_owl_ql;
mod witnesses;
