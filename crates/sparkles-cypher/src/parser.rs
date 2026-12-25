//! A recursive-descent parser of openCypher 9's read clauses (spec F01 §5). A construct
//! that Cypher has and this release does not is refused by name, with its place.

use crate::ast::*;
use crate::error::{Pos, Result, later, syntax, unsupported};
use crate::lexer::{Chars, Tok, Token, tokens};
use crate::meter::Meter;
use std::cell::RefCell;

/// The greatest height of an expression tree and of the parser's recursion.
pub const MAX_NESTING: u32 = 256;

const READ_ONLY: &str = "Cypher queries are read-only. Use SPARQL Update to change data.";

struct Parser<'a> {
    text: &'a str,
    toks: Vec<Token>,
    /// for each opening bracket, the index of the bracket that closes it
    closing: Vec<usize>,
    at: usize,
    depth: u32,
    hints: Vec<Pos>,
    /// the request's account, looked at for each expression
    meter: RefCell<&'a mut Meter>,
}

/// Parse one query. The meter pays for the tokens and the tree.
pub fn parse(text: &str, meter: &mut Meter) -> Result<Query> {
    let mut chars = Chars::new(text);
    let (mode, prefixes) = prologue(&mut chars)?;
    let toks = tokens(&mut chars, meter)?;
    // a token makes one expression at most, and its text is copied into the tree
    meter.many(toks.len(), 2 * size_of::<Expr>())?;
    meter.many(text.len(), 1)?;
    let mut open = Vec::new();
    let mut closing = vec![usize::MAX; toks.len()];
    for (i, t) in toks.iter().enumerate() {
        match t.tok {
            Tok::Punct("(" | "[" | "{") => open.push(i),
            Tok::Punct(")" | "]" | "}") => {
                if let Some(o) = open.pop() {
                    closing[o] = i;
                }
            }
            _ => {}
        }
    }
    let mut p = Parser {
        text,
        toks,
        closing,
        at: 0,
        depth: 0,
        hints: Vec::new(),
        meter: RefCell::new(meter),
    };
    let mut parts = vec![p.single()?];
    let mut all = None;
    while p.keyword("UNION") {
        let pos = p.pos();
        let this = p.keyword("ALL");
        if all.is_some_and(|a| a != this) {
            return Err(syntax(
                pos,
                "InvalidClauseComposition",
                "a query cannot mix UNION and UNION ALL",
            ));
        }
        all = Some(this);
        parts.push(p.single()?);
    }
    p.punct(";");
    if p.peek() != &Tok::End {
        return Err(p.unexpected("the end of the query"));
    }
    Ok(Query {
        mode,
        prefixes,
        parts,
        all: all.unwrap_or(false),
        hints: p.hints,
    })
}

/// `EXPLAIN`, `PROFILE` and `PREFIX` declarations, in any order.
fn prologue(c: &mut Chars<'_>) -> Result<(Mode, Vec<(String, String)>)> {
    let mut mode = Mode::Run;
    let mut prefixes = Vec::new();
    loop {
        c.blank()?;
        let (at, pos) = (c.at, c.pos);
        let word = c.word().to_ascii_uppercase();
        match word.as_str() {
            "EXPLAIN" if mode == Mode::Run => mode = Mode::Explain,
            "PROFILE" if mode == Mode::Run => mode = Mode::Profile,
            "PREFIX" => {
                c.blank()?;
                let start = c.at;
                while c
                    .peek()
                    .is_some_and(|x| x.is_alphanumeric() || matches!(x, '_' | '-' | '.'))
                {
                    c.bump();
                }
                let name = c.text[start..c.at].to_string();
                let bad = |c: &Chars<'_>| {
                    syntax(
                        c.pos,
                        "UnexpectedSyntax",
                        "write a prefix declaration as PREFIX name: <iri>",
                    )
                };
                if c.bump() != Some(':') {
                    return Err(bad(c));
                }
                c.blank()?;
                if c.bump() != Some('<') {
                    return Err(bad(c));
                }
                let start = c.at;
                while c.peek().is_some_and(|x| x != '>' && !x.is_whitespace()) {
                    c.bump();
                }
                let iri = c.text[start..c.at].to_string();
                if c.bump() != Some('>') {
                    return Err(bad(c));
                }
                prefixes.retain(|(n, _)| *n != name);
                prefixes.push((name, iri));
            }
            _ => {
                c.at = at;
                c.pos = pos;
                return Ok((mode, prefixes));
            }
        }
    }
}

