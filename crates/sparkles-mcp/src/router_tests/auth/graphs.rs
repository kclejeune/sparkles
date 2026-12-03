//! Graph-level grant fixtures shared by MCP auth router tests.

use super::hash_password_with;

pub(crate) const DATA: &str = r#"@prefix ex: <http://ex/> .
ex:d ex:p "default fox" .
<http://ex/a/1> { ex:a1 ex:p "alpha fox" . ex:a1 ex:q ex:d . }
<http://ex/a/2> { ex:a2 ex:p "alpha two" . }
<http://ex/b/1> { ex:b1 ex:p "secret fox" . ex:b1 ex:q ex:a1 . ex:a1 ex:q ex:b1 . }
"#;

pub(crate) fn users() -> String {
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    format!(
        r#"
[[users]]
name = "gfull"
password = "{gfull}"
datasets = {{ graphs = "write" }}

[[users]]
name = "gra"
password = "{gra}"
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["http://ex/a/*"]

[[users]]
name = "grad"
password = "{grad}"
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["urn:x-arq:DefaultGraph", "http://ex/a/*"]
[[users.grants]]
dataset = "graphs"
level = "write"
graphs = ["http://ex/a/1"]

[[users]]
name = "gep"
password = "{gep}"
[[users.grants]]
dataset = "graphs"
level = "read"
endpoints = ["gsp-r"]

[[users]]
name = "gupd"
password = "{gupd}"
[[users.grants]]
dataset = "graphs"
level = "write"
endpoints = ["update"]

[[users]]
name = "gmix"
password = "{gmix}"
[[users.grants]]
dataset = "graphs"
level = "read"
endpoints = ["query"]
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["http://ex/a/1"]
endpoints = ["gsp-r", "info"]
"#,
        gfull = h("gfull-pw"),
        gra = h("gra-pw"),
        grad = h("grad-pw"),
        gep = h("gep-pw"),
        gmix = h("gmix-pw"),
        gupd = h("gupd-pw"),
    )
}
