//! Triple-protection fixtures shared by MCP auth router tests.

use super::{hash_password_with, tok};
use crate::auth::token_hash;

pub(crate) const DATA: &str = r#"@prefix ex: <http://ex/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:alice ex:salary 100 ; ex:name "Alice" ; rdfs:label "alice fox" .
ex:bob a ex:InPatient ; ex:name "Bob" ; rdfs:label "bob fox" .
ex:InPatient rdfs:subClassOf ex:Patient .
ex:d1 a ex:Doc ; ex:owner "tcarol" ; ex:title "carol's" ; rdfs:label "carol fox" .
ex:d2 a ex:Doc ; ex:owner "dave" ; ex:title "dave's" ; rdfs:label "dave fox" .
"#;

pub(crate) fn users() -> String {
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    format!(
        r#"
[[protections]]
name = "salaries"
dataset = "hr"
predicates = ["http://ex/salary"]

[[protections]]
name = "patients"
dataset = "hr"
classes = ["http://ex/Patient"]

[[protections]]
name = "docs"
dataset = "hr"
classes = ["http://ex/Doc"]
pattern = "?s ex:owner ?user"
prefixes = {{ ex = "http://ex/" }}

[roles.hr]
datasets = {{ hr = "write" }}
[[roles.hr.grants]]
dataset = "hr"
level = "write"
lifts = ["salaries"]

[roles.doctor]
[[roles.doctor.grants]]
dataset = "hr"
level = "read"
lifts = ["patients"]

[[users]]
name = "tadmin"
password = "{tadmin}"
datasets = {{ hr = "admin" }}

[[users]]
name = "tstaff"
password = "{tstaff}"
datasets = {{ hr = "write" }}

[[users]]
name = "thr"
password = "{thr}"
roles = ["hr"]

[[users]]
name = "tdoc"
password = "{tdoc}"
roles = ["doctor"]
datasets = {{ hr = "read" }}

[[users]]
name = "tcarol"
password = "{tcarol}"
datasets = {{ hr = "read" }}

[[tokens]]
name = "tcarol"
hash = "{token}"
datasets = {{ hr = "read" }}
"#,
        token = token_hash(&tok('W')),
        tadmin = h("tadmin-pw"),
        tstaff = h("tstaff-pw"),
        thr = h("thr-pw"),
        tdoc = h("tdoc-pw"),
        tcarol = h("tcarol-pw"),
    )
}