impl Parser<'_> {
    fn peek(&self) -> &Tok {
        &self.toks[self.at].tok
    }

    fn ahead(&self, n: usize) -> &Tok {
        &self.toks[(self.at + n).min(self.toks.len() - 1)].tok
    }

    fn pos(&self) -> Pos {
        self.toks[self.at].pos
    }

    fn next(&mut self) -> Tok {
        let t = self.toks[self.at].tok.clone();
        if self.at + 1 < self.toks.len() {
            self.at += 1;
        }
        t
    }

    fn is_word(t: &Tok, k: &str) -> bool {
        matches!(t, Tok::Ident(w) if w.eq_ignore_ascii_case(k))
    }

    fn at_keyword(&self, k: &str) -> bool {
        Self::is_word(self.peek(), k)
    }

    fn keyword(&mut self, k: &str) -> bool {
        let hit = self.at_keyword(k);
        if hit {
            self.next();
        }
        hit
    }

    fn at_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Tok::Punct(x) if *x == p)
    }

    fn punct(&mut self, p: &str) -> bool {
        let hit = self.at_punct(p);
        if hit {
            self.next();
        }
        hit
    }

    fn unexpected(&self, wanted: &str) -> crate::error::CypherError {
        let t = &self.toks[self.at];
        let found = match &t.tok {
            Tok::End => "the end of the query".to_string(),
            _ => format!("'{}'", &self.text[t.start..t.end]),
        };
        syntax(
            t.pos,
            "UnexpectedSyntax",
            format!("expected {wanted}, found {found}"),
        )
    }

    fn need(&mut self, p: &'static str) -> Result<()> {
        if self.punct(p) {
            Ok(())
        } else {
            Err(self.unexpected(&format!("'{p}'")))
        }
    }

    fn need_keyword(&mut self, k: &str) -> Result<()> {
        if self.keyword(k) {
            Ok(())
        } else {
            Err(self.unexpected(k))
        }
    }

    // --------------------------------------------------------------- clauses ------

    /// The clauses of one part of a `UNION`, which ends with `RETURN`.
    fn single(&mut self) -> Result<Vec<Clause>> {
        let mut out = Vec::new();
        loop {
            let pos = self.pos();
            if self.keyword("MATCH") {
                out.push(self.matching(false)?);
            } else if self.keyword("OPTIONAL") {
                self.need_keyword("MATCH")?;
                out.push(self.matching(true)?);
            } else if self.keyword("UNWIND") {
                let list = self.expr()?;
                self.need_keyword("AS")?;
                let var = self.var()?;
                out.push(Clause::Unwind { list, var });
            } else if let Some((schema, end)) = self.schema() {
                self.at = end;
                if self.procedure(pos, schema, &mut out)? {
                    return Ok(out);
                }
            } else if self.keyword("WITH") {
                let body = self.projection(pos)?;
                let filter = self.filter()?;
                out.push(Clause::With { body, filter });
            } else if self.keyword("RETURN") {
                out.push(Clause::Return(self.projection(pos)?));
                self.refuse_clause()?;
                return Ok(out);
            } else {
                self.refuse_clause()?;
                if out.is_empty() {
                    return Err(self.unexpected("a clause such as MATCH or RETURN"));
                }
                if self.at_keyword("WHERE") {
                    return Err(self.unexpected("MATCH or WITH before WHERE"));
                }
                if matches!(self.peek(), Tok::End | Tok::Punct(";")) || self.at_keyword("UNION") {
                    return Err(syntax(
                        pos,
                        "InvalidClauseComposition",
                        "a read-only query must end with RETURN",
                    ));
                }
                return Err(self.unexpected("a clause"));
            }
        }
    }

    /// The schema procedure that a `CALL` at the cursor names, and the token after it.
    fn schema(&self) -> Option<(Schema, usize)> {
        let (Tok::Ident(db), Tok::Ident(name)) = (self.ahead(1), self.ahead(3)) else {
            return None;
        };
        if !self.at_keyword("CALL") || *self.ahead(2) != Tok::Punct(".") {
            return None;
        }
        Schema::named(&format!("{db}.{name}")).map(|s| (s, self.at + 4))
    }

    /// The rest of a call after the name of its procedure. A call that is a whole query
    /// returns what it yields, and the answer says whether this one is.
    fn procedure(&mut self, pos: Pos, schema: Schema, out: &mut Vec<Clause>) -> Result<bool> {
        let ends = |p: &Self| matches!(p.peek(), Tok::End | Tok::Punct(";"));
        let alone = out.is_empty();
        if self.punct("(") {
            if !self.at_punct(")") {
                return Err(syntax(
                    self.pos(),
                    "InvalidNumberOfArguments",
                    format!("the procedure for {} takes no argument", schema.column()),
                ));
            }
            self.next();
        } else if !(alone && ends(self)) {
            return Err(self.unexpected("'('"));
        }
        let mut var = Var {
            name: schema.column().to_string(),
            pos,
        };
        let mut filter = None;
        if self.keyword("YIELD") {
            let star = alone && self.punct("*");
            if !star {
                let column = self.var()?;
                if column.name != schema.column() {
                    return Err(syntax(
                        column.pos,
                        "UndefinedVariable",
                        format!(
                            "the procedure yields {}, not '{}'",
                            schema.column(),
                            column.name
                        ),
                    ));
                }
                var = if self.keyword("AS") {
                    self.var()?
                } else {
                    column
                };
            }
            filter = self.filter()?;
            if star && !ends(self) {
                return Err(self.unexpected("the end of the query after YIELD *"));
            }
        } else if !(alone && ends(self)) {
            return Err(self.unexpected("YIELD after a procedure inside a query"));
        }
        let whole = |star: bool, items: Vec<Item>| Projection {
            distinct: false,
            star,
            items,
            order: Vec::new(),
            skip: None,
            limit: None,
            pos,
        };
        out.push(Clause::Schema {
            schema,
            var: var.clone(),
        });
        if filter.is_some() {
            out.push(Clause::With {
                body: whole(true, Vec::new()),
                filter,
            });
        }
        if !(alone && ends(self)) {
            return Ok(false);
        }
        let item = Item {
            expr: Expr {
                kind: Kind::Var(var.name.clone()),
                pos: var.pos,
                depth: 1,
            },
            text: var.name,
            alias: None,
        };
        out.push(Clause::Return(whole(false, vec![item])));
        Ok(true)
    }

    /// Refuse the clause at the cursor by name when Cypher has it and Sparkles does not.
    fn refuse_clause(&self) -> Result<()> {
        let Tok::Ident(word) = self.peek() else {
            return Ok(());
        };
        let pos = self.pos();
        let word = word.to_ascii_uppercase();
        let next = |k: &str| Self::is_word(self.ahead(1), k);
        let refuse = |feature: &str, message: &str| Err(unsupported(pos, feature, message));
        match word.as_str() {
            "CREATE" | "MERGE" | "SET" | "REMOVE" | "DELETE" | "FOREACH" | "DROP" | "INSERT" => {
                refuse(&word, READ_ONLY)
            }
            "DETACH" => refuse("DETACH DELETE", READ_ONLY),
            "LOAD" => refuse(
                "LOAD CSV",
                "LOAD CSV is not supported. Load data with the upload or the Graph Store route.",
            ),
            "CALL" if *self.ahead(1) == Tok::Punct("{") => refuse(
                "CALL { … }",
                "CALL subqueries are not supported. Write the subquery in SPARQL.",
            ),
            "CALL" => refuse(
                "CALL",
                "there is no such procedure. The procedures are db.labels(), \
                 db.relationshipTypes() and db.propertyKeys().",
            ),
            "MANDATORY" if next("MATCH") => {
                refuse("MANDATORY MATCH", "MANDATORY MATCH is not supported")
            }
            "USE" | "START" | "SHOW" | "FINISH" | "LET" | "FILTER" => {
                refuse(&word, &format!("{word} is not supported"))
            }
            _ => Ok(()),
        }
    }

    fn matching(&mut self, optional: bool) -> Result<Clause> {
        let mut parts = vec![self.part()?];
        while self.punct(",") {
            parts.push(self.part()?);
        }
        while self.at_keyword("USING") {
            self.hint()?;
        }
        let filter = self.filter()?;
        Ok(Clause::Match {
            optional,
            parts,
            filter,
        })
    }

    /// `USING INDEX n:Label(key)`, `USING SCAN n:Label` or `USING JOIN ON n, m`.
    fn hint(&mut self) -> Result<()> {
        self.hints.push(self.pos());
        self.next();
        if self.keyword("JOIN") {
            self.need_keyword("ON")?;
            self.var()?;
            while self.punct(",") {
                self.var()?;
            }
            return Ok(());
        }
        let scan = self.keyword("SCAN");
        if !scan {
            for k in ["TEXT", "RANGE", "POINT"] {
                self.keyword(k);
            }
            self.need_keyword("INDEX")?;
            self.keyword("SEEK");
        }
        self.var()?;
        self.need(":")?;
        self.name()?;
        if !scan {
            self.need("(")?;
            self.name()?;
            while self.punct(",") {
                self.name()?;
            }
            self.need(")")?;
        }
        Ok(())
    }

    fn filter(&mut self) -> Result<Option<Expr>> {
        if self.keyword("WHERE") {
            self.expr().map(Some)
        } else {
            Ok(None)
        }
    }

    fn projection(&mut self, pos: Pos) -> Result<Projection> {
        let distinct = self.keyword("DISTINCT");
        let mut out = Projection {
            distinct,
            star: false,
            items: Vec::new(),
            order: Vec::new(),
            skip: None,
            limit: None,
            pos,
        };
        if self.punct("*") {
            out.star = true;
        } else {
            out.items.push(self.item()?);
        }
        while self.punct(",") {
            out.items.push(self.item()?);
        }
        if self.keyword("ORDER") {
            self.need_keyword("BY")?;
            loop {
                let e = self.expr()?;
                let descending = if self.keyword("DESC") || self.keyword("DESCENDING") {
                    true
                } else {
                    let _ = self.keyword("ASC") || self.keyword("ASCENDING");
                    false
                };
                out.order.push((e, descending));
                if !self.punct(",") {
                    break;
                }
            }
        }
        if self.keyword("SKIP") || self.keyword("OFFSET") {
            out.skip = Some(self.expr()?);
        }
        if self.keyword("LIMIT") {
            out.limit = Some(self.expr()?);
        }
        Ok(out)
    }

    fn item(&mut self) -> Result<Item> {
        let first = self.at;
        let expr = self.expr()?;
        if let Some(pos) = pattern_value(&expr, false) {
            return Err(no_value(pos));
        }
        let (start, end) = (self.toks[first].start, self.toks[self.at - 1].end);
        let text = self.text[start..end].trim().to_string();
        let alias = if self.keyword("AS") {
            Some(self.var()?)
        } else {
            None
        };
        Ok(Item { expr, alias, text })
    }

    // ----------------------------------------------------------------- names ------

    fn var(&mut self) -> Result<Var> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Ident(name) | Tok::Quoted(name) => {
                self.next();
                Ok(Var { name, pos })
            }
            _ => Err(self.unexpected("a variable")),
        }
    }

    fn name(&mut self) -> Result<Name> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Ident(text) => {
                self.next();
                if self.punct("::") {
                    let local = match self.next() {
                        Tok::Ident(l) | Tok::Quoted(l) => l,
                        _ => return Err(syntax(pos, "UnexpectedSyntax", "`::` needs a name")),
                    };
                    return Ok(Name {
                        text: format!("{text}:{local}"),
                        form: Form::Prefixed,
                        pos,
                    });
                }
                Ok(Name {
                    text,
                    form: Form::Bare,
                    pos,
                })
            }
            Tok::Quoted(text) => {
                self.next();
                Ok(Name {
                    text,
                    form: Form::Quoted,
                    pos,
                })
            }
            _ => Err(self.unexpected("a name")),
        }
    }

    // -------------------------------------------------------------- patterns ------

    fn part(&mut self) -> Result<Part> {
        let path = if matches!(self.peek(), Tok::Ident(_) | Tok::Quoted(_))
            && *self.ahead(1) == Tok::Punct("=")
        {
            let v = self.var()?;
            self.next();
            Some(v)
        } else {
            None
        };
        if let Tok::Ident(w) = self.peek() {
            let feature = match w.to_ascii_lowercase().as_str() {
                "shortestpath" => Some("shortestPath"),
                "allshortestpaths" => Some("allShortestPaths"),
                "any" | "all" | "shortest" => Some("SHORTEST"),
                "walk" | "trail" | "acyclic" | "simple" => Some("path modes"),
                _ => None,
            };
            if let Some(f) = feature {
                return Err(unsupported(
                    self.pos(),
                    f,
                    format!(
                        "{f} is not supported. Use a variable-length pattern with an upper bound, such as -[*1..5]->."
                    ),
                ));
            }
        }
        if self.at_punct("(") && matches!(self.ahead(1), Tok::Punct("(")) {
            return Err(later(self.pos(), "quantified path patterns"));
        }
        self.element(path)
    }

    /// A node and the relationships that follow it.
    fn element(&mut self, path: Option<Var>) -> Result<Part> {
        let start = self.node()?;
        let mut chain = Vec::new();
        while self.at_punct("-") || self.at_punct("<") {
            let rel = self.relationship()?;
            chain.push((rel, self.node()?));
        }
        if self.at_punct("{") || self.at_punct("+") && *self.ahead(1) == Tok::Punct("(") {
            return Err(later(self.pos(), "quantified path patterns"));
        }
        Ok(Part { path, start, chain })
    }

    /// The property map of a pattern.
    fn props(&mut self) -> Result<Option<Expr>> {
        if matches!(self.peek(), Tok::Param(_)) {
            return Err(syntax(
                self.pos(),
                "InvalidParameterUse",
                "a parameter cannot be the property map of a pattern. Write the keys, such as {name: $map.name}.",
            ));
        }
        if self.at_punct("{") {
            self.atom().map(Some)
        } else {
            Ok(None)
        }
    }

    fn node(&mut self) -> Result<NodePattern> {
        self.need("(")?;
        let var =
            if matches!(self.peek(), Tok::Ident(_) | Tok::Quoted(_)) && !self.at_keyword("WHERE") {
                Some(self.var()?)
            } else {
                None
            };
        let mut labels = Vec::new();
        while self.punct(":") {
            if matches!(self.peek(), Tok::Punct("!" | "%" | "(")) {
                return Err(later(self.pos(), "label expressions"));
            }
            labels.push(self.name()?);
        }
        if matches!(self.peek(), Tok::Punct("|")) || self.at_keyword("IS") {
            return Err(later(self.pos(), "label expressions"));
        }
        let props = self.props()?;
        if self.at_keyword("WHERE") {
            return Err(later(self.pos(), "WHERE inside a pattern"));
        }
        self.need(")")?;
        Ok(NodePattern { var, labels, props })
    }

    fn relationship(&mut self) -> Result<RelPattern> {
        let pos = self.pos();
        let left = self.punct("<");
        self.need("-")?;
        let mut rel = RelPattern {
            var: None,
            types: Vec::new(),
            direction: Direction::Both,
            length: None,
            props: None,
            pos,
        };
        if self.punct("[") {
            rel.pos = self.pos();
            if matches!(self.peek(), Tok::Ident(_) | Tok::Quoted(_)) && !self.at_keyword("WHERE") {
                rel.var = Some(self.var()?);
            }
            if self.punct(":") {
                loop {
                    if matches!(self.peek(), Tok::Punct("!" | "%" | "(")) {
                        return Err(later(self.pos(), "relationship type expressions"));
                    }
                    rel.types.push(self.name()?);
                    if !self.punct("|") {
                        break;
                    }
                    self.punct(":");
                }
            }
            if self.punct("*") {
                rel.length = Some(self.range()?);
            } else if matches!(self.peek(), Tok::Punct("..") | Tok::Int(_)) {
                return Err(syntax(
                    self.pos(),
                    "InvalidRelationshipPattern",
                    "the length of a path starts with *, such as *1..5",
                ));
            }
            rel.props = self.props()?;
            if self.at_keyword("WHERE") {
                return Err(later(self.pos(), "WHERE inside a pattern"));
            }
            self.need("]")?;
        }
        self.need("-")?;
        let right = self.punct(">");
        rel.direction = match (left, right) {
            (false, true) => Direction::Right,
            (true, false) => Direction::Left,
            _ => Direction::Both,
        };
        Ok(rel)
    }

    /// What follows the `*` of a variable-length relationship.
    fn range(&mut self) -> Result<(Option<u64>, Option<u64>)> {
        let bound = |p: &mut Self| -> Result<Option<u64>> {
            let pos = p.pos();
            if p.at_punct("-") {
                return Err(syntax(
                    pos,
                    "InvalidRelationshipPattern",
                    "the length of a path cannot be negative",
                ));
            }
            match p.peek().clone() {
                Tok::Int(n) => {
                    p.next();
                    n.parse().map(Some).map_err(|_| {
                        syntax(
                            pos,
                            "InvalidRelationshipPattern",
                            "the length of a path is too large",
                        )
                    })
                }
                Tok::Param(_) => Err(syntax(
                    pos,
                    "InvalidRelationshipPattern",
                    "the bounds of a path length are written as numbers",
                )),
                _ => Ok(None),
            }
        };
        let min = bound(self)?;
        if self.punct("..") {
            let max = bound(self)?;
            Ok((min, max))
        } else {
            // `*3` is exactly three, and `*` alone any positive number
            Ok((min, min))
        }
    }

    // ----------------------------------------------------------- expressions ------

    fn make(&self, kind: Kind, pos: Pos) -> Result<Expr> {
        self.meter.borrow_mut().tick()?;
        let mut e = Expr {
            kind,
            pos,
            depth: 1,
        };
        e.depth += e.children().iter().map(|c| c.depth).max().unwrap_or(0);
        if e.depth > MAX_NESTING {
            return Err(syntax(
                pos,
                "NestingTooDeep",
                format!("the expression nests deeper than {MAX_NESTING} levels"),
            ));
        }
        Ok(e)
    }

    fn binary(&self, op: Op, a: Expr, b: Expr) -> Result<Expr> {
        let pos = a.pos;
        self.make(Kind::Binary(op, Box::new(a), Box::new(b)), pos)
    }

    fn expr(&mut self) -> Result<Expr> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(syntax(
                self.pos(),
                "NestingTooDeep",
                format!("the query nests deeper than {MAX_NESTING} levels"),
            ));
        }
        let e = self.or();
        self.depth -= 1;
        e
    }

    fn or(&mut self) -> Result<Expr> {
        let mut e = self.xor()?;
        while self.keyword("OR") {
            let b = self.xor()?;
            e = self.binary(Op::Or, e, b)?;
        }
        Ok(e)
    }

    fn xor(&mut self) -> Result<Expr> {
        let mut e = self.and()?;
        while self.keyword("XOR") {
            let b = self.and()?;
            e = self.binary(Op::Xor, e, b)?;
        }
        Ok(e)
    }

    fn and(&mut self) -> Result<Expr> {
        let mut e = self.not()?;
        while self.keyword("AND") {
            let b = self.not()?;
            e = self.binary(Op::And, e, b)?;
        }
        Ok(e)
    }

    fn not(&mut self) -> Result<Expr> {
        let mut places = Vec::new();
        while self.at_keyword("NOT") {
            places.push(self.pos());
            self.next();
        }
        let mut e = self.comparison()?;
        while let Some(pos) = places.pop() {
            e = self.make(Kind::Not(Box::new(e)), pos)?;
        }
        Ok(e)
    }

    /// `a < b <= c` compares each neighbouring pair.
    fn comparison(&mut self) -> Result<Expr> {
        let mut left = self.predicate()?;
        let mut out: Option<Expr> = None;
        loop {
            let op = match self.peek() {
                Tok::Punct("=") => Op::Eq,
                Tok::Punct("<>") => Op::Ne,
                Tok::Punct("<") => Op::Lt,
                Tok::Punct("<=") => Op::Le,
                Tok::Punct(">") => Op::Gt,
                Tok::Punct(">=") => Op::Ge,
                Tok::Punct("!=" | "||") => {
                    return Err(self.unexpected("a Cypher operator such as <> or OR"));
                }
                _ => return Ok(out.unwrap_or(left)),
            };
            self.next();
            let right = self.predicate()?;
            let one = self.binary(op, left, right.clone())?;
            out = Some(match out {
                None => one,
                Some(e) => self.binary(Op::And, e, one)?,
            });
            left = right;
        }
    }

    /// String, list and null predicates, which bind less tightly than arithmetic.
    fn predicate(&mut self) -> Result<Expr> {
        let mut e = self.sum()?;
        loop {
            let pos = self.pos();
            let op = if self.punct("=~") {
                Op::Matches
            } else if self.keyword("IN") {
                Op::In
            } else if self.at_keyword("STARTS") {
                self.next();
                self.need_keyword("WITH")?;
                Op::StartsWith
            } else if self.at_keyword("ENDS") {
                self.next();
                self.need_keyword("WITH")?;
                Op::EndsWith
            } else if self.keyword("CONTAINS") {
                Op::Contains
            } else if self.keyword("IS") {
                let not = self.keyword("NOT");
                if !self.keyword("NULL") {
                    if self.at_punct("::") || self.at_keyword("TYPED") {
                        return Err(later(pos, "type predicates"));
                    }
                    return Err(self.unexpected("NULL"));
                }
                e = self.make(Kind::IsNull(Box::new(e), not), pos)?;
                continue;
            } else {
                return Ok(e);
            };
            let b = self.sum()?;
            e = self.binary(op, e, b)?;
        }
    }

    fn sum(&mut self) -> Result<Expr> {
        let mut e = self.product()?;
        loop {
            let op = if self.punct("+") {
                Op::Add
            } else if self.punct("-") {
                Op::Sub
            } else {
                return Ok(e);
            };
            let b = self.product()?;
            e = self.binary(op, e, b)?;
        }
    }

    fn product(&mut self) -> Result<Expr> {
        let mut e = self.power()?;
        loop {
            let op = if self.punct("*") {
                Op::Mul
            } else if self.punct("/") {
                Op::Div
            } else if self.punct("%") {
                Op::Mod
            } else {
                return Ok(e);
            };
            let b = self.power()?;
            e = self.binary(op, e, b)?;
        }
    }

    fn power(&mut self) -> Result<Expr> {
        let mut e = self.unary()?;
        while self.punct("^") {
            let b = self.unary()?;
            e = self.binary(Op::Pow, e, b)?;
        }
        Ok(e)
    }

    fn unary(&mut self) -> Result<Expr> {
        let mut signs = Vec::new();
        while self.at_punct("-") || self.at_punct("+") {
            signs.push((self.at_punct("-"), self.pos()));
            self.next();
        }
        let mut e = self.postfix()?;
        while let Some((minus, pos)) = signs.pop() {
            let folded = match &e.kind {
                Kind::Int(n) if minus && n == "0" => Some(Kind::Int(n.clone())),
                Kind::Int(n) if minus && !n.starts_with('-') => Some(Kind::Int(format!("-{n}"))),
                Kind::Float(x) if minus => Some(Kind::Float(-x)),
                _ => None,
            };
            let kind = match folded {
                Some(k) => k,
                None if minus => Kind::Neg(Box::new(e)),
                None => Kind::Pos(Box::new(e)),
            };
            e = self.make(kind, pos)?;
        }
        Ok(e)
    }

    /// Property access, label predicates and the list operators after an atom.
    fn postfix(&mut self) -> Result<Expr> {
        let mut e = self.atom()?;
        loop {
            let pos = self.pos();
            if self.punct(".") {
                let key = self.name()?;
                e = self.make(Kind::Prop(Box::new(e), key), pos)?;
            } else if self.at_punct("[") {
                if *self.ahead(1) == Tok::Punct("]") {
                    self.next();
                    return Err(self.unexpected("an index"));
                }
                return Err(later(pos, "list indexing and slicing"));
            } else if self.at_punct(":") && matches!(e.kind, Kind::Var(_)) {
                let mut labels = Vec::new();
                while self.punct(":") {
                    labels.push(self.name()?);
                }
                if self.at_punct("|") {
                    return Err(later(self.pos(), "label expressions"));
                }
                e = self.make(Kind::HasLabels(Box::new(e), labels), pos)?;
            } else {
                return Ok(e);
            }
        }
    }

    /// Whether the parenthesis at the cursor starts a pattern: a relationship follows it.
    fn at_pattern(&self) -> bool {
        let close = self.closing[self.at];
        if close == usize::MAX {
            return false;
        }
        let tok = |n: usize| &self.toks[(close + n).min(self.toks.len() - 1)].tok;
        match tok(1) {
            Tok::Punct("-") => matches!(tok(2), Tok::Punct("[" | "-")),
            Tok::Punct("<") => {
                *tok(2) == Tok::Punct("-") && matches!(tok(3), Tok::Punct("[" | "-"))
            }
            _ => false,
        }
    }

    fn atom(&mut self) -> Result<Expr> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Int(n) => {
                self.next();
                self.make(Kind::Int(n), pos)
            }
            Tok::Float(x) => {
                self.next();
                self.make(Kind::Float(x), pos)
            }
            Tok::Str(s) => {
                self.next();
                self.make(Kind::Str(s), pos)
            }
            Tok::Param(p) => {
                self.next();
                self.make(Kind::Param(p), pos)
            }
            Tok::Punct("(") => {
                if self.at_pattern() {
                    let part = self.element(None)?;
                    return self.make(Kind::Pattern(Box::new(part)), pos);
                }
                self.next();
                let e = self.expr()?;
                self.need(")")?;
                Ok(e)
            }
            Tok::Punct("[") => self.list(pos),
            Tok::Punct("{") => self.map(pos),
            Tok::Quoted(name) => {
                self.next();
                self.make(Kind::Var(name), pos)
            }
            Tok::Ident(w) => self.word(w, pos),
            _ => Err(self.unexpected("an expression")),
        }
    }

    fn list(&mut self, pos: Pos) -> Result<Expr> {
        self.next();
        let comprehension = matches!(self.peek(), Tok::Ident(_) | Tok::Quoted(_))
            && Self::is_word(self.ahead(1), "IN");
        if comprehension {
            // `[x IN list]` is also a list of one boolean, which Cypher reads as a
            // comprehension
            return Err(later(pos, "list comprehensions"));
        }
        let mut items = Vec::new();
        if !self.at_punct("]") {
            loop {
                let item = self.expr()?;
                if starts_comprehension(&item) {
                    // `[(a)-->(b) | …]` and `[p = (a)-->(b) WHERE … | …]`
                    if items.is_empty() && (self.at_punct("|") || self.at_keyword("WHERE")) {
                        return Err(later(pos, "pattern comprehensions"));
                    }
                    return Err(no_value(item.pos));
                }
                items.push(item);
                if !self.punct(",") {
                    break;
                }
            }
        }
        self.need("]")?;
        self.make(Kind::List(items), pos)
    }

    fn map(&mut self, pos: Pos) -> Result<Expr> {
        self.next();
        let mut entries: Vec<(Name, Expr)> = Vec::new();
        if !self.at_punct("}") {
            loop {
                let key = self.name()?;
                self.need(":")?;
                let value = self.expr()?;
                entries.push((key, value));
                if !self.punct(",") {
                    break;
                }
            }
        }
        self.need("}")?;
        self.make(Kind::Map(entries), pos)
    }

    fn map_projection(&mut self, var: Var) -> Result<Expr> {
        let pos = var.pos;
        self.next();
        let mut items = Vec::new();
        if !self.at_punct("}") {
            loop {
                if self.punct(".") {
                    items.push(if self.punct("*") {
                        Projected::All
                    } else {
                        Projected::Property(self.name()?)
                    });
                } else if *self.ahead(1) == Tok::Punct(":") {
                    let key = self.name()?;
                    self.next();
                    items.push(Projected::Entry(key, self.expr()?));
                } else {
                    items.push(Projected::Variable(self.var()?));
                }
                if !self.punct(",") {
                    break;
                }
            }
        }
        self.need("}")?;
        self.make(Kind::Projection(var, items), pos)
    }

    /// An atom that starts with a word: a literal, `CASE`, a call or a variable.
    fn word(&mut self, word: String, pos: Pos) -> Result<Expr> {
        let upper = word.to_ascii_uppercase();
        let next = self.ahead(1).clone();
        if next == Tok::Punct("{") && matches!(upper.as_str(), "EXISTS" | "COUNT" | "COLLECT") {
            return Err(later(pos, &format!("{upper} {{ … }}")));
        }
        if next == Tok::Punct("(") && upper != "CASE" {
            self.next();
            return self.call(word, pos);
        }
        if next == Tok::Punct(".") {
            // a function in a namespace, such as `date.truncate(…)`
            let (name, open) = (self.ahead(2).clone(), self.ahead(3));
            if let (Tok::Ident(f), Tok::Punct("(")) = (name, open) {
                return Err(unknown_function(pos, &format!("{word}.{f}")));
            }
        }
        self.next();
        match upper.as_str() {
            "NULL" => self.make(Kind::Null, pos),
            "TRUE" => self.make(Kind::Bool(true), pos),
            "FALSE" => self.make(Kind::Bool(false), pos),
            "CASE" => self.case(pos),
            // a clause keyword in the place of an expression is a missing expression
            "FROM" | "WHERE" | "RETURN" | "MATCH" | "WITH" | "UNWIND" | "ORDER" | "LIMIT"
            | "SKIP" | "UNION" | "AS" | "AND" | "OR" | "XOR" | "WHEN" | "THEN" | "ELSE" | "END"
                if !matches!(next, Tok::Punct("." | "," | ")" | "]" | "=")) =>
            {
                self.at -= 1;
                Err(self.unexpected("an expression"))
            }
            _ => {
                if next == Tok::Punct("{") {
                    return self.map_projection(Var { name: word, pos });
                }
                self.make(Kind::Var(word), pos)
            }
        }
    }

    fn case(&mut self, pos: Pos) -> Result<Expr> {
        let operand = if self.at_keyword("WHEN") {
            None
        } else {
            Some(Box::new(self.expr()?))
        };
        let mut arms = Vec::new();
        while self.keyword("WHEN") {
            let test = self.expr()?;
            self.need_keyword("THEN")?;
            arms.push((test, self.expr()?));
        }
        if arms.is_empty() {
            return Err(self.unexpected("WHEN"));
        }
        let otherwise = if self.keyword("ELSE") {
            Some(Box::new(self.expr()?))
        } else {
            None
        };
        self.need_keyword("END")?;
        self.make(
            Kind::Case {
                operand,
                arms,
                otherwise,
            },
            pos,
        )
    }

    /// A call, with the cursor on its opening parenthesis.
    fn call(&mut self, name: String, pos: Pos) -> Result<Expr> {
        let lower = name.to_ascii_lowercase();
        let feature = match lower.as_str() {
            "any" | "all" | "none" | "single" => Some("list quantifiers"),
            "filter" | "extract" | "reduce" => Some("list functions with an expression"),
            _ => None,
        };
        if let Some(f) = feature {
            return Err(later(pos, f));
        }
        if matches!(lower.as_str(), "shortestpath" | "allshortestpaths") {
            return Err(unsupported(
                pos,
                name,
                "shortest paths are not supported. Use a variable-length pattern with an upper bound.",
            ));
        }
        self.need("(")?;
        if lower == "count" && self.at_punct("*") {
            self.next();
            self.need(")")?;
            return self.make(Kind::CountStar, pos);
        }
        let distinct = self.keyword("DISTINCT");
        let mut args = Vec::new();
        if !self.at_punct(")") {
            loop {
                args.push(self.expr()?);
                if !self.punct(",") {
                    break;
                }
            }
        }
        self.need(")")?;
        self.make(
            Kind::Call {
                name: lower,
                distinct,
                args,
            },
            pos,
        )
    }
}

