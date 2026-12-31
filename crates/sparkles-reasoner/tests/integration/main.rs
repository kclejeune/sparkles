//! Consolidated integration test harness.

#[allow(dead_code)]
#[path = "../../examples/common/lubm.rs"]
mod lubm;

mod compact_sym_trans;
mod demand;
mod demand_lubm;
mod demand_reuse;
mod derived_layer;
mod diagnostics;
mod explain;
mod explain_demand;
mod geosparql;
mod hybrid_rules;
mod incremental;
mod inputs;
mod inspect;
mod maintained_derivation;
mod owl_rl_chains_keys;
mod owl_rl_literal_values;
mod owl_rl_rules;
mod parse_identity;
mod ql_rewrite;
mod reasoner;
mod reasoner_proptest_diff;
mod rule_programs;
mod shacl_af;
mod swrl;
mod w3c_owl_ql;
mod witnesses;
