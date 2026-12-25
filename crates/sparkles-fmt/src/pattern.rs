//! The pattern of a SPARQL query, for the visual query builder of spec U08: the query's
//! graph pattern read from the lossless syntax tree, with the byte range of every part, and
//! the classification of §4.1 that decides what the canvas may edit.
//!
//! The parts the canvas edits are triple patterns, `FILTER`s, one level of `OPTIONAL`,
//! `UNION` and nested groups, `GRAPH`, inline `VALUES` of one variable, and `MINUS` and
//! `FILTER NOT EXISTS` over a basic graph pattern. Everything else is a [`Locked`] block,
//! whose text the canvas never writes into. The classification is done here, from the
//! tree, so that the browser module and the Rust tests agree on it.
//!
//! The answer is total over queries ([`pattern`] gives a pattern for every query the
//! lossless parser accepts, even if all of it is locked), and the items of a group cover
//! its tokens: every significant token between a group's braces is in exactly one item,
//! apart from the `.` tokens that separate items and the `UNION` keywords between the
//! branches of a union.

use crate::FormatError;
use crate::lex::{LexMode, TokenKind, lex};
use crate::sparql::Unit;
use crate::sparql::keywords::Kw;
use crate::syntax::NodeKind as K;
use crate::tree::{Element, NodeId, TokenId, Tree};
use std::collections::HashMap;
use std::ops::Range;

/// The query form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Select,
    Ask,
    Construct,
    Describe,
}

impl Form {
    pub fn name(self) -> &'static str {
        match self {
            Form::Select => "select",
            Form::Ask => "ask",
            Form::Construct => "construct",
            Form::Describe => "describe",
        }
    }
}

/// A `PREFIX` declaration; `prefix` is the label without its colon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefix {
    pub prefix: String,
    pub iri: String,
    pub range: Range<usize>,
}

/// The `SELECT` clause. `locked` when an item is an expression or the clause says
/// `REDUCED`, which the canvas does not edit; `vars` then still lists every projected
/// name, aliases included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Projection {
    pub vars: Vec<String>,
    pub star: bool,
    pub distinct: bool,
    pub locked: bool,
    pub range: Range<usize>,
    /// the `SELECT` keyword
    pub keyword: Range<usize>,
    /// the `DISTINCT` (or `REDUCED`) keyword and the `*`, when present
    pub distinct_range: Option<Range<usize>>,
    pub star_range: Option<Range<usize>>,
    /// the items of the projection in order: a plain variable, or an expression
    /// `(… AS ?v)`, with the range of the whole item
    pub items: Vec<ProjectionItem>,
}

/// One item of a `SELECT` clause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionItem {
    pub var: String,
    /// whether it is `(expression AS ?v)` rather than a plain variable
    pub expression: bool,
    pub range: Range<usize>,
    /// every variable token of the item
    pub var_refs: Vec<VarRef>,
}

/// One occurrence of a variable: its name and the range of its token, `?` included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VarRef {
    pub name: String,
    pub range: Range<usize>,
}

/// `LIMIT` or `OFFSET` and its number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Number {
    pub value: u64,
    pub range: Range<usize>,
}

/// The pattern of one query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    pub form: Form,
    /// the last `BASE` of the prologue, resolved against the ones before it
    pub base: Option<String>,
    pub prefixes: Vec<Prefix>,
    /// the `WHERE` group; `None` only for a `DESCRIBE` without one
    pub root: Option<Group>,
    /// the `SELECT` clause (`None` for the other forms)
    pub projection: Option<Projection>,
    pub limit: Option<Number>,
    pub offset: Option<Number>,
    /// `GROUP BY`, `HAVING`, `ORDER BY` and a trailing `VALUES`, in source order
    pub modifiers: Vec<Locked>,
    /// the locked parts outside the `WHERE` group: `FROM` clauses, a `CONSTRUCT`
    /// template, the terms of `DESCRIBE`
    pub locked: Vec<Locked>,
    /// where the query form starts, after the prologue
    pub query_start: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupKind {
    /// the `WHERE` group
    Group,
    /// an `OPTIONAL` the canvas edits
    Optional,
    /// a `GRAPH` with an IRI or a variable
    Graph,
    /// a `UNION`, or a nested group, which is a union of one branch: its items are its
    /// branches
    Union,
    /// one branch of a [`GroupKind::Union`]
    UnionBranch,
    /// a `MINUS` over a basic graph pattern
    Minus,
    /// a `FILTER NOT EXISTS` over a basic graph pattern
    NotExists,
}

impl GroupKind {
    pub fn name(self) -> &'static str {
        match self {
            GroupKind::Group => "group",
            GroupKind::Optional => "optional",
            GroupKind::Graph => "graph",
            GroupKind::Union => "union",
            GroupKind::UnionBranch => "union-branch",
            GroupKind::Minus => "minus",
            GroupKind::NotExists => "not-exists",
        }
    }
}

/// A group graph pattern: its whole range (from the keyword of an `OPTIONAL`, `GRAPH`,
/// `MINUS` or `FILTER NOT EXISTS`, and from the brace of a union's branch), the range
/// between its braces, and its items in source order. A union has no braces of its own, so
/// its `inner` is its whole range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub kind: GroupKind,
    pub range: Range<usize>,
    pub inner: Range<usize>,
    pub items: Vec<Item>,
    /// the IRI or variable of a `GRAPH`
    pub graph: Option<Term>,
    /// the `UNION` keyword before a branch, for every branch but the first
    pub keyword: Option<Range<usize>>,
    /// the `.` token that follows the group in the group around it, if any
    pub dot: Option<Range<usize>>,
}

/// The most terms an inline `VALUES` holds before the canvas locks it (§4.1).
pub const MAX_VALUES: usize = 1000;

/// An inline `VALUES` of one variable, over at most [`MAX_VALUES`] IRIs and literals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Values {
    pub var: String,
    /// the variable's token
    pub var_range: Range<usize>,
    /// whether it is written `VALUES (?x) { (…) }`, with brackets around each term
    pub rows: bool,
    /// the terms in order; the range of a term covers its brackets
    pub terms: Vec<Term>,
    pub text: String,
    pub range: Range<usize>,
    /// between the braces of its data
    pub inner: Range<usize>,
    /// the `.` token that follows it in its group, if any
    pub dot: Option<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Triple(Triple),
    Filter(Filter),
    Group(Group),
    Values(Values),
    Locked(Locked),
}