/// Whether an element of a list is a pattern, with or without a name for its path.
fn starts_comprehension(e: &Expr) -> bool {
    match &e.kind {
        Kind::Pattern(_) => true,
        Kind::Binary(Op::Eq, a, b) => {
            matches!(a.kind, Kind::Var(_)) && matches!(b.kind, Kind::Pattern(_))
        }
        _ => false,
    }
}

fn no_value(pos: Pos) -> crate::error::CypherError {
    syntax(
        pos,
        "UnexpectedSyntax",
        "a pattern is a condition and not a value. Write exists((a)-->(b)) for a boolean.",
    )
}

/// The place of a pattern that an expression uses as a value. `test` says whether the
/// expression itself is a condition.
fn pattern_value(e: &Expr, test: bool) -> Option<Pos> {
    match &e.kind {
        Kind::Pattern(_) => (!test).then_some(e.pos),
        Kind::Not(a) => pattern_value(a, true),
        Kind::Binary(Op::And | Op::Or | Op::Xor, a, b) => {
            pattern_value(a, true).or_else(|| pattern_value(b, true))
        }
        Kind::Case {
            operand: None,
            arms,
            otherwise,
        } => arms
            .iter()
            .find_map(|(c, v)| pattern_value(c, true).or_else(|| pattern_value(v, test)))
            .or_else(|| otherwise.as_ref().and_then(|e| pattern_value(e, test))),
        // the compiler has its own answer for `size()` of a pattern
        Kind::Call { name, args, .. } if matches!(name.as_str(), "exists" | "size") => {
            args.iter().find_map(|a| pattern_value(a, true))
        }
        _ => e
            .children()
            .into_iter()
            .find_map(|c| pattern_value(c, false)),
    }
}

pub(crate) fn unknown_function(pos: Pos, name: &str) -> crate::error::CypherError {
    crate::error::semantic(
        pos,
        "UnknownFunction",
        format!("there is no function {name}()"),
    )
}