impl Item {
    /// The item's range: for a triple, its statement's.
    pub fn range(&self) -> Range<usize> {
        match self {
            Item::Triple(t) => t.range.clone(),
            Item::Filter(f) => f.range.clone(),
            Item::Group(g) => g.range.clone(),
            Item::Values(v) => v.range.clone(),
            Item::Locked(l) => l.range.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermKind {
    Var,
    Iri,
    /// a labelled blank node
    BNode,
    Literal,
}

impl TermKind {
    pub fn name(self) -> &'static str {
        match self {
            TermKind::Var => "var",
            TermKind::Iri => "iri",
            TermKind::BNode => "bnode",
            TermKind::Literal => "literal",
        }
    }
}

/// A subject or object. `value` is the variable's name without `?` or `$`, the full
/// IRI (a prefixed name expanded by the query's declarations, else as written), the
/// blank node's label, or a literal as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Term {
    pub kind: TermKind,
    pub text: String,
    pub value: String,
    pub range: Range<usize>,
}

/// A simple property path (§4.1): IRIs, `^p`, `p+`, `p*`, `p?`, `p{n,m}`, and sequences
/// or alternatives of IRIs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Path {
    Iri {
        text: String,
        iri: String,
    },
    Seq(Vec<Path>),
    Alt(Vec<Path>),
    Inv(Box<Path>),
    /// `op` is `?`, `*`, `+` or a range such as `{1,3}`
    Mod {
        op: String,
        item: Box<Path>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PredKind {
    /// an IRI, a prefixed name or `a`
    Iri,
    Var,
    Path,
}

impl PredKind {
    pub fn name(self) -> &'static str {
        match self {
            PredKind::Iri => "iri",
            PredKind::Var => "var",
            PredKind::Path => "path",
        }
    }
}

/// A predicate. `value` is the full IRI (`a` is `rdf:type`), the variable's name, or the
/// path's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pred {
    pub kind: PredKind,
    pub text: String,
    pub value: String,
    pub path: Option<Path>,
    pub range: Range<usize>,
}

/// One triple pattern. A statement with `;` or `,` gives a triple per object, each with
/// the ranges of its own predicate and object. `range` is the whole statement's, `stmt`
/// numbers the statements of the query, `entry` and `object` place the triple in its
/// statement, `entry_range` is its property list entry (with the `;`s after it) and
/// `object_range` its object (with the `,` after it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Triple {
    pub s: Term,
    pub p: Pred,
    pub o: Term,
    pub range: Range<usize>,
    pub stmt: usize,
    pub entry: usize,
    pub object: usize,
    pub entry_range: Range<usize>,
    pub object_range: Range<usize>,
}

/// A filter the canvas understands: one variable compared with constants. `op` is one
/// of `=`, `!=`, `<`, `<=`, `>`, `>=` (the variable on the left), `contains`,
/// `strstarts`, `strends`, `regex`, `langmatches`, `bound`, `isIRI` and `isLiteral`;
/// `args` are the constants as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterForm {
    pub op: String,
    pub var: String,
    pub args: Vec<String>,
}

/// A `FILTER`: its form when the canvas understands it (else a locked chip), the
/// variables it mentions, and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub form: Option<FilterForm>,
    pub vars: Vec<String>,
    /// every variable token in the filter, for a rename
    pub var_refs: Vec<VarRef>,
    pub text: String,
    pub range: Range<usize>,
    /// the `.` token that follows the filter in its group, if any
    pub dot: Option<Range<usize>>,
}

/// A part of the query the canvas never writes into: its kind (`BIND`, `MINUS`,
/// `SERVICE`, `subquery`, `triples` and so on), the variables it shares, and its text,
/// which is exactly the source at `range`. The range runs to the end of a comment on the
/// same line as the block's last token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    pub kind: String,
    pub vars: Vec<String>,
    /// the variables the block binds for the rest of its group: the target of a `BIND`
    /// or `LET`, the variables of `VALUES`, a subquery's projection, and what the parts of
    /// a group, `OPTIONAL`, `UNION`, `GRAPH`, `SERVICE`, `LATERAL` or locked statement bind,
    /// which leaves out the variables of a filter or a `MINUS` and those a subquery hides;
    /// none for `MINUS`, the modifiers and the clauses outside the `WHERE` group
    pub binds: Vec<String>,
    /// every variable token in the block, for a rename the person confirms
    pub var_refs: Vec<VarRef>,
    pub text: String,
    pub range: Range<usize>,
    /// the end of the block's last token, before a trailing comment
    pub end: usize,
    /// the `.` token that follows the block in its group, if any (a triples statement
    /// holds its own)
    pub dot: Option<Range<usize>>,
}

/// Why there is no pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatternError {
    /// the text does not parse; `line` and `column` are 1-based, the column in
    /// characters
    Syntax {
        message: String,
        line: u32,
        column: u32,
    },
    /// the text is an update request, which the builder does not draw
    Update,
}

/// The pattern of `text`, a SPARQL query.
pub fn pattern(text: &str) -> Result<Pattern, PatternError> {
    let tokens = lex(text, LexMode::Sparql);
    let syntax = |e: FormatError| match e {
        FormatError::Syntax {
            message,
            line,
            column,
            ..
        }
        | FormatError::Unsupported {
            message,
            line,
            column,
        } => PatternError::Syntax {
            message,
            line,
            column,
        },
        other => PatternError::Syntax {
            message: other.to_string(),
            line: 1,
            column: 1,
        },
    };
    crate::sparql::nesting(text, &tokens).map_err(syntax)?;
    let unit = crate::check::sparql_unit(text, &tokens);
    if unit == Some(Unit::Update) {
        return Err(PatternError::Update);
    }
    let tree = match crate::sparql::parse::parse(text, tokens.clone(), Unit::Query) {
        Ok(t) => t,
        Err(e) => {
            if unit.is_none()
                && crate::sparql::parse::parse(text, tokens.clone(), Unit::Update).is_ok()
            {
                return Err(PatternError::Update);
            }
            // the reference parser's message is the one the server would give
            return Err(syntax(
                crate::check::sparql_reference(text, &tokens)
                    .err()
                    .unwrap_or(e),
            ));
        }
    };
    Ok(Reader::new(&tree).query())
}

/// Whether the server's parser accepts `text` as a query, with the checks the lossless
/// parser leaves out, such as the scope of variables. A prefix the query uses without
/// declaring it passes, as the query page declares it when it runs the query. The
/// builder checks every canvas edit with this before it applies one.
pub fn check(text: &str) -> Result<(), PatternError> {
    let tokens = lex(text, LexMode::Sparql);
    let r = crate::sparql::nesting(text, &tokens)
        .and_then(|()| crate::check::sparql_reference(text, &tokens));
    match r {
        Ok(r) if r.unit == Unit::Update => Err(PatternError::Update),
        Ok(_) => Ok(()),
        Err(FormatError::Syntax {
            message,
            line,
            column,
            ..
        })
        | Err(FormatError::Unsupported {
            message,
            line,
            column,
        }) => Err(PatternError::Syntax {
            message,
            line,
            column,
        }),
        Err(other) => Err(PatternError::Syntax {
            message: other.to_string(),
            line: 1,
            column: 1,
        }),
    }
}

/// Where an element sits, which decides whether the canvas edits it.
#[derive(Clone, Copy)]
struct Scope {
    kind: GroupKind,
    in_union: bool,
    in_graph: bool,
}

impl Scope {
    /// Whether the group holds the whole subset, where an `OPTIONAL`, a `MINUS` and a
    /// `FILTER NOT EXISTS` hold only part of it.
    fn full(self) -> bool {
        matches!(
            self.kind,
            GroupKind::Group | GroupKind::Graph | GroupKind::UnionBranch
        )
    }

    fn enter(self, kind: GroupKind) -> Scope {
        Scope {
            kind,
            in_union: self.in_union || kind == GroupKind::Union,
            in_graph: self.in_graph || kind == GroupKind::Graph,
        }
    }
}

struct Reader<'t, 's> {
    tree: &'t Tree<'s>,
    prefixes: HashMap<String, String>,
    base: Option<String>,
    stmt: usize,
}

impl<'t, 's> Reader<'t, 's> {
    fn new(tree: &'t Tree<'s>) -> Self {
        Reader {
            tree,
            prefixes: HashMap::new(),
            base: None,
            stmt: 0,
        }
    }

    fn query(mut self) -> Pattern {
        let t = self.tree;
        let unit = t.root();
        let mut prefixes = Vec::new();
        let mut query = None;
        for n in t.child_nodes(unit) {
            match t.kind(n) {
                K::Prologue => {
                    for d in t.child_nodes(n) {
                        let toks = self.tokens(d);
                        if t.kind(d) == K::BaseDecl {
                            // in source order, each against the one before
                            if let Some(iri) = toks.get(1) {
                                self.base = Some(self.resolve(&iri_inner(t.token_text(*iri))));
                            }
                            continue;
                        }
                        if t.kind(d) != K::PrefixDecl {
                            continue;
                        }
                        let (Some(ns), Some(iri)) = (toks.get(1), toks.get(2)) else {
                            continue;
                        };
                        let label = t.token_text(*ns);
                        let iri = self.resolve(&iri_inner(t.token_text(*iri)));
                        self.prefixes.insert(label.to_string(), iri.clone());
                        prefixes.push(Prefix {
                            prefix: label.trim_end_matches(':').to_string(),
                            iri,
                            range: t.range(d),
                        });
                    }
                }
                _ => query = Some(n),
            }
        }
        let q = query.expect("a query unit holds a query");
        let form = match t.kind(q) {
            K::SelectQuery => Form::Select,
            K::AskQuery => Form::Ask,
            K::ConstructQuery => Form::Construct,
            _ => Form::Describe,
        };
        let mut p = Pattern {
            form,
            base: self.base.clone(),
            prefixes,
            root: None,
            projection: None,
            limit: None,
            offset: None,
            modifiers: Vec::new(),
            locked: Vec::new(),
            query_start: t.range(q).start,
        };
        for n in t.child_nodes(q) {
            match t.kind(n) {
                K::SelectClause => p.projection = Some(self.projection(n)),
                K::ConstructTemplate => p.locked.push(self.locked(n, "CONSTRUCT")),
                K::DescribeClause => p.locked.push(self.locked(n, "DESCRIBE")),
                K::DatasetClause => p.locked.push(self.locked(n, "FROM")),
                K::WhereClause => {
                    if let Some(g) = t
                        .child_nodes(n)
                        .find(|&g| t.kind(g) == K::GroupGraphPattern)
                    {
                        let scope = Scope {
                            kind: GroupKind::Group,
                            in_union: false,
                            in_graph: false,
                        };
                        p.root = Some(self.group(g, scope, t.range(g)));
                    }
                }
                K::GroupBy => p.modifiers.push(self.locked(n, "GROUP BY")),
                K::Having => p.modifiers.push(self.locked(n, "HAVING")),
                K::OrderBy => p.modifiers.push(self.locked(n, "ORDER BY")),
                K::ValuesClause => p.modifiers.push(self.locked(n, "VALUES")),
                K::Limit | K::Offset => {
                    let number = self
                        .tokens(n)
                        .get(1)
                        .and_then(|&v| t.token_text(v).parse::<u64>().ok());
                    match (number, t.kind(n)) {
                        (Some(value), K::Limit) => {
                            p.limit = Some(Number {
                                value,
                                range: t.range(n),
                            })
                        }
                        (Some(value), _) => {
                            p.offset = Some(Number {
                                value,
                                range: t.range(n),
                            })
                        }
                        // a number beyond 2⁶⁴: kept as written
                        (None, K::Limit) => p.modifiers.push(self.locked(n, "LIMIT")),
                        (None, _) => p.modifiers.push(self.locked(n, "OFFSET")),
                    }
                }
                _ => {}
            }
        }
        p
    }

    /// An IRI resolved against the `BASE` in effect (as written when there is none, or it
    /// does not resolve).
    fn resolve(&self, iri: &str) -> String {
        match &self.base {
            Some(base) => oxiri::Iri::parse(base.as_str())
                .ok()
                .and_then(|b| b.resolve(iri).ok())
                .map_or_else(|| iri.to_string(), |r| r.into_inner()),
            None => iri.to_string(),
        }
    }

    /// The significant tokens of `n`'s subtree, in order.
    fn tokens(&self, n: NodeId) -> Vec<TokenId> {
        let mut out = Vec::new();
        self.collect_tokens(n, &mut out);
        out
    }

    fn collect_tokens(&self, n: NodeId, out: &mut Vec<TokenId>) {
        for e in self.tree.children(n) {
            match *e {
                Element::Token(t) => out.push(t),
                Element::Node(c) => self.collect_tokens(c, out),
            }
        }
    }

    /// The names of the variables in `n`, each once, in order.
    fn vars(&self, n: NodeId) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for tok in self.tokens(n) {
            if matches!(self.tree.token_kind(tok), TokenKind::Var1 | TokenKind::Var2) {
                let name = self.tree.token_text(tok)[1..].to_string();
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        out
    }

    fn projection(&self, n: NodeId) -> Projection {
        let t = self.tree;
        let mut pr = Projection {
            vars: Vec::new(),
            star: false,
            distinct: false,
            locked: false,
            range: t.range(n),
            keyword: t.range(n).start..t.range(n).start,
            distinct_range: None,
            star_range: None,
            items: Vec::new(),
        };
        for e in t.children(n) {
            match *e {
                Element::Token(tok) => match t.token_kind(tok) {
                    TokenKind::Star => {
                        pr.star = true;
                        pr.star_range = Some(t.token(tok).range());
                    }
                    TokenKind::Kw(Kw::Select) => pr.keyword = t.token(tok).range(),
                    TokenKind::Kw(Kw::Distinct) => {
                        pr.distinct = true;
                        pr.distinct_range = Some(t.token(tok).range());
                    }
                    TokenKind::Kw(Kw::Reduced) => {
                        pr.locked = true;
                        pr.distinct_range = Some(t.token(tok).range());
                    }
                    _ => {}
                },
                Element::Node(item) => {
                    let toks = self.tokens(item);
                    if toks.len() > 1 {
                        pr.locked = true;
                    }
                    // a plain variable, or the variable after AS
                    if let Some(&v) = toks
                        .iter()
                        .rev()
                        .find(|&&v| matches!(t.token_kind(v), TokenKind::Var1 | TokenKind::Var2))
                    {
                        let var = t.token_text(v)[1..].to_string();
                        pr.items.push(ProjectionItem {
                            var: var.clone(),
                            expression: toks.len() > 1,
                            range: t.range(item),
                            var_refs: self.var_refs(item),
                        });
                        pr.vars.push(var);
                    }
                }
            }
        }
        pr
    }

    /// Every variable token of `n`, in order.
    fn var_refs(&self, n: NodeId) -> Vec<VarRef> {
        let t = self.tree;
        self.tokens(n)
            .into_iter()
            .filter(|&v| matches!(t.token_kind(v), TokenKind::Var1 | TokenKind::Var2))
            .map(|v| VarRef {
                name: t.token_text(v)[1..].to_string(),
                range: t.token(v).range(),
            })
            .collect()
    }

    /// The variables a locked block of `kind` over `n` binds for the rest of its group.
    fn binds(&self, n: NodeId, kind: &str) -> Vec<String> {
        let mut out = Vec::new();
        if !matches!(
            kind,
            "ORDER BY"
                | "GROUP BY"
                | "HAVING"
                | "LIMIT"
                | "OFFSET"
                | "CONSTRUCT"
                | "DESCRIBE"
                | "FROM"
        ) {
            self.bound(n, &mut out);
        }
        out
    }

    /// The variables the pattern `n` gives its solutions, each once, onto `out`.
    fn bound(&self, n: NodeId, out: &mut Vec<String>) {
        let t = self.tree;
        let mut add = |vars: Vec<String>| {
            for v in vars {
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        };
        match t.kind(n) {
            K::Filter | K::Minus | K::SemiJoin | K::AntiJoin | K::ExistsElement => {}
            // the variables after the last `AS`, since the expression may hold a subquery
            K::Bind | K::Unfold => {
                let toks = self.tokens(n);
                let at = toks
                    .iter()
                    .rposition(|&k| t.token_kind(k) == TokenKind::Kw(Kw::As))
                    .map_or(toks.len(), |i| i + 1);
                add(toks[at..]
                    .iter()
                    .filter(|&&k| matches!(t.token_kind(k), TokenKind::Var1 | TokenKind::Var2))
                    .map(|&k| t.token_text(k)[1..].to_string())
                    .collect());
            }
            K::Let => add(self.vars(n).into_iter().take(1).collect()),
            K::SubSelect => {
                let select = t.child_nodes(n).find(|&c| t.kind(c) == K::SelectClause);
                match select.map(|c| self.projection(c)) {
                    Some(pr) if !pr.star => add(pr.vars),
                    _ => {
                        for c in t.child_nodes(n) {
                            if matches!(
                                t.kind(c),
                                K::WhereClause | K::GroupGraphPattern | K::ValuesClause
                            ) {
                                self.bound(c, out);
                            }
                        }
                    }
                }
            }
            _ => {
                for e in t.children(n) {
                    match *e {
                        Element::Token(k) => {
                            if matches!(t.token_kind(k), TokenKind::Var1 | TokenKind::Var2) {
                                let name = t.token_text(k)[1..].to_string();
                                if !out.contains(&name) {
                                    out.push(name);
                                }
                            }
                        }
                        Element::Node(c) => self.bound(c, out),
                    }
                }
            }
        }
    }

    /// A locked block over node `n`, to the end of a comment on the line of its last
    /// token.
    fn locked(&self, n: NodeId, kind: &str) -> Locked {
        let range = self.with_comment(self.tree.range(n));
        self.locked_range(n, kind, range)
    }

    fn locked_range(&self, n: NodeId, kind: &str, range: Range<usize>) -> Locked {
        let vars = if kind == "subquery" {
            self.subquery_vars(n)
        } else {
            self.vars(n)
        };
        Locked {
            kind: kind.to_string(),
            binds: self.binds(n, kind),
            var_refs: self.var_refs(n),
            vars,
            text: self.tree.src[range.clone()].to_string(),
            end: self.tree.range(n).end,
            range,
            dot: None,
        }
    }

    /// The variables a subquery shares with its group: its projection, or every variable
    /// for `SELECT *`.
    fn subquery_vars(&self, n: NodeId) -> Vec<String> {
        let t = self.tree;
        // `{ SELECT … }` is a union of one branch around a group around the subquery
        let mut sub = Some(n);
        while let Some(s) = sub
            && t.kind(s) != K::SubSelect
        {
            sub = t.child_nodes(s).next();
        }
        if let Some(sub) = sub
            && let Some(sel) = t.child_nodes(sub).find(|&c| t.kind(c) == K::SelectClause)
        {
            let pr = self.projection(sel);
            if !pr.star {
                return pr.vars;
            }
        }
        self.vars(n)
    }

    /// `range` extended over spaces and a `#` comment that end its line.
    fn with_comment(&self, range: Range<usize>) -> Range<usize> {
        let src = self.tree.src;
        let rest = &src[range.end..];
        let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        if rest[spaces..].starts_with('#') {
            let line = rest[spaces..]
                .find(['\n', '\r'])
                .map_or(rest.len(), |i| i + spaces);
            range.start..range.end + line
        } else {
            range
        }
    }

    /// The group `g` (a `GroupGraphPattern`), whose range is `range`.
    fn group(&mut self, g: NodeId, scope: Scope, range: Range<usize>) -> Group {
        let t = self.tree;
        let toks = self.tokens(g);
        let inner = match (toks.first(), toks.last()) {
            (Some(&a), Some(&b)) if toks.len() >= 2 => t.token(a).end()..t.token(b).start as usize,
            _ => range.clone(),
        };
        let mut items: Vec<Item> = Vec::new();
        for e in t.children(g) {
            match *e {
                Element::Node(c) => self.item(c, scope, &mut items),
                // the `.` after an element that is not a triples statement
                Element::Token(tok) if t.token_kind(tok) == TokenKind::Dot => {
                    let r = t.token(tok).range();
                    match items.last_mut() {
                        Some(Item::Group(x)) if x.dot.is_none() => x.dot = Some(r),
                        Some(Item::Filter(x)) if x.dot.is_none() => x.dot = Some(r),
                        Some(Item::Values(x)) if x.dot.is_none() => x.dot = Some(r),
                        Some(Item::Locked(x)) if x.dot.is_none() => x.dot = Some(r),
                        _ => {}
                    }
                }
                Element::Token(_) => {}
            }
        }
        Group {
            kind: scope.kind,
            range,
            inner,
            items,
            graph: None,
            keyword: None,
            dot: None,
        }
    }

    /// The first `GroupGraphPattern` child of `n`.
    fn group_of(&self, n: NodeId) -> Option<NodeId> {
        let t = self.tree;
        t.child_nodes(n)
            .find(|&g| t.kind(g) == K::GroupGraphPattern)
    }

    /// Whether the group `g` is a subquery.
    fn is_subquery(&self, g: NodeId) -> bool {
        let t = self.tree;
        t.child_nodes(g).any(|n| t.kind(n) == K::SubSelect)
    }

    /// The union `c`, unless a branch is a subquery.
    fn union(&mut self, c: NodeId, scope: Scope) -> Option<Group> {
        let t = self.tree;
        let branches = t
            .child_nodes(c)
            .map(|b| self.group_of(b).filter(|&g| !self.is_subquery(g)))
            .collect::<Option<Vec<NodeId>>>()?;
        let range = t.range(c);
        let inside = scope.enter(GroupKind::Union).enter(GroupKind::UnionBranch);
        let items = t
            .child_nodes(c)
            .zip(branches)
            .map(|(b, g)| {
                let mut branch = self.group(g, inside, t.range(g));
                branch.keyword = t.children(b).iter().find_map(|e| match *e {
                    Element::Token(k) => Some(t.token(k).range()),
                    Element::Node(_) => None,
                });
                Item::Group(branch)
            })
            .collect();
        Some(Group {
            kind: GroupKind::Union,
            inner: range.clone(),
            range,
            items,
            graph: None,
            keyword: None,
            dot: None,
        })
    }

    /// The `GRAPH` `c`, unless it holds a subquery.
    fn graph(&mut self, c: NodeId, scope: Scope) -> Option<Group> {
        let t = self.tree;
        let g = self.group_of(c).filter(|&g| !self.is_subquery(g))?;
        let name = t
            .children(c)
            .iter()
            .filter_map(|e| match *e {
                Element::Token(k) => Some(k),
                Element::Node(_) => None,
            })
            .nth(1)?;
        let name = self.term(name, false)?;
        let mut group = self.group(g, scope.enter(GroupKind::Graph), t.range(c));
        group.graph = Some(name);
        Some(group)
    }

    /// The `MINUS` or `FILTER NOT EXISTS` `c` around the group `g`, when `g` is a basic
    /// graph pattern of the subset.
    fn negated(&mut self, c: NodeId, g: NodeId, kind: GroupKind, scope: Scope) -> Option<Group> {
        let t = self.tree;
        let basic = t.child_nodes(g).next().is_some() && self.holds_only(g, false);
        basic.then(|| self.group(g, scope.enter(kind), t.range(c)))
    }

    /// The group of `FILTER NOT EXISTS { … }`, through any brackets.
    fn not_exists(&self, f: NodeId) -> Option<NodeId> {
        let t = self.tree;
        let mut e = self.single(f)?;
        while let Element::Node(n) = e {
            match t.kind(n) {
                K::Bracketed => e = self.single(n)?,
                K::NotExists => return self.group_of(n),
                _ => return None,
            }
        }
        None
    }

    /// The inline `VALUES` `c`, when it binds one variable to at most [`MAX_VALUES`] IRIs
    /// and literals.
    fn values(&self, c: NodeId) -> Option<Values> {
        let t = self.tree;
        let (mut var, mut open, mut close) = (None, None, None);
        let mut rows = false;
        let mut terms = Vec::new();
        for e in t.children(c) {
            match *e {
                Element::Token(k) => match t.token_kind(k) {
                    TokenKind::Var1 | TokenKind::Var2 if var.is_none() => var = Some(k),
                    TokenKind::Var1 | TokenKind::Var2 => return None,
                    TokenKind::LBrace => open = Some(t.token(k).end()),
                    TokenKind::RBrace => close = Some(t.token(k).start as usize),
                    _ => {}
                },
                Element::Node(n) => {
                    if terms.len() == MAX_VALUES {
                        return None;
                    }
                    let mut value = n;
                    if t.kind(n) == K::ValuesRow {
                        rows = true;
                        value = t.child_nodes(n).next()?;
                    }
                    let mut term = self.object(value)?;
                    term.range = t.range(n);
                    terms.push(term);
                }
            }
        }
        // an empty block says how it writes its rows by its variable alone
        rows |= self
            .tokens(c)
            .get(1)
            .is_some_and(|&k| t.token_kind(k) == TokenKind::LParen);
        let var = var?;
        let range = t.range(c);
        Some(Values {
            var: t.token_text(var)[1..].to_string(),
            var_range: t.token(var).range(),
            rows,
            terms,
            text: t.src[range.clone()].to_string(),
            range,
            inner: open?..close?,
            dot: None,
        })
    }

    /// One element of a group, classified, onto `out`: a statement of several triples
    /// gives an item per triple, all with the statement's range.
    fn item(&mut self, c: NodeId, scope: Scope, out: &mut Vec<Item>) {
        let t = self.tree;
        let item = match t.kind(c) {
            K::TriplesStmt => {
                let stmt = self.stmt;
                self.stmt += 1;
                match self.triples(c, stmt) {
                    Some(triples) if !triples.is_empty() => {
                        out.extend(triples.into_iter().map(Item::Triple));
                        return;
                    }
                    _ => Item::Locked(self.locked(c, "triples")),
                }
            }
            K::Filter => {
                let range = t.range(c);
                if scope.full()
                    && let Some(g) = self.not_exists(c)
                    && let Some(group) = self.negated(c, g, GroupKind::NotExists, scope)
                {
                    out.push(Item::Group(group));
                    return;
                }
                Item::Filter(Filter {
                    form: self.filter_form(c),
                    vars: self.vars(c),
                    var_refs: self.var_refs(c),
                    text: t.src[range.clone()].to_string(),
                    range,
                    dot: None,
                })
            }
            K::Optional => {
                match self.group_of(c) {
                    Some(g) if scope.full() && self.holds_only(g, true) => {
                        Item::Group(self.group(g, scope.enter(GroupKind::Optional), t.range(c)))
                    }
                    _ => {
                        // the statements inside still count
                        self.skip_statements(c);
                        Item::Locked(self.locked(c, "OPTIONAL"))
                    }
                }
            }
            kind => {
                if scope.full() {
                    let group = match kind {
                        K::Union if !scope.in_union => self.union(c, scope),
                        K::GraphPattern if !scope.in_graph => self.graph(c, scope),
                        K::Minus => self
                            .group_of(c)
                            .and_then(|g| self.negated(c, g, GroupKind::Minus, scope)),
                        _ => None,
                    };
                    if let Some(group) = group {
                        out.push(Item::Group(group));
                        return;
                    }
                    if kind == K::InlineValues
                        && let Some(values) = self.values(c)
                    {
                        out.push(Item::Values(values));
                        return;
                    }
                }
                self.skip_statements(c);
                let name = match kind {
                    K::Minus => "MINUS",
                    K::Union => {
                        let branches = t.child_nodes(c).count();
                        let sub = t
                            .child_nodes(c)
                            .next()
                            .and_then(|b| t.child_nodes(b).next())
                            .is_some_and(|g| t.child_nodes(g).any(|n| t.kind(n) == K::SubSelect));
                        match (branches, sub) {
                            (1, true) => "subquery",
                            (1, false) => "group",
                            _ => "UNION",
                        }
                    }
                    K::GraphPattern => "GRAPH",
                    K::Service => "SERVICE",
                    K::Bind => "BIND",
                    K::InlineValues => "VALUES",
                    K::Lateral => "LATERAL",
                    K::Let => "LET",
                    K::Unfold => "UNFOLD",
                    K::SemiJoin => "SEMIJOIN",
                    K::AntiJoin => "ANTIJOIN",
                    K::ExistsElement => "EXISTS",
                    K::SubSelect => "subquery",
                    _ => "other",
                };
                Item::Locked(self.locked(c, name))
            }
        };
        out.push(item);
    }

    /// Count the statements under a locked node, so that `stmt` numbers stay those of a
    /// walk over every statement.
    fn skip_statements(&mut self, n: NodeId) {
        let t = self.tree;
        for c in t.child_nodes(n) {
            if t.kind(c) == K::TriplesStmt {
                self.stmt += 1;
            }
            self.skip_statements(c);
        }
    }

    /// Whether a group holds only statements of the subset, and filters when `filters`.
    fn holds_only(&self, g: NodeId, filters: bool) -> bool {
        let t = self.tree;
        let mut probe = Reader {
            tree: t,
            prefixes: self.prefixes.clone(),
            base: self.base.clone(),
            stmt: 0,
        };
        t.child_nodes(g).all(|c| match t.kind(c) {
            K::TriplesStmt => probe.triples(c, 0).is_some_and(|v| !v.is_empty()),
            K::Filter => filters,
            _ => false,
        })
    }

    /// The triples of a statement, or `None` when any part of it is outside the subset.
    fn triples(&mut self, stmt: NodeId, id: usize) -> Option<Vec<Triple>> {
        let t = self.tree;
        let range = t.range(stmt);
        let mut subject = None;
        let mut out = Vec::new();
        let mut entry = 0;
        for e in t.children(stmt) {
            match *e {
                Element::Token(tok) if subject.is_none() => {
                    subject = Some(self.term(tok, false)?);
                }
                Element::Token(tok) if t.token_kind(tok) == TokenKind::Dot => {}
                Element::Token(_) => return None,
                Element::Node(n) if t.kind(n) == K::PropertyListEntry => {
                    let s = subject.clone()?;
                    let entry_range = t.range(n);
                    let mut pred = None;
                    let mut object = 0;
                    for pe in t.children(n) {
                        match *pe {
                            Element::Token(tok) if t.token_kind(tok) == TokenKind::Semicolon => {}
                            Element::Token(tok) if pred.is_none() => {
                                pred = Some(self.pred_token(tok)?);
                            }
                            Element::Node(path) if pred.is_none() => {
                                pred = Some(self.pred_path(path)?);
                            }
                            Element::Node(obj) if t.kind(obj) == K::Object => {
                                let o = self.object(obj)?;
                                out.push(Triple {
                                    s: s.clone(),
                                    p: pred.clone()?,
                                    o,
                                    range: range.clone(),
                                    stmt: id,
                                    entry,
                                    object,
                                    entry_range: entry_range.clone(),
                                    object_range: t.range(obj),
                                });
                                object += 1;
                            }
                            _ => return None,
                        }
                    }
                    entry += 1;
                }
                // a blank node property list, a collection, a reified triple, a literal
                // node or a triple term as the subject
                Element::Node(_) => return None,
            }
        }
        Some(out)
    }

    /// An `Object` or a `DataValue` node: a term, without reifiers or annotations.
    fn object(&self, obj: NodeId) -> Option<Term> {
        let t = self.tree;
        let mut term = None;
        for e in t.children(obj) {
            match *e {
                Element::Token(tok) if t.token_kind(tok) == TokenKind::Comma => {}
                Element::Token(tok) if term.is_none() => term = Some(self.term(tok, true)?),
                Element::Node(n) if term.is_none() && t.kind(n) == K::Literal => {
                    let range = t.range(n);
                    let text = t.src[range.clone()].to_string();
                    term = Some(Term {
                        kind: TermKind::Literal,
                        value: text.clone(),
                        text,
                        range,
                    });
                }
                _ => return None,
            }
        }
        term
    }

    /// A one-token subject or object; literals only as objects.
    fn term(&self, tok: TokenId, object: bool) -> Option<Term> {
        let t = self.tree;
        let token = t.token(tok);
        let text = t.token_text(tok).to_string();
        let range = token.range();
        let (kind, value) = match token.kind {
            TokenKind::Var1 | TokenKind::Var2 => (TermKind::Var, text[1..].to_string()),
            TokenKind::IriRef | TokenKind::PnameLn | TokenKind::PnameNs => {
                (TermKind::Iri, self.iri(&text, token.kind))
            }
            TokenKind::BlankNodeLabel => (TermKind::BNode, text[2..].to_string()),
            k if object
                && (k.is_string()
                    || k.is_number()
                    || matches!(k, TokenKind::Kw(Kw::True | Kw::False))) =>
            {
                (TermKind::Literal, text.clone())
            }
            _ => return None,
        };
        Some(Term {
            kind,
            text,
            value,
            range,
        })
    }

    /// The full IRI of an IRI token or prefixed name.
    fn iri(&self, text: &str, kind: TokenKind) -> String {
        match kind {
            TokenKind::IriRef => self.resolve(&iri_inner(text)),
            _ => {
                let colon = text.find(':').map_or(0, |i| i + 1);
                let (ns, local) = text.split_at(colon);
                match self.prefixes.get(ns) {
                    Some(base) => format!("{base}{}", unescape_local(local)),
                    None => text.to_string(),
                }
            }
        }
    }

    fn pred_token(&self, tok: TokenId) -> Option<Pred> {
        let t = self.tree;
        let token = t.token(tok);
        let text = t.token_text(tok).to_string();
        let range = token.range();
        let (kind, value) = match token.kind {
            TokenKind::Var1 | TokenKind::Var2 => (PredKind::Var, text[1..].to_string()),
            TokenKind::Kw(Kw::A) => (PredKind::Iri, RDF_TYPE.to_string()),
            TokenKind::IriRef | TokenKind::PnameLn | TokenKind::PnameNs => {
                (PredKind::Iri, self.iri(&text, token.kind))
            }
            _ => return None,
        };
        Some(Pred {
            kind,
            text,
            value,
            path: None,
            range,
        })
    }

    fn pred_path(&self, n: NodeId) -> Option<Pred> {
        let range = self.tree.range(n);
        let text = self.tree.src[range.clone()].to_string();
        let path = self.path(n, true)?;
        Some(Pred {
            kind: PredKind::Path,
            value: text.clone(),
            text,
            path: Some(path),
            range,
        })
    }

    /// A simple path, or `None`. `top` allows a sequence or an alternative.
    fn path(&self, n: NodeId, top: bool) -> Option<Path> {
        let t = self.tree;
        let elements = t.children(n);
        match t.kind(n) {
            K::PathSequence | K::PathAlternative if top => {
                let mut items = Vec::new();
                for e in elements {
                    match *e {
                        Element::Token(tok)
                            if matches!(t.token_kind(tok), TokenKind::Slash | TokenKind::Pipe) => {}
                        Element::Token(tok) => items.push(self.path_iri(tok)?),
                        // only IRIs in a sequence or an alternative
                        Element::Node(_) => return None,
                    }
                }
                Some(if t.kind(n) == K::PathSequence {
                    Path::Seq(items)
                } else {
                    Path::Alt(items)
                })
            }
            K::PathInverse => {
                let inner = match elements {
                    [Element::Token(_), Element::Token(p)] => self.path_iri(*p)?,
                    [Element::Token(_), Element::Node(m)] if t.kind(*m) == K::PathElt => {
                        self.path(*m, false)?
                    }
                    _ => return None,
                };
                Some(Path::Inv(Box::new(inner)))
            }
            K::PathElt => {
                let (Element::Token(primary), rest) = elements.split_first()? else {
                    return None;
                };
                let item = self.path_iri(*primary)?;
                let op: String = rest
                    .iter()
                    .map(|e| match *e {
                        Element::Token(tok) => Some(t.token_text(tok)),
                        Element::Node(_) => None,
                    })
                    .collect::<Option<Vec<&str>>>()?
                    .concat();
                Some(Path::Mod {
                    op,
                    item: Box::new(item),
                })
            }
            _ => None,
        }
    }

    fn path_iri(&self, tok: TokenId) -> Option<Path> {
        let p = self.pred_token(tok)?;
        (p.kind == PredKind::Iri).then_some(Path::Iri {
            text: p.text,
            iri: p.value,
        })
    }

    /// The form of a filter over one variable and constants, if it has one.
    fn filter_form(&self, f: NodeId) -> Option<FilterForm> {
        let t = self.tree;
        // FILTER's expression, through any brackets
        let mut e = self.single(f)?;
        loop {
            match e {
                Element::Node(n) if t.kind(n) == K::Bracketed => e = self.single(n)?,
                _ => break,
            }
        }
        let Element::Node(n) = e else {
            return None;
        };
        match t.kind(n) {
            K::Binary => {
                let [l, Element::Token(op), r] = t.children(n) else {
                    return None;
                };
                let op = match t.token_kind(*op) {
                    TokenKind::Eq => "=",
                    TokenKind::NotEq => "!=",
                    TokenKind::Lt => "<",
                    TokenKind::Le => "<=",
                    TokenKind::Gt => ">",
                    TokenKind::Ge => ">=",
                    _ => return None,
                };
                if let (Some(v), Some(c)) = (self.var_of(*l), self.constant(*r)) {
                    return Some(form(op, v, vec![c]));
                }
                let (Some(c), Some(v)) = (self.constant(*l), self.var_of(*r)) else {
                    return None;
                };
                let flipped = match op {
                    "<" => ">",
                    "<=" => ">=",
                    ">" => "<",
                    ">=" => "<=",
                    same => same,
                };
                Some(form(flipped, v, vec![c]))
            }
            K::Call => {
                let (Some(Element::Token(name)), Some(Element::Node(args))) =
                    (t.children(n).first(), t.children(n).get(1))
                else {
                    return None;
                };
                let args = self.args(*args)?;
                let (op, arity) = match t.token_kind(*name) {
                    TokenKind::Kw(Kw::Contains) => ("contains", 2..=2),
                    TokenKind::Kw(Kw::Strstarts) => ("strstarts", 2..=2),
                    TokenKind::Kw(Kw::Strends) => ("strends", 2..=2),
                    TokenKind::Kw(Kw::Regex) => ("regex", 2..=3),
                    TokenKind::Kw(Kw::Langmatches) => ("langmatches", 2..=2),
                    TokenKind::Kw(Kw::Bound) => ("bound", 1..=1),
                    TokenKind::Kw(Kw::IsIri | Kw::IsUri) => ("isIRI", 1..=1),
                    TokenKind::Kw(Kw::IsLiteral) => ("isLiteral", 1..=1),
                    _ => return None,
                };
                if !arity.contains(&args.len()) {
                    return None;
                }
                let var = if op == "langmatches" {
                    // LANGMATCHES(LANG(?x), "en")
                    let Element::Node(lang) = args[0] else {
                        return None;
                    };
                    let (Some(Element::Token(l)), Some(Element::Node(la))) =
                        (t.children(lang).first(), t.children(lang).get(1))
                    else {
                        return None;
                    };
                    if t.kind(lang) != K::Call || t.token_kind(*l) != TokenKind::Kw(Kw::Lang) {
                        return None;
                    }
                    let inner = self.args(*la)?;
                    match inner.as_slice() {
                        [v] => self.var_of(*v)?,
                        _ => return None,
                    }
                } else {
                    self.var_of(args[0])?
                };
                let consts = args[1..]
                    .iter()
                    .map(|&a| self.constant(a))
                    .collect::<Option<Vec<String>>>()?;
                Some(form(op, var, consts))
            }
            _ => None,
        }
    }

    /// The one child of `n` after its leading keyword or bracket tokens: the expression
    /// of `FILTER` or of `( … )`.
    fn single(&self, n: NodeId) -> Option<Element> {
        let t = self.tree;
        let inner: Vec<Element> = t
            .children(n)
            .iter()
            .copied()
            .filter(|e| match *e {
                Element::Token(tok) => !matches!(
                    t.token_kind(tok),
                    TokenKind::Kw(Kw::Filter) | TokenKind::LParen | TokenKind::RParen
                ),
                Element::Node(_) => true,
            })
            .collect();
        match inner.as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    }

    /// The arguments of an `ArgList`, each one element.
    fn args(&self, list: NodeId) -> Option<Vec<Element>> {
        let t = self.tree;
        if t.kind(list) != K::ArgList {
            return None;
        }
        let mut out = Vec::new();
        for e in t.children(list) {
            match *e {
                Element::Node(a) if t.kind(a) == K::Arg => {
                    let inner: Vec<Element> = t
                        .children(a)
                        .iter()
                        .copied()
                        .filter(|e| {
                            !matches!(*e, Element::Token(tok) if t.token_kind(tok) == TokenKind::Comma)
                        })
                        .collect();
                    match inner.as_slice() {
                        [one] => out.push(*one),
                        _ => return None,
                    }
                }
                Element::Token(tok)
                    if matches!(
                        t.token_kind(tok),
                        TokenKind::LParen | TokenKind::RParen | TokenKind::Nil
                    ) => {}
                _ => return None,
            }
        }
        Some(out)
    }

    fn var_of(&self, e: Element) -> Option<String> {
        match e {
            Element::Token(tok)
                if matches!(self.tree.token_kind(tok), TokenKind::Var1 | TokenKind::Var2) =>
            {
                Some(self.tree.token_text(tok)[1..].to_string())
            }
            _ => None,
        }
    }

    /// An IRI or a literal, as written.
    fn constant(&self, e: Element) -> Option<String> {
        let t = self.tree;
        match e {
            Element::Token(tok) => {
                let k = t.token_kind(tok);
                (k.is_string()
                    || k.is_number()
                    || matches!(
                        k,
                        TokenKind::IriRef
                            | TokenKind::PnameLn
                            | TokenKind::PnameNs
                            | TokenKind::Kw(Kw::True | Kw::False)
                    ))
                .then(|| t.token_text(tok).to_string())
            }
            Element::Node(n) if t.kind(n) == K::Literal => Some(t.text(n).to_string()),
            Element::Node(_) => None,
        }
    }
}

fn form(op: &str, var: String, args: Vec<String>) -> FilterForm {
    FilterForm {
        op: op.to_string(),
        var,
        args,
    }
}

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

/// The IRI between `<` and `>`.
fn iri_inner(text: &str) -> String {
    text.strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(text)
        .to_string()
}

/// A prefixed name's local part without its `\` escapes.
fn unescape_local(local: &str) -> String {
    let mut out = String::with_capacity(local.len());
    let mut chars = local.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}
