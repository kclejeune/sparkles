//! Filters evaluated on vocabulary keys.
//!
//! String and language-tag tests over a single variable (`CONTAINS(?v, "x")`,
//! `REGEX(STR(?v), "…")`, `LANGMATCHES(LANG(?v), "en")`, …) can be answered from the
//! stored key of a term (`"lexical 0xFF @lang`, `<iri`) without building a [`Value`] —
//! and its heap-allocated strings — for every term. Only shapes whose outcome can be read
//! straight off the key are compiled; ids that are not stored terms (inline numbers and
//! dates, blank nodes, unbound) are left to the general evaluator.

use super::expr::{CmpOp, Expr, Func, lang_matches_bytes};
use super::table::VarId;
use super::value::Value;
use crate::id::KEY_SEP;
use spargebra::algebra::Function;
use std::sync::Arc;

/// What a test reads from the term.
#[derive(Clone, Copy)]
enum Arg {
    /// `?v` as a string-literal argument (simple, `xsd:string` or language-tagged)
    Term,
    /// `STR(?v)`: the IRI or the lexical form of any literal
    Str,
}

#[derive(Clone)]
enum Test {
    /// A string length compared with an integer constant.
    Length { arg: Arg, op: CmpOp, bound: i64 },
    /// `CONTAINS` / `STRSTARTS` / `STRENDS` with a constant second argument
    Str {
        f: Function,
        arg: Arg,
        needle: Arc<str>,
        /// substring search for `CONTAINS`, built once for the needle
        finder: Box<memchr::memmem::Finder<'static>>,
        lang: Option<(Arc<str>, Option<oxrdf::BaseDirection>)>,
    },
    Regex {
        arg: Arg,
        /// the query's program, or `None` in a filter compiled only for its prefixes
        re: Option<super::query_regex::RegexHandle>,
        /// the text every match starts with, for a pattern anchored at the start
        prefix: Option<Arc<str>>,
        /// conservative byte-level mandatory-literal prefilter run on raw key bytes
        /// before UTF-8 validation and the regex engine
        prefilter: Option<RegexPrefilter>,
    },
    /// `LANGMATCHES(LANG(?v), "range")`
    LangMatches(Arc<str>),
}

fn length_test(e: &Expr, v: VarId) -> Option<Test> {
    fn integer(e: &Expr) -> Option<i64> {
        match e {
            Expr::Const(id) if id.tag() == crate::id::Tag::Int => Some(id.as_i64()),
            Expr::Lit(_, Value::Integer(n)) => Some(i64::from(*n)),
            _ => None,
        }
    }
    let Expr::Cmp(a, b, op) = e else { return None };
    let (length, constant, op) = match (&**a, &**b) {
        (Expr::Call(Func::Builtin(Function::StrLen), args), constant) => {
            (args, integer(constant)?, *op)
        }
        (constant, Expr::Call(Func::Builtin(Function::StrLen), args)) => {
            let reverse = match op {
                CmpOp::Lt => CmpOp::Gt,
                CmpOp::Le => CmpOp::Ge,
                CmpOp::Gt => CmpOp::Lt,
                CmpOp::Ge => CmpOp::Le,
            };
            (args, integer(constant)?, reverse)
        }
        _ => return None,
    };
    let [arg] = length.as_slice() else {
        return None;
    };
    Some(Test::Length {
        arg: Arg::of(arg, v)?,
        op,
        bound: constant,
    })
}

/// Where a key filter's regular expressions come from.
#[derive(Clone, Copy)]
enum Programs<'a> {
    /// the query's charged programs
    Query(&'a super::ctx::Ctx),
    /// uncharged programs of the filter's own, for the tests of the filter alone
    #[cfg_attr(not(test), allow(dead_code))]
    Own,
    /// none, for a filter that only gives its prefixes
    None,
}

/// A conjunction of key tests over one variable.
#[derive(Clone)]
pub struct KeyFilter(Vec<Test>, Option<Arc<super::ctx::RetainedCharge>>);

/// A stored term key split into its parts, borrowed. The parts are not checked to be
/// UTF-8 up front: the byte tests give the answer of the string tests on UTF-8, and a
/// key that passes them all is checked before it counts as a match.
enum Key<'a> {
    Iri(&'a [u8]),
    Literal {
        lex: &'a [u8],
        /// language tag without the base direction
        lang: Option<&'a [u8]>,
        /// RDF 1.2 base direction (`--ltr` / `--rtl`), present only with `lang`
        dir: Option<oxrdf::BaseDirection>,
        /// datatype other than `xsd:string` / `rdf:langString` / `rdf:dirLangString`
        typed: bool,
    },
    /// blank node or triple term
    Other,
}

fn split(key: &[u8]) -> Key<'_> {
    match key.first() {
        Some(b'<') => Key::Iri(&key[1..]),
        Some(b'"') => {
            // the separator byte never occurs in UTF-8, so the last one ends the lexical form
            let sep = memchr::memrchr(KEY_SEP, key).unwrap_or(key.len());
            let lex = &key[1..sep];
            let suffix = key.get(sep + 1..).unwrap_or(&[]);
            match suffix.first() {
                None => Key::Literal {
                    lex,
                    lang: None,
                    dir: None,
                    typed: false,
                },
                Some(b'@') => {
                    let tag = &suffix[1..];
                    let (lang, dir) = match tag.len().checked_sub(5) {
                        Some(i) if tag[i..] == *b"--ltr" => {
                            (&tag[..i], Some(oxrdf::BaseDirection::Ltr))
                        }
                        Some(i) if tag[i..] == *b"--rtl" => {
                            (&tag[..i], Some(oxrdf::BaseDirection::Rtl))
                        }
                        _ => (tag, None),
                    };
                    Key::Literal {
                        lex,
                        lang: Some(lang),
                        dir,
                        typed: false,
                    }
                }
                Some(_) => Key::Literal {
                    lex,
                    lang: None,
                    dir: None,
                    typed: true,
                },
            }
        }
        _ => Key::Other,
    }
}

/// `s` as a string when it is UTF-8. ASCII, the common case, is checked here with a
/// word-at-a-time scan before the general validator runs. Every site of the filter calls
/// this one function, and it stays out of line so that the scan does not grow
/// [`KeyFilter::test_with`].
#[inline(never)]
fn utf8(s: &[u8]) -> Option<&str> {
    if s.is_ascii() {
        // SAFETY: every sequence of ASCII bytes is UTF-8.
        Some(unsafe { std::str::from_utf8_unchecked(s) })
    } else {
        std::str::from_utf8(s).ok()
    }
}

impl Key<'_> {
    /// Whether the parts the tests read are UTF-8 (a key that is not is no string).
    fn valid(&self) -> bool {
        let ok = |b: &[u8]| utf8(b).is_some();
        match self {
            Key::Iri(i) => ok(i),
            Key::Literal { lex, lang, .. } => ok(lex) && lang.is_none_or(ok),
            Key::Other => false,
        }
    }
}

/// Language tag bytes and optional RDF 1.2 base direction read from a key.
type KeyLang<'a> = (&'a [u8], Option<oxrdf::BaseDirection>);

impl Arg {
    fn of(e: &Expr, v: VarId) -> Option<Arg> {
        match e {
            Expr::Var(x) if *x == v => Some(Arg::Term),
            Expr::Call(Func::Builtin(Function::Str), a) if matches!(a.as_slice(), [Expr::Var(x)] if *x == v) => {
                Some(Arg::Str)
            }
            _ => None,
        }
    }

    /// The string, language tag and base direction the function sees; `None` on a type error.
    fn read<'a>(self, key: &Key<'a>) -> Option<(&'a [u8], Option<KeyLang<'a>>)> {
        match (self, key) {
            (
                Arg::Term,
                Key::Literal {
                    lex,
                    lang,
                    dir,
                    typed: false,
                },
            ) => Some((lex, lang.map(|l| (l, *dir)))),
            (Arg::Str, Key::Iri(i)) => Some((i, None)),
            (Arg::Str, Key::Literal { lex, .. }) => Some((lex, None)),
            _ => None,
        }
    }
}

/// A constant simple literal / `xsd:string`.
fn const_str(e: &Expr) -> Option<&str> {
    match e {
        Expr::Lit(_, Value::Str(s)) => Some(s),
        _ => None,
    }
}

impl KeyFilter {
    /// Compile filter conjuncts over `v` with the query's charged regular expressions,
    /// in both accounting modes. `None` unless every conjunct is a supported test, or
    /// when the filter's state does not fit the budget.
    pub(super) fn new_for(ctx: &super::ctx::Ctx, exprs: &[Expr], v: VarId) -> Option<Self> {
        let bytes = Self::cursor_scratch_bytes(
            exprs,
            v,
            rayon::current_num_threads().saturating_mul(4096),
        )?;
        let charge = ctx.retained_charge(bytes).ok()?;
        let mut filter = Self::compile(Programs::Query(ctx), exprs, v)?;
        filter.1 = charge.map(Arc::new);
        Some(filter)
    }

    /// [`KeyFilter::key_prefixes`] of the filter [`KeyFilter::new_for`] would compile,
    /// without compiling its regular expressions, for the planner's estimates.
    pub(super) fn plan_prefixes<'a>(
        exprs: impl IntoIterator<Item = &'a Expr>,
        v: VarId,
    ) -> Option<Vec<Vec<u8>>> {
        Self::compile(Programs::None, exprs, v)?.key_prefixes()
    }

    /// The most that [`KeyFilter::plan_prefixes`] allocates for the conjunct `e` of its
    /// list over `v`: the slots of its tests in a list that grows by doubling, each
    /// substring test's boxed finder with its copy of the needle, each regular
    /// expression's anchored prefix as it grows and as shared text, each language range,
    /// and the at most two prefixes the filter gives. Conjuncts that are no key test
    /// add nothing.
    pub(super) fn plan_prefixes_bytes(e: &Expr, v: VarId) -> usize {
        fn walk(e: &Expr, v: VarId, tests: &mut usize, heap: &mut usize, longest: &mut usize) {
            if length_test(e, v).is_some() {
                *tests += 1;
                return;
            }
            if let Expr::And(a, b) = e {
                walk(a, v, tests, heap, longest);
                walk(b, v, tests, heap, longest);
                return;
            }
            let Expr::Call(Func::Builtin(f), args) = e else {
                return;
            };
            let (text, bytes) = match (f, args.as_slice()) {
                (Function::Contains | Function::StrStarts | Function::StrEnds, [_, n]) => {
                    let s = match n {
                        Expr::Lit(_, Value::Str(s)) => s.len(),
                        Expr::Lit(_, Value::Lang(s, _) | Value::LangDir(s, _, _)) => s.len(),
                        _ => return,
                    };
                    (
                        s,
                        size_of::<memchr::memmem::Finder<'static>>().saturating_add(s),
                    )
                }
                (Function::Regex, [_, p, ..]) => {
                    let Some(p) = const_str(p) else { return };
                    (p.len(), p.len().saturating_mul(3).saturating_add(32))
                }
                (Function::LangMatches, [_, r]) => {
                    let Some(r) = const_str(r) else { return };
                    (0, r.len().saturating_add(16))
                }
                _ => return,
            };
            *tests += 1;
            *heap = heap.saturating_add(bytes);
            *longest = (*longest).max(text);
        }
        let (mut tests, mut heap, mut longest) = (0, 0, 0);
        walk(e, v, &mut tests, &mut heap, &mut longest);
        if tests == 0 {
            return 0;
        }
        tests
            .max(4)
            .saturating_mul(2 * size_of::<Test>())
            .saturating_add(heap)
            .saturating_add(longest.saturating_add(1).saturating_mul(2))
            .saturating_add(3 * size_of::<Vec<u8>>())
    }

    /// Reserve cursor metadata before compiling key tests. Regex programs and
    /// optional worker-local match caches carry separate query-owned charges.
    /// Include the finder/prefix copies of every possible 4,096-ID work item.
    pub(super) fn cursor_scratch_bytes(exprs: &[Expr], v: VarId, rows: usize) -> Option<u64> {
        fn bytes(e: &Expr, v: VarId) -> Option<u64> {
            if length_test(e, v).is_some() {
                return Some(1024);
            }
            if let Expr::And(a, b) = e {
                return Some(bytes(a, v)?.saturating_add(bytes(b, v)?));
            }
            let Expr::Call(Func::Builtin(f), args) = e else {
                return None;
            };
            let strings = match (f, args.as_slice()) {
                (Function::Contains | Function::StrStarts | Function::StrEnds, [a, n]) => {
                    Arg::of(a, v)?;
                    match n {
                        Expr::Lit(_, Value::Str(s)) => s.len(),
                        Expr::Lit(_, Value::Lang(s, l) | Value::LangDir(s, l, _)) => {
                            s.len().saturating_add(l.len())
                        }
                        _ => return None,
                    }
                }
                (Function::LangMatches, [Expr::Call(Func::Builtin(Function::Lang), l), r]) if matches!(l.as_slice(), [Expr::Var(x)] if *x == v) => {
                    const_str(r)?.len()
                }
                (Function::Regex, [a, p, flags @ ..]) if flags.len() <= 1 => {
                    Arg::of(a, v)?;
                    let flags = match flags {
                        [f] => const_str(f)?,
                        _ => "",
                    };
                    let strings = const_str(p)?.len().saturating_add(flags.len());
                    return Some((strings as u64).saturating_mul(8).saturating_add(4096));
                }
                _ => return None,
            };
            Some((strings as u64).saturating_mul(4).saturating_add(1024))
        }
        let mut total = 0u64;
        for e in exprs {
            total = total.saturating_add(bytes(e, v)?);
        }
        Some(total.saturating_mul(rows.div_ceil(4096).saturating_add(1) as u64))
    }

    /// Compile filter conjuncts over `v` with uncharged programs of their own; `None`
    /// unless every conjunct is a supported test.
    #[cfg(test)]
    pub fn new(exprs: &[Expr], v: VarId) -> Option<KeyFilter> {
        Self::compile(Programs::Own, exprs, v)
    }

    fn compile<'a>(
        ctx: Programs<'_>,
        exprs: impl IntoIterator<Item = &'a Expr>,
        v: VarId,
    ) -> Option<KeyFilter> {
        fn add(ctx: Programs<'_>, e: &Expr, v: VarId, out: &mut Vec<Test>) -> Option<()> {
            if let Some(test) = length_test(e, v) {
                out.push(test);
                return Some(());
            }
            let Expr::Call(Func::Builtin(f), args) = e else {
                // an error in either side of `&&` makes the filter false, as does `false`
                if let Expr::And(a, b) = e {
                    add(ctx, a, v, out)?;
                    return add(ctx, b, v, out);
                }
                return None;
            };
            out.push(match (f, args.as_slice()) {
                (Function::Contains | Function::StrStarts | Function::StrEnds, [a, n]) => {
                    let (needle, lang) = match n {
                        Expr::Lit(_, Value::Str(s)) => (s.clone(), None),
                        Expr::Lit(_, Value::Lang(s, l)) => (s.clone(), Some((l.clone(), None))),
                        Expr::Lit(_, Value::LangDir(s, l, d)) => {
                            (s.clone(), Some((l.clone(), Some(*d))))
                        }
                        _ => return None,
                    };
                    Test::Str {
                        f: f.clone(),
                        arg: Arg::of(a, v)?,
                        finder: Box::new(memchr::memmem::Finder::new(needle.as_bytes()).into_owned()),
                        needle,
                        lang,
                    }
                }
                (Function::Regex, [a, p, flags @ ..]) if flags.len() <= 1 => {
                    let flags = match flags {
                        [f] => const_str(f)?,
                        _ => "",
                    };
                    let pattern = const_str(p)?;
                    let arg = Arg::of(a, v)?;
                    let re = match ctx {
                        Programs::Query(ctx) => Some(ctx.regex(pattern, flags).ok()??.handle()),
                        Programs::Own => Some(Arc::new(
                            super::query_regex::RegexState::compile(None, pattern, flags).ok()??,
                        )
                        .handle()),
                        Programs::None => None,
                    };
                    let prefix: Option<Arc<str>> = regex_prefix(pattern, flags).map(Into::into);
                    let prefilter = if matches!(ctx, Programs::None) {
                        None
                    } else {
                        extract_regex_prefilter(pattern, flags, prefix.as_deref())
                    };
                    Test::Regex {
                        arg,
                        re,
                        prefix,
                        prefilter,
                    }
                }
                (Function::LangMatches, [Expr::Call(Func::Builtin(Function::Lang), l), r])
                    if matches!(l.as_slice(), [Expr::Var(x)] if *x == v) =>
                {
                    Test::LangMatches(const_str(r)?.into())
                }
                _ => return None,
            });
            Some(())
        }
        let mut tests = Vec::new();
        for e in exprs {
            add(ctx, e, v, &mut tests)?;
        }
        (!tests.is_empty()).then_some(KeyFilter(tests, None))
    }

    /// Key prefixes that every stored term passing the filter starts with, in key
    /// order: those of the strings a conjunct's `STRSTARTS` or start-anchored `REGEX`
    /// requires (literals for `?v`, literals and IRIs for `STR(?v)`). `None` when no
    /// conjunct fixes a start.
    pub fn key_prefixes(&self) -> Option<Vec<Vec<u8>>> {
        self.0.iter().find_map(|t| {
            let (arg, start): (Arg, &str) = match t {
                Test::Str {
                    f: Function::StrStarts,
                    arg,
                    needle,
                    ..
                } => (*arg, needle),
                Test::Regex {
                    arg,
                    prefix: Some(p),
                    ..
                } => (*arg, p),
                _ => return None,
            };
            if start.is_empty() {
                return None;
            }
            let key = |first: u8| [&[first], start.as_bytes()].concat();
            Some(match arg {
                Arg::Term => vec![key(b'"')],
                Arg::Str => vec![key(b'"'), key(b'<')],
            })
        })
    }

    /// Whether every term passing this filter must be a literal (`"…`), never an IRI or
    /// triple term.
    pub(super) fn only_literals(&self) -> bool {
        self.0.iter().any(|t| {
            matches!(
                t,
                Test::LangMatches(_)
                    | Test::Length { arg: Arg::Term, .. }
                    | Test::Str { arg: Arg::Term, .. }
                    | Test::Regex { arg: Arg::Term, .. }
            )
        })
    }

    /// Sorted, disjoint base-vocabulary id ranges `[lo, hi)` that can pass this filter.
    /// When a conjunct fixes an anchored prefix, uses [`Vocab::prefix_range`]; otherwise
    /// narrows by term kind (`"…` literals, and `<…` IRIs when `STR(?v)` is tested),
    /// skipping IRIs for literal-only filters and triple terms for all key filters.
    pub(super) fn vocab_spans(&self, vocab: &crate::vocab::Vocab) -> Vec<(u64, u64)> {
        if let Some(prefixes) = self.key_prefixes() {
            let mut spans: Vec<(u64, u64)> = prefixes
                .iter()
                .map(|p| vocab.prefix_range(p))
                .filter(|(a, b)| a < b)
                .collect();
            spans.sort_unstable();
            return spans;
        }
        let mut spans = Vec::with_capacity(2);
        if vocab.first_triple() > 0 {
            spans.push((0, vocab.first_triple()));
        }
        if !self.only_literals() && vocab.first_iri() < vocab.len() {
            spans.push((vocab.first_iri(), vocab.len()));
        }
        spans
    }

    /// Compile a fixed-size, heap-free raw-block prefilter for `vocab` from any
    /// mandatory literals (`>= 3` bytes) in `CONTAINS` / `STRSTARTS` / `STRENDS` / `REGEX`
    /// conjuncts. `None` when no selective block-level check can be proven.
    pub(super) fn block_prefilter(
        &self,
        vocab: &crate::vocab::Vocab,
    ) -> Option<VocabBlockPrefilter> {
        VocabBlockPrefilter::compile(self, vocab)
    }

    /// Whether the term with this key passes (type errors fail the filter).
    #[cfg(test)]
    pub fn test(&self, key: &[u8]) -> bool {
        self.test_with(key, |_, re, s| {
            re.as_ref()
                .expect("a tested filter has compiled its regular expressions")
                .is_match(s)
        })
    }

    /// The filter as this thread tests many keys with it, with the thread's copy of each
    /// regular expression found once rather than for each key. Each copy is found at the
    /// first search of its expression, as an unbound test finds it, so that a worker's
    /// optional cache is admitted only after the storage the first key needed.
    pub(super) fn bind(&self) -> BoundKeyFilter<'_> {
        let regexes = self
            .0
            .iter()
            .filter(|t| matches!(t, Test::Regex { .. }))
            .count();
        BoundKeyFilter {
            filter: self,
            matchers: (0..regexes).map(|_| std::cell::OnceCell::new()).collect(),
        }
    }

    /// [`KeyFilter::test`] with `regex(i, program, text)` matching the `i`th regular
    /// expression of the filter.
    #[inline]
    fn test_with<'s>(
        &'s self,
        key: &[u8],
        mut regex: impl FnMut(usize, &'s Option<super::query_regex::RegexHandle>, &str) -> bool,
    ) -> bool {
        let key = split(key);
        let mut regexes = 0;
        // UTF-8 is self-synchronizing: a byte match of a UTF-8 needle in a UTF-8 string
        // is a match of the strings
        self.0.iter().all(|t| match t {
            Test::Length { arg, op, bound } => {
                arg.read(&key).and_then(|(s, _)| utf8(s)).is_some_and(|s| {
                    let n = s.chars().count() as u64;
                    if *bound < 0 {
                        return matches!(op, CmpOp::Gt | CmpOp::Ge);
                    }
                    let bound = *bound as u64;
                    match op {
                        CmpOp::Lt => n < bound,
                        CmpOp::Le => n <= bound,
                        CmpOp::Gt => n > bound,
                        CmpOp::Ge => n >= bound,
                    }
                })
            }
            Test::Str {
                f,
                arg,
                needle,
                finder,
                lang,
            } => arg.read(&key).is_some_and(|(s, l)| {
                compatible_bytes(l, lang.as_ref().map(|(tag, dir)| (tag.as_ref(), *dir)))
                    && match f {
                        Function::Contains => finder.find(s).is_some(),
                        Function::StrStarts => s.starts_with(needle.as_bytes()),
                        _ => s.ends_with(needle.as_bytes()),
                    }
            }),
            Test::Regex {
                arg, re, prefilter, ..
            } => {
                let i = regexes;
                regexes += 1;
                arg.read(&key).is_some_and(|(s, _)| {
                    prefilter.as_ref().is_none_or(|pf| pf.matches(s))
                        && utf8(s).is_some_and(|s| regex(i, re, s))
                })
            }
            Test::LangMatches(range) => match &key {
                // Basic language filtering only compares bytes. The final validity
                // check rejects malformed UTF-8 after all predicates pass.
                Key::Literal { lang, .. } => {
                    lang_matches_bytes(lang.unwrap_or_default(), range.as_bytes())
                }
                _ => false,
            },
        }) && key.valid()
    }
}

/// A key filter as one thread tests many keys with it, from [`KeyFilter::bind`].
pub(super) struct BoundKeyFilter<'a> {
    filter: &'a KeyFilter,
    /// the thread's program of each regular expression of the filter, in order, found
    /// at its first search
    matchers: Vec<std::cell::OnceCell<super::query_regex::Matcher<'a>>>,
}

impl BoundKeyFilter<'_> {
    /// [`KeyFilter::test`] on this thread.
    #[inline]
    pub(super) fn test(&self, key: &[u8]) -> bool {
        self.filter.test_with(key, |i, re, s| {
            self.matchers[i]
                .get_or_init(|| {
                    re.as_ref()
                        .expect("a tested filter has compiled its regular expressions")
                        .matcher()
                })
                .is_match(s)
        })
    }

    /// Test sorted, deduplicated base-vocabulary `payloads` against this filter, writing
    /// each match outcome into `hit` (which must be pre-initialized to `false` and have
    /// the same length as `payloads`). Skips whole front-coded blocks that `block_pf`
    /// proves cannot match, admits decode scratch through `ctx`, and polls `ctx.check()`.
    pub(super) fn test_vocab_payloads(
        &self,
        ctx: &super::ctx::Ctx,
        vocab: &crate::vocab::Vocab,
        payloads: &[u64],
        block_pf: Option<VocabBlockPrefilter>,
        hit: &mut [bool],
    ) -> crate::error::Result<()> {
        debug_assert_eq!(payloads.len(), hit.len());
        if payloads.is_empty() {
            return Ok(());
        }
        let scratch = ctx.charge(0)?;
        let mut reserved = 0u64;
        let mut j = 0usize;
        let mut examined = 0usize;
        let reserve = |need: usize| {
            ctx.check()?;
            let bytes = (need as u64).saturating_mul(2);
            scratch.add(bytes.saturating_sub(reserved))?;
            reserved = bytes;
            Ok::<(), crate::error::Error>(())
        };
        let on_key = |p: u64, key: &[u8]| {
            while payloads[j] != p {
                j += 1;
            }
            if examined.is_multiple_of(1024) {
                ctx.check()?;
            }
            examined += 1;
            hit[j] = self.test(key);
            Ok::<(), crate::error::Error>(())
        };
        if let Some(bp) = block_pf {
            let uncompressed = bp.fsst_split.is_none();
            let mut blocks_checked = 0usize;
            let mut blocks_skipped = 0usize;
            let mut active = true;
            let mut bytes_since_check = 0usize;
            let mut poll = || ctx.check();
            vocab.get_sorted_checked_filtered(
                payloads,
                |b, raw| {
                    if !active && raw.len() <= 8192 {
                        bytes_since_check = bytes_since_check.saturating_add(raw.len());
                        if bytes_since_check >= RAW_BLOCK_POLL_BYTES {
                            poll()?;
                            bytes_since_check = 0;
                        }
                        return Ok(true);
                    }
                    if blocks_checked.is_multiple_of(256) {
                        poll()?;
                    }
                    blocks_checked += 1;
                    let may =
                        bp.may_match_block_checked(b, raw, &mut bytes_since_check, &mut poll)?;
                    if !may {
                        blocks_skipped += 1;
                    } else if uncompressed && blocks_checked == 16 && blocks_skipped == 0 {
                        // On small uncompressed front-coded blocks (<= 8 KiB), if the first
                        // 16 blocks all pass the single-byte raw checks, skip redundant
                        // pre-scans for subsequent small blocks while still filtering large
                        // blocks and maintaining byte-bounded cancellation polling.
                        active = false;
                    }
                    Ok(may)
                },
                reserve,
                on_key,
            )
        } else {
            vocab.get_sorted_checked(payloads, reserve, on_key)
        }
    }
}

/// The text every match of an XPath `pattern` starts with, when the pattern is anchored
/// at the start (`^abc…`) and has no alternation. Flags other than `s` give none: `i`
/// folds case, `m` anchors at every line, `x` drops spaces and `q` reads the pattern as
/// text.
fn regex_prefix(pattern: &str, flags: &str) -> Option<String> {
    if !flags.chars().all(|c| c == 's') || pattern.contains('|') {
        return None;
    }
    let mut chars = pattern.strip_prefix('^')?.chars().peekable();
    let mut out = String::new();
    while let Some(&c) = chars.peek() {
        if !(c.is_alphanumeric() || " /:-_#@%=,;'\"<>!~&".contains(c)) {
            break;
        }
        chars.next();
        // a quantifier that allows no occurrence applies to the character before it
        if matches!(chars.peek(), Some('?' | '*' | '{')) {
            break;
        }
        out.push(c);
    }
    (!out.is_empty()).then_some(out)
}

/// [`super::expr::compatible`] on the bytes of a language tag and optional base
/// direction: the needle's tag and base direction, if it has a tag, must equal the
/// string's (ignoring ASCII case on the language tag).
fn compatible_bytes(a: Option<KeyLang<'_>>, b: super::value::StringLang<'_>) -> bool {
    match (a, b) {
        (_, None) => true,
        (Some((x, dx)), Some((y, dy))) => x.eq_ignore_ascii_case(y.as_bytes()) && dx == dy,
        (None, Some(_)) => false,
    }
}

// ---- Mandatory-literal prefiltering for REGEX and block-level skipping ----------------

/// Minimum byte length of a proven mandatory literal substring required to engage
/// key-level and block-level prefiltering.
const MIN_PREFILTER_BYTES: usize = 3;
/// Patterns longer than this skip mandatory-literal parsing and fall back to the regex.
const MAX_PATTERN_BYTES: usize = 2048;
/// Maximum parenthesized group nesting depth accepted by the conservative regex parser.
const MAX_PARSE_DEPTH: usize = 4;
/// Maximum regex AST steps accepted by the conservative parser before bailing out.
const MAX_PARSE_NODES: usize = 512;
/// Maximum cumulative extracted literal bytes tracked during regex parsing.
const MAX_PARSED_LIT_BYTES: usize = 4096;
/// Maximum byte length retained for one extracted mandatory literal.
const MAX_LIT_LEN: usize = 256;
/// Maximum clauses retained in a compiled [`RegexPrefilter`].
const MAX_CLAUSES: usize = 4;
/// Maximum alternation branches converted into an [`PrefilterClause::AnyOf`] clause.
const MAX_ANY_BRANCHES: usize = 4;
/// Maximum total literal finders across all clauses of one [`RegexPrefilter`].
const MAX_TOTAL_LITS: usize = 6;
/// Maximum raw-byte checks per FSST table in a [`VocabBlockPrefilter`].
const MAX_BLOCK_CHECKS: usize = 3;
/// Maximum number of raw bytes in an FSST code mask considered selective enough to check.
const MAX_FSST_MASK_POPCOUNT: u16 = 24;
/// Byte stride for cooperative cancellation polling while scanning raw front-coded blocks.
const RAW_BLOCK_POLL_BYTES: usize = 64 << 10;

/// Whether a lowercased ASCII byte `b` has no non-ASCII Unicode simple case-fold partner
/// under Rust `regex` (`(?i)`).
///
/// Under Unicode simple case folding (`CaseFolding.txt` statuses `C` and `S`), only
/// `'k'`/`'K'` (`U+212A` KELVIN SIGN `K`) and `'s'`/`'S'` (`U+017F` LATIN SMALL LETTER
/// LONG S `ſ`) fold with non-ASCII code points.
#[inline]
fn is_unicode_icase_safe(b: u8) -> bool {
    debug_assert!(b.is_ascii() && !b.is_ascii_uppercase());
    b != b'k' && b != b's'
}

/// Heuristic rarity rank for picking a SIMD search anchor byte (higher = rarer).
fn byte_rarity(b: u8, icase: bool) -> u8 {
    if b >= 0x80 {
        return 240;
    }
    let b = if icase { b.to_ascii_lowercase() } else { b };
    match b {
        0..=0x1F | 0x7F => 225,
        b'Q' | b'Z' | b'X' | b'J' => 215,
        b'A'..=b'Z' => 195,
        b'q' | b'z' | b'x' | b'j' => 180,
        b'k' | b'v' | b'w' | b'y' => 155,
        b'f' | b'b' | b'g' | b'p' | b'm' => 135,
        b'0'..=b'9' => 125,
        b'u' | b'c' | b'd' | b'l' | b'h' => 105,
        b'r' | b'n' | b'i' | b'o' | b's' | b'a' | b't' | b'e' => 85,
        b' ' | b'/' | b':' | b'.' | b'-' | b'_' => 45,
        _ => 170,
    }
}

/// Fast SIMD ASCII case-insensitive substring matcher backed by `memchr`/`memchr2`.
#[derive(Clone, Debug)]
struct AsciiIcaseFinder {
    /// Lowercased ASCII bytes (`len() >= MIN_PREFILTER_BYTES`).
    needle: Box<[u8]>,
    /// Position of the rarest byte in `needle`.
    anchor: usize,
    /// True iff every byte in `needle` satisfies [`is_unicode_icase_safe`]. When false,
    /// a non-matching haystack is rejected only when `haystack.is_ascii()`, ensuring
    /// Unicode simple-case-fold partners (`ſ`, `K`) are never dropped.
    unicode_safe: bool,
}

impl AsciiIcaseFinder {
    fn new(lower_ascii: Vec<u8>, unicode_safe: bool) -> Self {
        debug_assert!(lower_ascii.len() >= MIN_PREFILTER_BYTES);
        let anchor = lower_ascii
            .iter()
            .enumerate()
            .max_by_key(|&(_, &b)| (byte_rarity(b, true), !b.is_ascii_alphabetic()))
            .map_or(0, |(i, _)| i);
        Self {
            needle: lower_ascii.into_boxed_slice(),
            anchor,
            unicode_safe,
        }
    }

    #[inline]
    fn matches(&self, haystack: &[u8]) -> bool {
        let m = self.needle.len();
        // Every character in `needle` is 1-byte ASCII, and any Unicode scalar value that
        // folds to it (`ſ` = 2 bytes, `K` = 3 bytes) is at least 1 byte in UTF-8.
        if haystack.len() < m {
            return false;
        }
        let pos = self.anchor;
        let search = &haystack[pos..haystack.len() - (m - 1 - pos)];
        let b = self.needle[pos];
        let found = if b.is_ascii_alphabetic() {
            memchr::memchr2_iter(b, b.to_ascii_uppercase(), search)
                .any(|i| haystack[i..i + m].eq_ignore_ascii_case(&self.needle))
        } else {
            memchr::memchr_iter(b, search)
                .any(|i| haystack[i..i + m].eq_ignore_ascii_case(&self.needle))
        };
        found || (!self.unicode_safe && !haystack.is_ascii())
    }
}

#[derive(Clone)]
enum MandatoryLit {
    Exact(Box<memchr::memmem::Finder<'static>>),
    AsciiIcase(AsciiIcaseFinder),
}

impl MandatoryLit {
    #[inline]
    fn matches(&self, haystack: &[u8]) -> bool {
        match self {
            MandatoryLit::Exact(finder) => finder.find(haystack).is_some(),
            MandatoryLit::AsciiIcase(finder) => finder.matches(haystack),
        }
    }

    /// Best single target byte-set (1 or 2 bytes) that every matching haystack must
    /// contain, safe for raw-block skipping on all UTF-8 keys.
    fn rarest_safe_target(&self) -> Option<([u8; 2], usize, u8)> {
        match self {
            MandatoryLit::Exact(finder) => finder
                .needle()
                .iter()
                .copied()
                .map(|b| ([b, 0], 1, byte_rarity(b, false)))
                .max_by_key(|&(_, _, r)| r),
            MandatoryLit::AsciiIcase(finder) => finder
                .needle
                .iter()
                .copied()
                .filter(|&b| is_unicode_icase_safe(b))
                .map(|b| {
                    if b.is_ascii_alphabetic() {
                        ([b, b.to_ascii_uppercase()], 2, byte_rarity(b, true))
                    } else {
                        ([b, 0], 1, byte_rarity(b, true))
                    }
                })
                .max_by_key(|&(_, len, r)| (r, usize::MAX - len)),
        }
    }
}

#[derive(Clone)]
enum PrefilterClause {
    Single(MandatoryLit),
    AnyOf(Vec<MandatoryLit>),
}

#[derive(Clone)]
struct RegexPrefilter {
    clauses: Vec<PrefilterClause>,
}

impl RegexPrefilter {
    #[inline]
    fn matches(&self, haystack: &[u8]) -> bool {
        self.clauses.iter().all(|clause| match clause {
            PrefilterClause::Single(lit) => lit.matches(haystack),
            PrefilterClause::AnyOf(lits) => lits.iter().any(|lit| lit.matches(haystack)),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LitRun {
    /// Exact UTF-8 bytes when `!icase`, or lowercased ASCII bytes when `icase`.
    bytes: Vec<u8>,
    icase: bool,
}

impl LitRun {
    fn concat_with(&self, other: &Self) -> Option<Self> {
        if self.icase != other.icase {
            return None;
        }
        let total = self.bytes.len().checked_add(other.bytes.len())?;
        if total > MAX_LIT_LEN {
            return None;
        }
        let mut bytes = Vec::with_capacity(total);
        bytes.extend_from_slice(&self.bytes);
        bytes.extend_from_slice(&other.bytes);
        Some(Self {
            bytes,
            icase: self.icase,
        })
    }

    fn common_prefix(&self, other: &Self) -> Option<Self> {
        if self.icase != other.icase {
            return None;
        }
        let mut n = self
            .bytes
            .iter()
            .zip(&other.bytes)
            .take_while(|(a, b)| a == b)
            .count();
        if !self.icase {
            // Back up to a valid UTF-8 character boundary.
            while n > 0 && n < self.bytes.len() && (self.bytes[n] & 0xC0) == 0x80 {
                n -= 1;
            }
        }
        (n > 0).then(|| Self {
            bytes: self.bytes[..n].to_vec(),
            icase: self.icase,
        })
    }

    fn common_suffix(&self, other: &Self) -> Option<Self> {
        if self.icase != other.icase {
            return None;
        }
        let mut n = self
            .bytes
            .iter()
            .rev()
            .zip(other.bytes.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        if !self.icase {
            // Advance start to a valid UTF-8 character boundary.
            while n > 0 && (self.bytes[self.bytes.len() - n] & 0xC0) == 0x80 {
                n -= 1;
            }
        }
        (n > 0).then(|| Self {
            bytes: self.bytes[self.bytes.len() - n..].to_vec(),
            icase: self.icase,
        })
    }
}

#[derive(Clone, Debug)]
enum ClauseSpec {
    Single(LitRun),
    AnyOf(Vec<LitRun>),
}

/// Conservative summary of mandatory literal substrings guaranteed to appear in every
/// match of a regex sub-expression.
#[derive(Clone, Debug)]
struct ExprSummary {
    /// Literal run that every match of this sub-expression starts with.
    prefix: Option<LitRun>,
    /// Literal run that every match of this sub-expression ends with.
    suffix: Option<LitRun>,
    /// True iff this sub-expression matches only the exact literal in `prefix` (or the
    /// empty string when `prefix` is `None`).
    is_exact: bool,
    /// Mandatory clauses guaranteed to occur somewhere inside every match.
    clauses: Vec<ClauseSpec>,
}

impl ExprSummary {
    fn empty() -> Self {
        Self {
            prefix: None,
            suffix: None,
            is_exact: true,
            clauses: Vec::new(),
        }
    }

    fn opaque() -> Self {
        Self {
            prefix: None,
            suffix: None,
            is_exact: false,
            clauses: Vec::new(),
        }
    }

    fn literal_char(c: char, flags: ParseFlags) -> Self {
        let run = if flags.icase {
            if !c.is_ascii() {
                return Self::opaque();
            }
            LitRun {
                bytes: vec![(c as u8).to_ascii_lowercase()],
                icase: true,
            }
        } else {
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            LitRun {
                bytes: s.as_bytes().to_vec(),
                icase: false,
            }
        };
        Self {
            prefix: Some(run.clone()),
            suffix: Some(run),
            is_exact: true,
            clauses: Vec::new(),
        }
    }

    fn push_clause(clauses: &mut Vec<ClauseSpec>, clause: ClauseSpec) {
        if clauses.len() < MAX_CLAUSES * 2 {
            clauses.push(clause);
        }
    }

    fn push_lit(clauses: &mut Vec<ClauseSpec>, lit: &LitRun) {
        if lit.bytes.len() >= MIN_PREFILTER_BYTES {
            Self::push_clause(clauses, ClauseSpec::Single(lit.clone()));
        }
    }

    fn concat(self, rhs: Self) -> Self {
        if self.is_exact && self.prefix.is_none() {
            return rhs;
        }
        if rhs.is_exact && rhs.prefix.is_none() {
            return self;
        }
        if self.is_exact
            && rhs.is_exact
            && let (Some(a), Some(b)) = (&self.prefix, &rhs.prefix)
            && let Some(joined) = a.concat_with(b)
        {
            return Self {
                prefix: Some(joined.clone()),
                suffix: Some(joined),
                is_exact: true,
                clauses: Vec::new(),
            };
        }
        let mut clauses = self.clauses;
        for c in rhs.clauses {
            Self::push_clause(&mut clauses, c);
        }
        let merged = match (&self.suffix, &rhs.prefix) {
            (Some(a), Some(b)) => a.concat_with(b),
            _ => None,
        };
        if let Some(m) = &merged {
            Self::push_lit(&mut clauses, m);
        } else {
            if let Some(a) = &self.suffix {
                Self::push_lit(&mut clauses, a);
            }
            if let Some(b) = &rhs.prefix {
                Self::push_lit(&mut clauses, b);
            }
        }
        let prefix = if self.is_exact {
            match (&self.prefix, &rhs.prefix) {
                (Some(a), Some(b)) => a.concat_with(b).or_else(|| Some(a.clone())),
                (Some(a), None) => Some(a.clone()),
                (None, bp) => bp.clone(),
            }
        } else {
            self.prefix
        };
        let suffix = if rhs.is_exact {
            match (&self.suffix, &rhs.suffix) {
                (Some(a), Some(b)) => a.concat_with(b).or_else(|| Some(b.clone())),
                (None, Some(b)) => Some(b.clone()),
                (asuf, None) => asuf.clone(),
            }
        } else {
            rhs.suffix
        };
        Self {
            prefix,
            suffix,
            is_exact: false,
            clauses,
        }
    }

    fn quantify(mut self, min: usize, max: Option<usize>) -> Self {
        if min == 0 {
            return Self::opaque();
        }
        if min == 1 && max == Some(1) {
            return self;
        }
        if self.is_exact
            && max == Some(min)
            && let Some(p) = &self.prefix
            && let Some(total) = p.bytes.len().checked_mul(min)
            && total <= 64
        {
            let mut bytes = Vec::with_capacity(total);
            for _ in 0..min {
                bytes.extend_from_slice(&p.bytes);
            }
            let run = LitRun {
                bytes,
                icase: p.icase,
            };
            return Self {
                prefix: Some(run.clone()),
                suffix: Some(run),
                is_exact: true,
                clauses: Vec::new(),
            };
        }
        if min >= 2
            && let (Some(suf), Some(pre)) = (&self.suffix, &self.prefix)
            && let Some(joined) = suf.concat_with(pre)
        {
            Self::push_lit(&mut self.clauses, &joined);
        }
        if let Some(p) = &self.prefix {
            Self::push_lit(&mut self.clauses, p);
        }
        if let Some(s) = &self.suffix {
            Self::push_lit(&mut self.clauses, s);
        }
        self.is_exact = false;
        self
    }

    /// Best single mandatory literal run (`>= MIN_PREFILTER_BYTES`) guaranteed by this
    /// expression, used when summarizing each branch of a small alternation.
    fn best_single_lit(&self) -> Option<LitRun> {
        fn consider<'a>(best: &mut Option<&'a LitRun>, run: &'a LitRun) {
            if run.bytes.len() < MIN_PREFILTER_BYTES {
                return;
            }
            let replace = match *best {
                None => true,
                Some(cur) => (!run.icase, run.bytes.len()) > (!cur.icase, cur.bytes.len()),
            };
            if replace {
                *best = Some(run);
            }
        }
        let mut best: Option<&LitRun> = None;
        if let Some(p) = &self.prefix {
            consider(&mut best, p);
        }
        if let Some(s) = &self.suffix {
            consider(&mut best, s);
        }
        for c in &self.clauses {
            if let ClauseSpec::Single(run) = c {
                consider(&mut best, run);
            }
        }
        best.cloned()
    }

    fn lit_bytes(&self) -> usize {
        let p = self.prefix.as_ref().map_or(0, |r| r.bytes.len());
        let s = self.suffix.as_ref().map_or(0, |r| r.bytes.len());
        let c: usize = self
            .clauses
            .iter()
            .map(|cl| match cl {
                ClauseSpec::Single(r) => r.bytes.len(),
                ClauseSpec::AnyOf(rs) => rs.iter().map(|r| r.bytes.len()).sum(),
            })
            .sum();
        p.saturating_add(s).saturating_add(c)
    }

    fn alt(branches: Vec<Self>) -> Self {
        debug_assert!(branches.len() >= 2);
        let mut common_pre = branches[0].prefix.clone();
        let mut common_suf = branches[0].suffix.clone();
        for b in &branches[1..] {
            common_pre = match (&common_pre, &b.prefix) {
                (Some(a), Some(bp)) => a.common_prefix(bp),
                _ => None,
            };
            common_suf = match (&common_suf, &b.suffix) {
                (Some(a), Some(bs)) => a.common_suffix(bs),
                _ => None,
            };
        }
        let mut clauses = Vec::new();
        if let Some(p) = &common_pre {
            Self::push_lit(&mut clauses, p);
        }
        if let Some(s) = &common_suf {
            Self::push_lit(&mut clauses, s);
        }
        if branches.len() <= MAX_ANY_BRANCHES {
            let mut lits = Vec::with_capacity(branches.len());
            let mut all_have = true;
            for b in &branches {
                if let Some(lit) = b.best_single_lit() {
                    if !lits.contains(&lit) {
                        lits.push(lit);
                    }
                } else {
                    all_have = false;
                    break;
                }
            }
            if all_have && !lits.is_empty() {
                if lits.len() == 1 {
                    Self::push_clause(&mut clauses, ClauseSpec::Single(lits.pop().unwrap()));
                } else {
                    Self::push_clause(&mut clauses, ClauseSpec::AnyOf(lits));
                }
            }
        }
        Self {
            prefix: common_pre,
            suffix: common_suf,
            is_exact: false,
            clauses,
        }
    }
}

#[derive(Clone, Copy)]
struct ParseFlags {
    icase: bool,
}

enum Atom {
    Expr(ExprSummary),
    Assertion,
    FlagDirective,
}

struct RegexParser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
    nodes: usize,
    lit_bytes: usize,
}

impl<'a> RegexParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
            nodes: 0,
            lit_bytes: 0,
        }
    }

    #[inline]
    fn bump_node(&mut self) -> Result<(), ()> {
        self.nodes += 1;
        if self.nodes > MAX_PARSE_NODES {
            Err(())
        } else {
            Ok(())
        }
    }

    #[inline]
    fn charge_lit_bytes(&mut self, bytes: usize) -> Result<(), ()> {
        self.lit_bytes = self.lit_bytes.saturating_add(bytes);
        if self.lit_bytes > MAX_PARSED_LIT_BYTES {
            Err(())
        } else {
            Ok(())
        }
    }

    #[inline]
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    #[inline]
    fn next_char(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn parse_alt(&mut self, flags: &mut ParseFlags, top: bool) -> Result<ExprSummary, ()> {
        self.bump_node()?;
        let first = self.parse_concat(flags, top)?;
        if self.peek() != Some('|') {
            return Ok(first);
        }
        let mut branches = Vec::with_capacity(MAX_ANY_BRANCHES);
        branches.push(first);
        while self.peek() == Some('|') {
            if branches.len() >= MAX_ANY_BRANCHES {
                return Err(());
            }
            self.next_char();
            branches.push(self.parse_concat(flags, top)?);
        }
        let summary = ExprSummary::alt(branches);
        self.charge_lit_bytes(summary.lit_bytes())?;
        Ok(summary)
    }

    fn parse_concat(&mut self, flags: &mut ParseFlags, top: bool) -> Result<ExprSummary, ()> {
        let mut acc = ExprSummary::empty();
        while let Some(c) = self.peek() {
            match c {
                '|' => break,
                ')' => {
                    if top {
                        return Err(());
                    }
                    break;
                }
                _ => {
                    let atom = self.parse_atom(flags)?;
                    match atom {
                        Atom::FlagDirective => {
                            if self.parse_quantifier()?.is_some() {
                                return Err(());
                            }
                        }
                        Atom::Assertion => {
                            if self.parse_quantifier()?.is_some() {
                                return Err(());
                            }
                            acc = acc.concat(ExprSummary::opaque());
                        }
                        Atom::Expr(mut summary) => {
                            let before = summary.lit_bytes();
                            if let Some((min, max)) = self.parse_quantifier()? {
                                summary = summary.quantify(min, max);
                                self.charge_lit_bytes(summary.lit_bytes().saturating_sub(before))?;
                            }
                            let acc_before = acc.lit_bytes();
                            let rhs_bytes = summary.lit_bytes();
                            acc = acc.concat(summary);
                            self.charge_lit_bytes(
                                acc.lit_bytes()
                                    .saturating_sub(acc_before.saturating_add(rhs_bytes)),
                            )?;
                        }
                    }
                }
            }
        }
        if acc.lit_bytes() > MAX_PARSED_LIT_BYTES {
            return Err(());
        }
        Ok(acc)
    }

    fn parse_atom(&mut self, flags: &mut ParseFlags) -> Result<Atom, ()> {
        self.bump_node()?;
        let Some(c) = self.next_char() else {
            return Err(());
        };
        match c {
            '(' => self.parse_group(flags),
            '[' => {
                self.skip_char_class()?;
                Ok(Atom::Expr(ExprSummary::opaque()))
            }
            '\\' => self.parse_escape(*flags),
            '.' => Ok(Atom::Expr(ExprSummary::opaque())),
            '^' | '$' => Ok(Atom::Assertion),
            '*' | '+' | '?' | '{' | '}' => Err(()),
            other => {
                let lit = ExprSummary::literal_char(other, *flags);
                self.charge_lit_bytes(lit.lit_bytes())?;
                Ok(Atom::Expr(lit))
            }
        }
    }

    fn parse_group(&mut self, flags: &mut ParseFlags) -> Result<Atom, ()> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(());
        }
        let res = if self.peek() != Some('?') {
            let saved = *flags;
            let inner = self.parse_alt(flags, false)?;
            if self.next_char() != Some(')') {
                return Err(());
            }
            *flags = saved;
            Ok(Atom::Expr(inner))
        } else {
            self.next_char(); // consume '?'
            match self.peek() {
                Some(':') => {
                    self.next_char();
                    let saved = *flags;
                    let inner = self.parse_alt(flags, false)?;
                    if self.next_char() != Some(')') {
                        return Err(());
                    }
                    *flags = saved;
                    Ok(Atom::Expr(inner))
                }
                Some('<') => {
                    self.next_char();
                    self.skip_capture_name()?;
                    let saved = *flags;
                    let inner = self.parse_alt(flags, false)?;
                    if self.next_char() != Some(')') {
                        return Err(());
                    }
                    *flags = saved;
                    Ok(Atom::Expr(inner))
                }
                Some('P') => {
                    self.next_char();
                    if self.next_char() != Some('<') {
                        return Err(());
                    }
                    self.skip_capture_name()?;
                    let saved = *flags;
                    let inner = self.parse_alt(flags, false)?;
                    if self.next_char() != Some(')') {
                        return Err(());
                    }
                    *flags = saved;
                    Ok(Atom::Expr(inner))
                }
                _ => self.parse_inline_flags(flags),
            }
        };
        self.depth -= 1;
        res
    }

    fn skip_capture_name(&mut self) -> Result<(), ()> {
        let mut len = 0usize;
        while let Some(c) = self.next_char() {
            if c == '>' {
                return if len > 0 { Ok(()) } else { Err(()) };
            }
            len += 1;
        }
        Err(())
    }

    fn parse_inline_flags(&mut self, flags: &mut ParseFlags) -> Result<Atom, ()> {
        let mut next = *flags;
        let mut neg = false;
        let mut last_was_neg = false;
        let mut saw_flag = false;
        let mut seen = 0u8;
        while let Some(fc) = self.next_char() {
            match fc {
                'i' | 'm' | 's' | 'U' | 'u' | 'R' => {
                    let bit = match fc {
                        'i' => 1 << 0,
                        'm' => 1 << 1,
                        's' => 1 << 2,
                        'U' => 1 << 3,
                        'u' => 1 << 4,
                        'R' => 1 << 5,
                        _ => unreachable!(),
                    };
                    if seen & bit != 0 {
                        return Err(());
                    }
                    seen |= bit;
                    saw_flag = true;
                    last_was_neg = false;
                    if fc == 'i' {
                        next.icase = !neg;
                    } else if fc == 'u' && neg {
                        // `(?-u)` switches to non-Unicode byte mode; bail conservatively.
                        return Err(());
                    }
                }
                // Inline `(?x)` alters whitespace/comment tokenization inside groups and
                // character classes; bail conservatively.
                'x' => return Err(()),
                '-' if !neg => {
                    neg = true;
                    last_was_neg = true;
                }
                ')' if saw_flag && !last_was_neg => {
                    *flags = next;
                    return Ok(Atom::FlagDirective);
                }
                ':' if !last_was_neg => {
                    let saved = *flags;
                    *flags = next;
                    let inner = self.parse_alt(flags, false)?;
                    if self.next_char() != Some(')') {
                        return Err(());
                    }
                    *flags = saved;
                    return Ok(Atom::Expr(inner));
                }
                _ => return Err(()),
            }
        }
        Err(())
    }

    fn skip_char_class(&mut self) -> Result<(), ()> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Start {
            None,
            AfterOpen,
            AfterNeg,
        }
        let mut start = Start::AfterOpen;
        while let Some(c) = self.next_char() {
            match c {
                '\\' => {
                    if self.next_char().is_none() {
                        return Err(());
                    }
                    start = Start::None;
                }
                // An unescaped `[` inside a character class can be either a nested/POSIX
                // class opener or a literal range endpoint (e.g. `[A-[]`). Decline
                // extraction conservatively rather than risking a mis-matched `]`.
                '[' => return Err(()),
                '^' if start == Start::AfterOpen => {
                    start = Start::AfterNeg;
                }
                ']' => {
                    if start != Start::None {
                        start = Start::None;
                    } else {
                        return Ok(());
                    }
                }
                _ => {
                    start = Start::None;
                }
            }
        }
        Err(())
    }

    fn parse_escape(&mut self, flags: ParseFlags) -> Result<Atom, ()> {
        let Some(c) = self.next_char() else {
            return Err(());
        };
        let lit = match c {
            c if c.is_ascii_punctuation() => Some(c),
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            'f' => Some('\x0C'),
            'v' => Some('\x0B'),
            'a' => Some('\x07'),
            _ => None,
        };
        if let Some(ch) = lit {
            let summary = ExprSummary::literal_char(ch, flags);
            self.charge_lit_bytes(summary.lit_bytes())?;
            return Ok(Atom::Expr(summary));
        }
        match c {
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => Ok(Atom::Expr(ExprSummary::opaque())),
            'b' | 'B' | 'A' | 'z' => Ok(Atom::Assertion),
            'p' | 'P' => {
                if self.peek() == Some('{') {
                    self.next_char();
                    self.skip_braced()?;
                } else if self.next_char().is_none() {
                    return Err(());
                }
                Ok(Atom::Expr(ExprSummary::opaque()))
            }
            'x' | 'u' | 'U' => {
                if self.peek() == Some('{') {
                    self.next_char();
                    self.skip_braced()?;
                } else {
                    let count = match c {
                        'x' => 2,
                        'u' => 4,
                        _ => 8,
                    };
                    for _ in 0..count {
                        let Some(h) = self.next_char() else {
                            return Err(());
                        };
                        if !h.is_ascii_hexdigit() {
                            return Err(());
                        }
                    }
                }
                Ok(Atom::Expr(ExprSummary::opaque()))
            }
            _ => Err(()),
        }
    }

    fn skip_braced(&mut self) -> Result<(), ()> {
        let mut len = 0usize;
        while let Some(c) = self.next_char() {
            if c == '}' {
                return if len > 0 { Ok(()) } else { Err(()) };
            }
            len += 1;
        }
        Err(())
    }

    fn parse_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, ()> {
        let q = match self.peek() {
            Some('?') => {
                self.next_char();
                (0, Some(1))
            }
            Some('*') => {
                self.next_char();
                (0, None)
            }
            Some('+') => {
                self.next_char();
                (1, None)
            }
            Some('{') => {
                self.next_char();
                let min = self.parse_uint()?;
                let max = match self.next_char() {
                    Some('}') => Some(min),
                    Some(',') => {
                        if self.peek() == Some('}') {
                            self.next_char();
                            None
                        } else {
                            let m = self.parse_uint()?;
                            if self.next_char() != Some('}') || m < min {
                                return Err(());
                            }
                            Some(m)
                        }
                    }
                    _ => return Err(()),
                };
                (min, max)
            }
            _ => return Ok(None),
        };
        if self.peek() == Some('?') {
            self.next_char();
        }
        if matches!(self.peek(), Some('*' | '+' | '?' | '{')) {
            return Err(());
        }
        Ok(Some(q))
    }

    fn parse_uint(&mut self) -> Result<usize, ()> {
        let mut n = 0usize;
        let mut digits = 0usize;
        while let Some(c) = self.peek() {
            let Some(d) = c.to_digit(10) else {
                break;
            };
            self.next_char();
            n = n
                .checked_mul(10)
                .and_then(|v| v.checked_add(d as usize))
                .ok_or(())?;
            digits += 1;
        }
        if digits == 0 { Err(()) } else { Ok(n) }
    }
}

/// Convert a [`LitRun`] (`>= MIN_PREFILTER_BYTES`) into a [`MandatoryLit`].
///
/// For ASCII case-insensitive runs, prefers the longest contiguous sub-slice free of
/// `'k'`/`'s'` (unconditionally safe under Unicode simple case folding) when one of at
/// least `MIN_PREFILTER_BYTES` exists; otherwise keeps the full run with
/// `unicode_safe = false` so non-ASCII haystacks fall through to the regex engine.
fn compile_mandatory_lit(run: &LitRun) -> Option<MandatoryLit> {
    if run.bytes.len() < MIN_PREFILTER_BYTES {
        return None;
    }
    if !run.icase {
        let bytes = &run.bytes[..run.bytes.len().min(MAX_LIT_LEN)];
        return Some(MandatoryLit::Exact(Box::new(
            memchr::memmem::Finder::new(bytes).into_owned(),
        )));
    }
    let best_safe = run
        .bytes
        .split(|&b| !is_unicode_icase_safe(b))
        .max_by_key(|s| s.len())
        .unwrap_or(&[]);
    if best_safe.len() >= MIN_PREFILTER_BYTES {
        let slice = &best_safe[..best_safe.len().min(MAX_LIT_LEN)];
        Some(MandatoryLit::AsciiIcase(AsciiIcaseFinder::new(
            slice.to_vec(),
            true,
        )))
    } else {
        let slice = &run.bytes[..run.bytes.len().min(MAX_LIT_LEN)];
        Some(MandatoryLit::AsciiIcase(AsciiIcaseFinder::new(
            slice.to_vec(),
            false,
        )))
    }
}

/// Extract a conservative byte-level mandatory-literal prefilter for an XPath `REGEX`
/// pattern and flags. Returns `None` when no mandatory literal substring of at least
/// [`MIN_PREFILTER_BYTES`] bytes can be proven.
fn extract_regex_prefilter(
    pattern: &str,
    flags: &str,
    prefix: Option<&str>,
) -> Option<RegexPrefilter> {
    if !flags
        .chars()
        .all(|c| matches!(c, 'i' | 's' | 'm' | 'x' | 'q'))
    {
        return None;
    }
    // Under XPath `q`, the whole pattern is literal text.
    if flags.contains('q') {
        let icase = flags.contains('i');
        if !icase {
            if pattern.len() < MIN_PREFILTER_BYTES {
                return None;
            }
            let end = pattern.floor_char_boundary(pattern.len().min(MAX_LIT_LEN));
            let lit = compile_mandatory_lit(&LitRun {
                bytes: pattern.as_bytes()[..end].to_vec(),
                icase: false,
            })?;
            return Some(RegexPrefilter {
                clauses: vec![PrefilterClause::Single(lit)],
            });
        }
        // Extract the longest contiguous ASCII run from the literal pattern prefix in
        // bounded space (no unbounded vector of runs).
        let scan_end = pattern.floor_char_boundary(pattern.len().min(MAX_PATTERN_BYTES));
        let mut best: Option<LitRun> = None;
        let mut cur: Vec<u8> = Vec::new();
        let consider = |best: &mut Option<LitRun>, cur: &mut Vec<u8>| {
            if cur.len() >= MIN_PREFILTER_BYTES
                && best.as_ref().is_none_or(|b| cur.len() > b.bytes.len())
            {
                *best = Some(LitRun {
                    bytes: cur.clone(),
                    icase: true,
                });
            }
            cur.clear();
        };
        for c in pattern[..scan_end].chars() {
            if c.is_ascii() {
                if cur.len() < MAX_LIT_LEN {
                    cur.push((c as u8).to_ascii_lowercase());
                }
            } else {
                consider(&mut best, &mut cur);
            }
        }
        consider(&mut best, &mut cur);
        let best = best?;
        let lit = compile_mandatory_lit(&best)?;
        return Some(RegexPrefilter {
            clauses: vec![PrefilterClause::Single(lit)],
        });
    }

    if pattern.len() > MAX_PATTERN_BYTES {
        return None;
    }
    let translated = super::query_regex::translate_xpath_pattern(pattern, flags)?;
    if translated.len() > MAX_PATTERN_BYTES * 2 {
        return None;
    }
    let mut parser = RegexParser::new(&translated);
    let mut parse_flags = ParseFlags { icase: false };
    let summary = parser.parse_alt(&mut parse_flags, true).ok()?;
    if parser.pos != translated.len() {
        return None;
    }

    let mut singles: Vec<LitRun> = Vec::new();
    let mut anys: Vec<Vec<LitRun>> = Vec::new();
    let mut add_single = |run: LitRun| {
        if run.bytes.len() >= MIN_PREFILTER_BYTES && !singles.contains(&run) {
            singles.push(run);
        }
    };
    if let Some(p) = summary.prefix {
        add_single(p);
    }
    if let Some(s) = summary.suffix {
        add_single(s);
    }
    for clause in summary.clauses {
        match clause {
            ClauseSpec::Single(run) => add_single(run),
            ClauseSpec::AnyOf(runs) => anys.push(runs),
        }
    }

    // Drop any single literal already contained within a longer single literal of the
    // same case sensitivity.
    singles.sort_by_key(|a| std::cmp::Reverse(a.bytes.len()));
    let mut kept_singles: Vec<LitRun> = Vec::new();
    for run in singles {
        let redundant = kept_singles.iter().any(|existing| {
            existing.icase == run.icase
                && memchr::memmem::find(&existing.bytes, &run.bytes).is_some()
        });
        if !redundant {
            kept_singles.push(run);
        }
    }

    // Order singles so non-prefix, exact, longer literals are checked first.
    let prefix_bytes = prefix.map(str::as_bytes);
    kept_singles.sort_by(|a, b| {
        let rank = |r: &LitRun| {
            let outside_prefix =
                prefix_bytes.is_none_or(|p| r.icase || memchr::memmem::find(p, &r.bytes).is_none());
            let max_rarity = r
                .bytes
                .iter()
                .map(|&x| byte_rarity(x, r.icase))
                .max()
                .unwrap_or(0);
            (outside_prefix, !r.icase, r.bytes.len(), max_rarity)
        };
        rank(b).cmp(&rank(a))
    });

    let mut clauses: Vec<PrefilterClause> = Vec::new();
    let mut total_lits = 0usize;
    for run in &kept_singles {
        if clauses.len() >= MAX_CLAUSES || total_lits >= MAX_TOTAL_LITS {
            break;
        }
        if let Some(lit) = compile_mandatory_lit(run) {
            clauses.push(PrefilterClause::Single(lit));
            total_lits += 1;
        }
    }
    for branch_runs in anys {
        if clauses.len() >= MAX_CLAUSES || total_lits + branch_runs.len() > MAX_TOTAL_LITS {
            continue;
        }
        // Skip an AnyOf if any branch is already implied by a kept Single clause.
        let implied = branch_runs.iter().any(|br| {
            kept_singles
                .iter()
                .any(|s| s.icase == br.icase && memchr::memmem::find(&s.bytes, &br.bytes).is_some())
        });
        if implied {
            continue;
        }
        let compiled: Option<Vec<MandatoryLit>> =
            branch_runs.iter().map(compile_mandatory_lit).collect();
        if let Some(lits) = compiled
            && lits.len() >= 2
        {
            total_lits += lits.len();
            clauses.push(PrefilterClause::AnyOf(lits));
        }
    }

    (!clauses.is_empty()).then_some(RegexPrefilter { clauses })
}

// ---- Block-level raw-byte prefiltering for front-coded Vocab blocks -------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawByteCheck {
    One(u8),
    Two(u8, u8),
    Three(u8, u8, u8),
    Mask([u64; 4]),
}

impl RawByteCheck {
    #[inline]
    fn matches(self, raw: &[u8]) -> bool {
        match self {
            RawByteCheck::One(a) => memchr::memchr(a, raw).is_some(),
            RawByteCheck::Two(a, b) => memchr::memchr2(a, b, raw).is_some(),
            RawByteCheck::Three(a, b, c) => memchr::memchr3(a, b, c, raw).is_some(),
            RawByteCheck::Mask(mask) => raw
                .iter()
                .any(|&b| (mask[(b >> 6) as usize] >> (b & 63)) & 1 != 0),
        }
    }

    #[inline]
    fn matches_checked<E>(
        self,
        raw: &[u8],
        bytes_since_check: &mut usize,
        check: &mut impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<bool, E> {
        if raw.len() <= RAW_BLOCK_POLL_BYTES {
            if *bytes_since_check > 0
                && bytes_since_check.saturating_add(raw.len()) > RAW_BLOCK_POLL_BYTES
            {
                check()?;
                *bytes_since_check = 0;
            }
            *bytes_since_check = bytes_since_check.saturating_add(raw.len());
            let matched = self.matches(raw);
            if *bytes_since_check >= RAW_BLOCK_POLL_BYTES {
                check()?;
                *bytes_since_check = 0;
            }
            return Ok(matched);
        }
        for chunk in raw.chunks(RAW_BLOCK_POLL_BYTES) {
            if *bytes_since_check > 0
                && bytes_since_check.saturating_add(chunk.len()) > RAW_BLOCK_POLL_BYTES
            {
                check()?;
                *bytes_since_check = 0;
            }
            *bytes_since_check = bytes_since_check.saturating_add(chunk.len());
            let matched = self.matches(chunk);
            if *bytes_since_check >= RAW_BLOCK_POLL_BYTES {
                check()?;
                *bytes_since_check = 0;
            }
            if matched {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn from_mask(mask: [u64; 4], count: u16) -> Option<Self> {
        if count == 0 || count > MAX_FSST_MASK_POPCOUNT {
            return None;
        }
        if count <= 3 {
            let mut found = [0u8; 3];
            let mut n = 0usize;
            for (w, &bits) in mask.iter().enumerate() {
                let mut m = bits;
                while m != 0 {
                    let tz = m.trailing_zeros() as usize;
                    found[n] = (w * 64 + tz) as u8;
                    n += 1;
                    m &= m - 1;
                }
            }
            return Some(match n {
                1 => RawByteCheck::One(found[0]),
                2 => RawByteCheck::Two(found[0], found[1]),
                _ => RawByteCheck::Three(found[0], found[1], found[2]),
            });
        }
        Some(RawByteCheck::Mask(mask))
    }

    fn from_plain_targets(targets: &[u8]) -> Option<(Self, u16)> {
        let mut mask = [0u64; 4];
        let mut count = 0u16;
        for &b in targets {
            let word = (b >> 6) as usize;
            let bit = 1u64 << (b & 63);
            if mask[word] & bit == 0 {
                mask[word] |= bit;
                count += 1;
            }
        }
        Self::from_mask(mask, count).map(|c| (c, count))
    }
}

/// Fixed-size, heap-free raw-block prefilter compiled for one [`crate::vocab::Vocab`] and
/// [`KeyFilter`].
#[derive(Clone, Copy)]
pub(super) struct VocabBlockPrefilter {
    /// For FSST vocabularies, the id splitting table 0 (literals) and table 1 (other).
    /// `None` for plain vocabularies.
    fsst_split: Option<u64>,
    table0: [RawByteCheck; MAX_BLOCK_CHECKS],
    table0_len: u8,
    table1: [RawByteCheck; MAX_BLOCK_CHECKS],
    table1_len: u8,
}

impl VocabBlockPrefilter {
    fn compile(kf: &KeyFilter, vocab: &crate::vocab::Vocab) -> Option<Self> {
        // Deduplicate required bytes on the stack (zero heap allocation even for huge
        // needles): at most 256 exact bytes, 128 ASCII case-folded bytes, and a small
        // fixed number of `AnyOf` union groups.
        let mut exact_seen = [false; 256];
        let mut exact_count = 0u16;
        let mut icase_seen = [false; 128];
        let mut icase_any = false;
        let mut any_groups = [([0u8; 8], 0usize, 0u8); MAX_CLAUSES * 2];
        let mut any_len = 0usize;

        let mut mark_exact = |bytes: &[u8]| {
            for &b in bytes {
                if !exact_seen[b as usize] {
                    exact_seen[b as usize] = true;
                    exact_count += 1;
                    if exact_count == 256 {
                        break;
                    }
                }
            }
        };

        for test in &kf.0 {
            match test {
                Test::Str {
                    f: Function::Contains | Function::StrStarts | Function::StrEnds,
                    needle,
                    ..
                } if needle.len() >= MIN_PREFILTER_BYTES => {
                    mark_exact(needle.as_bytes());
                }
                Test::Regex {
                    prefilter: Some(pf),
                    ..
                } => {
                    for clause in &pf.clauses {
                        match clause {
                            PrefilterClause::Single(MandatoryLit::Exact(finder)) => {
                                mark_exact(finder.needle());
                            }
                            PrefilterClause::Single(MandatoryLit::AsciiIcase(finder)) => {
                                for &b in &finder.needle {
                                    if is_unicode_icase_safe(b) {
                                        if b.is_ascii_alphabetic() {
                                            if !icase_seen[b as usize] {
                                                icase_seen[b as usize] = true;
                                                icase_any = true;
                                            }
                                        } else {
                                            mark_exact(&[b]);
                                        }
                                    }
                                }
                            }
                            PrefilterClause::AnyOf(lits) => {
                                if any_len >= any_groups.len() {
                                    continue;
                                }
                                // Every branch must contribute one safe target byte-set;
                                // the union must appear in any matching block.
                                let mut union = [0u8; 8];
                                let mut len = 0usize;
                                let mut min_rarity = u8::MAX;
                                let mut ok = true;
                                for lit in lits {
                                    let Some((bytes, n, rarity)) = lit.rarest_safe_target() else {
                                        ok = false;
                                        break;
                                    };
                                    min_rarity = min_rarity.min(rarity);
                                    for &b in &bytes[..n] {
                                        if !union[..len].contains(&b) {
                                            if len >= union.len() {
                                                ok = false;
                                                break;
                                            }
                                            union[len] = b;
                                            len += 1;
                                        }
                                    }
                                    if !ok {
                                        break;
                                    }
                                }
                                if ok && len > 0 {
                                    any_groups[any_len] = (union, len, min_rarity);
                                    any_len += 1;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if exact_count == 0 && !icase_any && any_len == 0 {
            return None;
        }

        let build_checks = |fsst_table: Option<&crate::vocab::fsst::Table>| -> (
            [RawByteCheck; MAX_BLOCK_CHECKS],
            u8,
        ) {
            // Keep the top `MAX_BLOCK_CHECKS` checks in a fixed stack array ordered by
            // smallest raw-byte popcount first, then highest heuristic rarity.
            let mut top = [(u16::MAX, 0u8, RawByteCheck::One(0)); MAX_BLOCK_CHECKS];
            let mut top_len = 0usize;
            let mut consider = |targets: &[u8], rarity: u8| {
                let built = match fsst_table {
                    Some(t) => {
                        let (mask, count) = t.raw_byte_mask_for(targets);
                        RawByteCheck::from_mask(mask, count).map(|c| (c, count))
                    }
                    None => RawByteCheck::from_plain_targets(targets),
                };
                let Some((check, count)) = built else {
                    return;
                };
                if top[..top_len].iter().any(|(_, _, existing)| *existing == check) {
                    return;
                }
                let better = |a: (u16, u8), b: (u16, u8)| {
                    a.0 < b.0 || (a.0 == b.0 && a.1 > b.1)
                };
                let mut pos = top_len;
                while pos > 0 && better((count, rarity), (top[pos - 1].0, top[pos - 1].1)) {
                    if pos < MAX_BLOCK_CHECKS {
                        top[pos] = top[pos - 1];
                    }
                    pos -= 1;
                }
                if pos < MAX_BLOCK_CHECKS {
                    top[pos] = (count, rarity, check);
                    if top_len < MAX_BLOCK_CHECKS {
                        top_len += 1;
                    }
                }
            };

            for (b, &seen) in exact_seen.iter().enumerate() {
                if seen {
                    let b = b as u8;
                    consider(&[b], byte_rarity(b, false));
                }
            }
            for (b, &seen) in icase_seen.iter().enumerate() {
                if seen {
                    let b = b as u8;
                    consider(&[b, b.to_ascii_uppercase()], byte_rarity(b, true));
                }
            }
            for &(arr, len, rarity) in &any_groups[..any_len] {
                consider(&arr[..len], rarity);
            }

            let mut out = [RawByteCheck::One(0); MAX_BLOCK_CHECKS];
            for (dst, (_, _, check)) in out.iter_mut().zip(top.into_iter().take(top_len)) {
                *dst = check;
            }
            (out, top_len as u8)
        };

        let (fsst_split, (table0, table0_len), (table1, table1_len)) = match vocab.fsst_tables() {
            Some(tables) => (
                Some(tables.split),
                build_checks(Some(&tables.tables[0])),
                if kf.only_literals() {
                    ([RawByteCheck::One(0); MAX_BLOCK_CHECKS], 0)
                } else {
                    build_checks(Some(&tables.tables[1]))
                },
            ),
            None => (
                None,
                build_checks(None),
                ([RawByteCheck::One(0); MAX_BLOCK_CHECKS], 0),
            ),
        };
        if table0_len == 0 && table1_len == 0 {
            return None;
        }
        Some(Self {
            fsst_split,
            table0,
            table0_len,
            table1,
            table1_len,
        })
    }

    #[inline]
    fn checks_for_block(&self, block: usize) -> &[RawByteCheck] {
        match self.fsst_split {
            None => &self.table0[..self.table0_len as usize],
            Some(split) => {
                let start_id = (block * crate::vocab::FC_BLOCK) as u64;
                let end_id = start_id.saturating_add(crate::vocab::FC_BLOCK as u64);
                if end_id <= split {
                    &self.table0[..self.table0_len as usize]
                } else if start_id >= split {
                    &self.table1[..self.table1_len as usize]
                } else {
                    // At most one block straddles the FSST table split; never skip it.
                    &[]
                }
            }
        }
    }

    /// Whether front-coded block `block` with raw bytes `raw` can possibly contain a
    /// matching key, polling `check` every [`RAW_BLOCK_POLL_BYTES`] scanned bytes across
    /// and within blocks. Returning `Ok(false)` proves no key in `block` can match.
    #[inline]
    pub(super) fn may_match_block_checked<E>(
        &self,
        block: usize,
        raw: &[u8],
        bytes_since_check: &mut usize,
        check: &mut impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<bool, E> {
        for &c in self.checks_for_block(block) {
            if !c.matches_checked(raw, bytes_since_check, check)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether front-coded block `block` with raw bytes `raw` can possibly contain a
    /// matching key. Returning `false` proves no key in `block` can match.
    #[cfg(test)]
    #[inline]
    pub(super) fn may_match_block(&self, block: usize, raw: &[u8]) -> bool {
        self.checks_for_block(block).iter().all(|c| c.matches(raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::term_key;
    use oxrdf::{Literal, NamedNode, Term};

    fn lit(s: &str) -> Expr {
        Expr::Lit(crate::id::Id::UNDEF, Value::Str(s.into()))
    }
    fn call(f: Function, args: Vec<Expr>) -> Expr {
        Expr::Call(Func::Builtin(f), args)
    }
    fn key(t: Term) -> Vec<u8> {
        term_key(&t)
    }

    #[test]
    fn length_comparisons_count_characters_and_preserve_argument_types() {
        let terms: Vec<Term> = vec![
            Literal::new_simple_literal("").into(),
            Literal::new_simple_literal("ascii").into(),
            Literal::new_simple_literal("é🙂").into(),
            Literal::new_simple_literal("e\u{301}").into(),
            Literal::new_language_tagged_literal_unchecked("é🙂", "fr").into(),
            Literal::new_typed_literal("123", NamedNode::new_unchecked("http://example/dt")).into(),
            Literal::new_typed_literal(
                "123",
                NamedNode::new_unchecked("http://www.w3.org/2001/XMLSchema#integer"),
            )
            .into(),
            NamedNode::new_unchecked("urn:é🙂").into(),
            oxrdf::BlankNode::new_unchecked("blank").into(),
        ];
        for stringified in [false, true] {
            for bound in [-1, 0, 1, 2, 5, 10] {
                for op in [CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge] {
                    for reversed in [false, true] {
                        let arg = if stringified {
                            call(Function::Str, vec![Expr::Var(0)])
                        } else {
                            Expr::Var(0)
                        };
                        let length = call(Function::StrLen, vec![arg]);
                        let n = Expr::Lit(crate::id::Id::UNDEF, Value::Integer(bound.into()));
                        let expr = if reversed {
                            Expr::Cmp(Box::new(n), Box::new(length), op)
                        } else {
                            Expr::Cmp(Box::new(length), Box::new(n), op)
                        };
                        let filter = KeyFilter::new(std::slice::from_ref(&expr), 0).unwrap();
                        assert!(KeyFilter::cursor_scratch_bytes(&[expr], 0, 4096).is_some());
                        for term in &terms {
                            let chars = match term {
                                Term::Literal(l)
                                    if stringified
                                        || l.language().is_some()
                                        || l.datatype().as_str()
                                            == "http://www.w3.org/2001/XMLSchema#string" =>
                                {
                                    Some(l.value().chars().count() as i64)
                                }
                                Term::NamedNode(n) if stringified => {
                                    Some(n.as_str().chars().count() as i64)
                                }
                                _ => None,
                            };
                            let expected = chars.is_some_and(|len| {
                                let (a, b) = if reversed { (bound, len) } else { (len, bound) };
                                match op {
                                    CmpOp::Lt => a < b,
                                    CmpOp::Le => a <= b,
                                    CmpOp::Gt => a > b,
                                    CmpOp::Ge => a >= b,
                                }
                            });
                            assert_eq!(
                                filter.test(&key(term.clone())),
                                expected,
                                "{term}, {op:?}, {bound}, reversed={reversed}, STR={stringified}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn length_filter_reservation_covers_minimum_test_vector_capacity() {
        let length = call(Function::StrLen, vec![Expr::Var(0)]);
        let bound = Expr::Lit(crate::id::Id::UNDEF, Value::Integer(2.into()));
        let expr = Expr::Cmp(Box::new(length), Box::new(bound), CmpOp::Gt);
        let reserved = KeyFilter::cursor_scratch_bytes(&[expr], 0, 4096).unwrap();
        assert!(
            reserved >= (4 * std::mem::size_of::<Test>() + std::mem::size_of::<KeyFilter>()) as u64
        );
    }

    #[test]
    fn string_tests_follow_argument_rules() {
        let v = 0;
        let f = KeyFilter::new(
            &[call(Function::Contains, vec![Expr::Var(v), lit("da")])],
            v,
        )
        .unwrap();
        assert!(f.test(&key(Literal::new_simple_literal("Ada").into())));
        assert!(f.test(&key(
            Literal::new_language_tagged_literal_unchecked("Ada", "en").into()
        )));
        // typed literals and IRIs are not string literals
        assert!(!f.test(&key(
            Literal::new_typed_literal("Ada", NamedNode::new_unchecked("http://x/dt")).into()
        )));
        assert!(!f.test(&key(NamedNode::new_unchecked("http://x/Ada").into())));

        // STR() reads IRIs and the lexical form of typed literals
        let str_v = call(Function::Str, vec![Expr::Var(v)]);
        let f = KeyFilter::new(&[call(Function::StrEnds, vec![str_v, lit("Ada")])], v).unwrap();
        assert!(f.test(&key(NamedNode::new_unchecked("http://x/Ada").into())));
        assert!(f.test(&key(
            Literal::new_typed_literal("Ada", NamedNode::new_unchecked("http://x/dt")).into()
        )));

        // a language-tagged needle requires a compatible tag and matching base direction
        let en = Expr::Lit(crate::id::Id::UNDEF, Value::Lang("A".into(), "en".into()));
        let en_ltr = Expr::Lit(
            crate::id::Id::UNDEF,
            Value::LangDir("A".into(), "EN".into(), oxrdf::BaseDirection::Ltr),
        );
        let en_rtl = Expr::Lit(
            crate::id::Id::UNDEF,
            Value::LangDir("A".into(), "en".into(), oxrdf::BaseDirection::Rtl),
        );
        let plain_key = key(Literal::new_simple_literal("Ada").into());
        let lang_key = key(Literal::new_language_tagged_literal_unchecked("Ada", "EN").into());
        let ltr_key = key(Literal::new_directional_language_tagged_literal_unchecked(
            "Ada",
            "en",
            oxrdf::BaseDirection::Ltr,
        )
        .into());
        let rtl_key = key(Literal::new_directional_language_tagged_literal_unchecked(
            "Ada",
            "en",
            oxrdf::BaseDirection::Rtl,
        )
        .into());

        let f_plain = KeyFilter::new(
            &[call(Function::StrStarts, vec![Expr::Var(v), lit("A")])],
            v,
        )
        .unwrap();
        assert!(f_plain.test(&plain_key));
        assert!(f_plain.test(&lang_key));
        assert!(f_plain.test(&ltr_key));
        assert!(f_plain.test(&rtl_key));

        let f_en = KeyFilter::new(&[call(Function::StrStarts, vec![Expr::Var(v), en])], v).unwrap();
        assert!(!f_en.test(&plain_key));
        assert!(f_en.test(&lang_key));
        assert!(!f_en.test(&ltr_key));
        assert!(!f_en.test(&rtl_key));

        for func in [Function::StrStarts, Function::StrEnds, Function::Contains] {
            let needle_ltr = Expr::Lit(
                crate::id::Id::UNDEF,
                Value::LangDir("a".into(), "EN".into(), oxrdf::BaseDirection::Ltr),
            );
            let f_ltr =
                KeyFilter::new(&[call(func.clone(), vec![Expr::Var(v), needle_ltr])], v).unwrap();
            let sample_plain = key(Literal::new_simple_literal("aba").into());
            let sample_lang =
                key(Literal::new_language_tagged_literal_unchecked("aba", "en").into());
            let sample_ltr = key(Literal::new_directional_language_tagged_literal_unchecked(
                "aba",
                "en",
                oxrdf::BaseDirection::Ltr,
            )
            .into());
            let sample_rtl = key(Literal::new_directional_language_tagged_literal_unchecked(
                "aba",
                "en",
                oxrdf::BaseDirection::Rtl,
            )
            .into());
            assert!(!f_ltr.test(&sample_plain), "{func:?} plain vs ltr");
            assert!(!f_ltr.test(&sample_lang), "{func:?} lang vs ltr");
            assert!(f_ltr.test(&sample_ltr), "{func:?} ltr vs ltr");
            assert!(!f_ltr.test(&sample_rtl), "{func:?} rtl vs ltr");
        }

        let f_ltr = KeyFilter::new(
            &[call(
                Function::StrStarts,
                vec![Expr::Var(v), en_ltr.clone()],
            )],
            v,
        )
        .unwrap();
        assert!(!f_ltr.test(&plain_key));
        assert!(!f_ltr.test(&lang_key));
        assert!(f_ltr.test(&ltr_key));
        assert!(!f_ltr.test(&rtl_key));

        let f_rtl =
            KeyFilter::new(&[call(Function::StrStarts, vec![Expr::Var(v), en_rtl])], v).unwrap();
        assert!(!f_rtl.test(&plain_key));
        assert!(!f_rtl.test(&lang_key));
        assert!(!f_rtl.test(&ltr_key));
        assert!(f_rtl.test(&rtl_key));

        // STR(?v) yields a simple string, so any directional needle is incompatible
        let str_v = call(Function::Str, vec![Expr::Var(v)]);
        let f_str_ltr =
            KeyFilter::new(&[call(Function::StrStarts, vec![str_v, en_ltr.clone()])], v).unwrap();
        assert!(!f_str_ltr.test(&ltr_key));

        // Malformed or uppercase direction suffixes stay part of the language tag with no
        // base direction, matching Value::from_key and id::lang_literal.
        let raw_lang =
            |lex: &[u8], tag: &[u8]| [b"\"".as_slice(), lex, &[KEY_SEP], b"@", tag].concat();
        let f_en_only = KeyFilter::new(
            &[call(
                Function::StrStarts,
                vec![
                    Expr::Var(v),
                    Expr::Lit(crate::id::Id::UNDEF, Value::Lang("A".into(), "en".into())),
                ],
            )],
            v,
        )
        .unwrap();
        let f_en_ltr =
            KeyFilter::new(&[call(Function::StrStarts, vec![Expr::Var(v), en_ltr])], v).unwrap();
        for tag in [
            b"en--LTR".as_slice(),
            b"en--RTL",
            b"en--foo",
            b"en-us--RTL",
            b"a",
        ] {
            let raw = raw_lang(b"Ada", tag);
            let tag_str = std::str::from_utf8(tag).unwrap();
            assert!(
                matches!(Value::from_key(&raw), Value::Lang(ref l, ref t) if &**l == "Ada" && &**t == tag_str),
                "from_key should keep {tag_str:?} as an undirected language tag"
            );
            assert!(
                matches!(
                    split(&raw),
                    Key::Literal {
                        lex: b"Ada",
                        lang: Some(l),
                        dir: None,
                        typed: false,
                    } if l == tag
                ),
                "split should match from_key for {tag_str:?}"
            );
            assert!(f_plain.test(&raw), "plain needle should match {tag_str:?}");
            assert!(
                !f_en_only.test(&raw),
                "@en needle should reject {tag_str:?}"
            );
            assert!(
                !f_en_ltr.test(&raw),
                "@en--ltr needle should reject {tag_str:?}"
            );
        }
    }

    /// A bound filter takes each regular expression's own program after earlier tests
    /// fail or pass, on a Rayon worker and outside one.
    #[test]
    fn a_bound_filter_tests_as_the_filter_does() {
        let v = 0;
        let str_v = || call(Function::Str, vec![Expr::Var(v)]);
        let regex = |p: &str| call(Function::Regex, vec![str_v(), lit(p)]);
        let filter = KeyFilter::new(
            &[
                regex("^http://x/a"),
                call(Function::Contains, vec![str_v(), lit("b")]),
                regex("[0-9]$"),
            ],
            v,
        )
        .unwrap();
        let keys: Vec<Vec<u8>> = ["http://x/ab1", "http://x/ab", "http://x/a1", "http://y/b1"]
            .into_iter()
            .map(|iri| key(NamedNode::new_unchecked(iri).into()))
            .collect();
        let expected = [true, false, false, false];
        assert_eq!(filter.bind().matchers.len(), 2);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let check = || {
            let bound = filter.bind();
            for (k, want) in keys.iter().zip(expected) {
                assert_eq!(filter.test(k), want);
                assert_eq!(bound.test(k), want);
            }
        };
        pool.install(check);
        check();
    }

    /// Binding a charged filter admits no worker cache: a worker's cache is optional and
    /// is charged at the first search, after the storage the first key needed, as an
    /// unbound test charges it.
    #[test]
    fn binding_a_filter_charges_its_worker_caches_at_the_first_search() {
        let store = crate::store::Store::in_memory(Default::default());
        let mut ctx = super::super::ctx::Ctx::new(store.snapshot());
        ctx.mem_limit = 256 << 20;
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let v = 0;
        let expr = call(
            Function::Regex,
            vec![
                call(Function::Str, vec![Expr::Var(v)]),
                lit("bound-order-[0-9]$"),
            ],
        );
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            let filter = KeyFilter::new_for(&ctx, &[expr], v).unwrap();
            let before = ctx.live_bytes();
            let bound = filter.bind();
            assert_eq!(ctx.live_bytes(), before, "binding admits nothing");
            assert!(bound.test(&key(
                NamedNode::new_unchecked("http://x/bound-order-1").into()
            )));
            assert!(
                ctx.live_bytes() > before,
                "the first search charges the worker's cache"
            );
        });
    }

    #[test]
    fn prefixes_of_anchored_patterns() {
        assert_eq!(
            regex_prefix("^http://x/a1", "").as_deref(),
            Some("http://x/a1")
        );
        assert_eq!(regex_prefix("^ab?c", "").as_deref(), Some("a"));
        assert_eq!(regex_prefix("^ab*", "s").as_deref(), Some("a"));
        assert_eq!(regex_prefix("^ab{0,2}", "").as_deref(), Some("a"));
        assert_eq!(regex_prefix("^ab+", "").as_deref(), Some("ab"));
        assert_eq!(regex_prefix("^a.c", "").as_deref(), Some("a"));
        assert_eq!(regex_prefix("^ünï[0-9]", "").as_deref(), Some("ünï"));
        for (p, f) in [
            ("^abc", "i"),
            ("^abc", "m"),
            ("^a b", "x"),
            ("^abc", "q"),
            ("^ab|cd", ""),
            ("abc", ""),
            ("^a?b", ""),
            ("^[ab]", ""),
            ("^\\d", ""),
        ] {
            assert_eq!(regex_prefix(p, f), None, "{p} {f}");
        }
        let v = 0;
        let str_v = call(Function::Str, vec![Expr::Var(v)]);
        let f = KeyFilter::new(&[call(Function::StrStarts, vec![str_v, lit("ab")])], v).unwrap();
        assert_eq!(
            f.key_prefixes(),
            Some(vec![b"\"ab".to_vec(), b"<ab".to_vec()])
        );
        let f = KeyFilter::new(
            &[call(
                Function::Regex,
                vec![Expr::Var(v), lit("^ab"), lit("s")],
            )],
            v,
        )
        .unwrap();
        assert_eq!(f.key_prefixes(), Some(vec![b"\"ab".to_vec()]));
        let f = KeyFilter::new(
            &[call(Function::Contains, vec![Expr::Var(v), lit("ab")])],
            v,
        )
        .unwrap();
        assert_eq!(f.key_prefixes(), None);
    }

    #[test]
    fn lang_and_regex() {
        let v = 3;
        let lang = call(Function::Lang, vec![Expr::Var(v)]);
        let re = call(Function::Regex, vec![Expr::Var(v), lit("^a"), lit("i")]);
        let f = KeyFilter::new(
            &[Expr::And(
                Box::new(call(Function::LangMatches, vec![lang, lit("en")])),
                Box::new(re),
            )],
            v,
        )
        .unwrap();
        assert!(f.test(&key(
            Literal::new_language_tagged_literal_unchecked("Ada", "en-GB").into()
        )));
        assert!(!f.test(&key(
            Literal::new_language_tagged_literal_unchecked("Bob", "en").into()
        )));
        assert!(!f.test(&key(
            Literal::new_language_tagged_literal_unchecked("Ada", "de").into()
        )));
        assert!(!f.test(&key(Literal::new_simple_literal("Ada").into())));

        // other variables, OR and non-constant arguments are not compiled
        assert!(
            KeyFilter::new(&[call(Function::Contains, vec![Expr::Var(1), lit("a")])], v).is_none()
        );
        assert!(
            KeyFilter::new(
                &[Expr::Or(
                    Box::new(call(Function::Contains, vec![Expr::Var(v), lit("a")])),
                    Box::new(call(Function::Contains, vec![Expr::Var(v), lit("b")])),
                )],
                v
            )
            .is_none()
        );
    }

    #[test]
    fn language_keys_validate_utf8_for_every_predicate() {
        let v = 0;
        let lang = |range| {
            call(
                Function::LangMatches,
                vec![call(Function::Lang, vec![Expr::Var(v)]), lit(range)],
            )
        };
        let contains = call(Function::Contains, vec![Expr::Var(v), lit("Ada")]);
        let regex = call(Function::Regex, vec![Expr::Var(v), lit("Ada")]);
        let filters = [
            vec![lang("*")],
            vec![contains.clone()],
            vec![regex.clone()],
            vec![lang("en"), contains.clone(), regex.clone()],
            vec![lang("en"), lang("*"), contains.clone(), regex.clone()],
            vec![regex, contains, lang("en")],
        ];
        let raw = |lex: &[u8], tag: &[u8]| [b"\"".as_slice(), lex, &[KEY_SEP], b"@", tag].concat();
        for exprs in filters {
            let f = KeyFilter::new(&exprs, v).unwrap();
            for tag in [b"EN-gb".as_slice(), b"en--ltr", b"en--rtl"] {
                assert!(f.test(&raw("Ada é 日本語".as_bytes(), tag)));
                assert!(!f.test(&raw(b"Ada\xc3(", tag)));
            }
            for tag in [b"en-\xc3(".as_slice(), b"en-\xc3(--rtl", b"\x80--ltr"] {
                assert!(!f.test(&raw(b"Ada", tag)));
            }
        }
        let f = KeyFilter::new(&[lang("en")], v).unwrap();
        for tag in [b"de".as_slice(), b"english", b"enx--rtl"] {
            assert!(!f.test(&raw(b"Ada", tag)));
        }
    }

    #[test]
    fn utf8_agrees_with_the_standard_validator() {
        let bad: [&[u8]; 9] = [
            b"\x80",
            b"\xc3",
            b"\xc3(",
            b"\xc0\x80",
            b"\xe0\x80\x80",
            b"\xed\xa0\x80",
            b"\xf4\x90\x80\x80",
            b"\xf0\x9f\x99",
            b"\xff",
        ];
        let good: [&[u8]; 4] = [b"a", "é".as_bytes(), "日".as_bytes(), "🙂".as_bytes()];
        let mut inputs: Vec<Vec<u8>> = vec![Vec::new()];
        for len in [1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65] {
            let ascii = vec![b'x'; len];
            inputs.push(ascii.clone());
            for piece in bad.iter().chain(&good) {
                inputs.push([*piece, &ascii].concat());
                inputs.push([&ascii, *piece].concat());
                let (a, b) = ascii.split_at(len / 2);
                inputs.push([a, *piece, b].concat());
            }
        }
        for s in &inputs {
            assert_eq!(utf8(s), std::str::from_utf8(s).ok(), "{s:?}");
        }
    }

    #[test]
    fn malformed_utf8_fails_every_string_test() {
        let v = 0;
        let lex = |lex: &[u8]| [b"\"".as_slice(), lex].concat();
        let lang = |lex: &[u8], tag: &[u8]| [b"\"".as_slice(), lex, &[KEY_SEP], b"@", tag].concat();
        let iri = |i: &[u8]| [b"<".as_slice(), i].concat();
        let strlen = |arg: Expr, op: CmpOp, n: i64| {
            Expr::Cmp(
                Box::new(call(Function::StrLen, vec![arg])),
                Box::new(Expr::Lit(crate::id::Id::UNDEF, Value::Integer(n.into()))),
                op,
            )
        };
        let str_v = call(Function::Str, vec![Expr::Var(v)]);
        let cases: Vec<(Expr, Vec<u8>, Vec<u8>)> = vec![
            // STRLEN counts characters, so `a日` of four bytes has a length of at most 2
            (
                strlen(Expr::Var(v), CmpOp::Le, 2),
                lex("a日".as_bytes()),
                lex(b"a\xe6\x97"),
            ),
            (
                strlen(str_v.clone(), CmpOp::Le, 5),
                iri("urn:日".as_bytes()),
                iri(b"urn:\xe6\x97"),
            ),
            (
                strlen(Expr::Var(v), CmpOp::Ge, 1),
                lang("日".as_bytes(), b"ja"),
                lang(b"a", b"j\xc3"),
            ),
            (
                call(Function::Regex, vec![Expr::Var(v), lit("^a.$")]),
                lex("a日".as_bytes()),
                lex(b"a\xe6"),
            ),
            (
                call(Function::Regex, vec![str_v.clone(), lit("person/1")]),
                iri("http://ex/é/person/1".as_bytes()),
                iri(b"http://ex/\xc3/person/1"),
            ),
            (
                call(Function::Contains, vec![Expr::Var(v), lit("Ada")]),
                lex("Ada é".as_bytes()),
                lex(b"Ada \xc3"),
            ),
            (
                call(Function::Contains, vec![str_v, lit("person/1")]),
                iri("http://ex/é/person/1".as_bytes()),
                iri(b"http://ex/\xed\xa0\x80/person/1"),
            ),
        ];
        for (i, (expr, good, bad)) in cases.into_iter().enumerate() {
            let f = KeyFilter::new(std::slice::from_ref(&expr), v).unwrap();
            let bound = f.bind();
            assert!(f.test(&good) && bound.test(&good), "case {i} on {good:?}");
            assert!(!f.test(&bad) && !bound.test(&bad), "case {i} on {bad:?}");
        }
    }

    #[test]
    fn regex_dot_excludes_carriage_return_unless_s_flag_is_set() {
        let v = 0;
        let cr = key(Literal::new_simple_literal("a\rb").into());
        let lf = key(Literal::new_simple_literal("a\nb").into());
        let ok = key(Literal::new_simple_literal("axb").into());
        let dot = key(Literal::new_simple_literal("a.b").into());

        let f = KeyFilter::new(
            &[call(Function::Regex, vec![Expr::Var(v), lit("^a.b$")])],
            v,
        )
        .unwrap();
        assert!(f.test(&ok) && f.test(&dot));
        assert!(!f.test(&cr) && !f.test(&lf));

        let fs = KeyFilter::new(
            &[call(
                Function::Regex,
                vec![Expr::Var(v), lit("^a.b$"), lit("s")],
            )],
            v,
        )
        .unwrap();
        assert!(fs.test(&ok) && fs.test(&dot) && fs.test(&cr) && fs.test(&lf));

        let fcls = KeyFilter::new(
            &[call(Function::Regex, vec![Expr::Var(v), lit("^a[.]b$")])],
            v,
        )
        .unwrap();
        assert!(fcls.test(&dot) && !fcls.test(&ok) && !fcls.test(&cr));
    }

    #[test]
    fn unicode_simple_case_fold_ascii_partners_are_only_k_and_s() {
        let mut all_non_ascii = String::with_capacity(4 << 20);
        for cp in 0x80u32..=0x10FFFF {
            if let Some(ch) = char::from_u32(cp) {
                all_non_ascii.push(ch);
            }
        }
        // Every ASCII code point except 'k'/'K' and 's'/'S' must never match any
        // non-ASCII scalar value under `(?i)` in `query_regex`.
        let safe_ascii =
            super::super::query_regex::RegexState::compile(None, r"[\x00-\x7F&&[^kKsS]]", "i")
                .unwrap()
                .unwrap();
        assert!(
            !safe_ascii.is_match(&all_non_ascii),
            "found an ASCII byte other than k/s that case-folds to a non-ASCII char"
        );
        // Confirm the two non-ASCII partners (`ſ` and `K`) and non-folding neighbors (`ß`, `İ`, `ı`).
        let re_k = super::super::query_regex::RegexState::compile(None, "k", "i")
            .unwrap()
            .unwrap();
        assert!(re_k.is_match("\u{212A}"));
        let re_s = super::super::query_regex::RegexState::compile(None, "s", "i")
            .unwrap()
            .unwrap();
        assert!(re_s.is_match("\u{017F}"));
        let re_i = super::super::query_regex::RegexState::compile(None, "i", "i")
            .unwrap()
            .unwrap();
        assert!(!re_i.is_match("\u{0130}") && !re_i.is_match("\u{0131}"));
        let re_ss = super::super::query_regex::RegexState::compile(None, "ss", "i")
            .unwrap()
            .unwrap();
        assert!(!re_ss.is_match("\u{00DF}"));
    }

    #[test]
    fn mandatory_literal_extraction_covers_patterns_and_bails_conservatively() {
        let has_pf = |p: &str, f: &str| extract_regex_prefilter(p, f, None).is_some();
        for (p, f) in [
            (".*needle.*", ""),
            (".*needle.*", "i"),
            (".*sparkles.*", "i"),
            (".*desk.*", "i"),
            (r"^http://example\.org/.*/profile$", ""),
            ("abc+def", ""),
            ("(ab){2}cd", ""),
            ("a{3}", ""),
            ("(foo|bar).*baz.*", ""),
            ("apple|banana", ""),
            ("apple|banana", "i"),
            ("(abc_123|xyz_123)", ""),
            ("(abc)?def", ""),
            ("(abc)*def", ""),
            ("a{0,3}def", ""),
            ("ab?cdef", ""),
            ("a b c", "x"),
            ("a.b*c?", "q"),
            ("a.b*c?", "iq"),
            ("(?-i:ABC).*def", "i"),
            ("(?P<name>foo).*bar", ""),
            ("(?<id>baz).*qux", ""),
            ("[a-z]+widget[0-9]+", ""),
            ("[]a]needle[^]b]", ""),
            ("ünï", ""),
            ("straße", "i"),
            ("über", "i"),
        ] {
            assert!(has_pf(p, f), "expected prefilter for {p:?} flags={f:?}");
        }
        for (p, f) in [
            ("a|b", ""),
            ("ab", ""),
            (".*", ""),
            ("^.{0,2}$", ""),
            ("foo|.*", ""),
            ("foo|", ""),
            ("|foo", ""),
            ("foo|ab", ""),
            ("(needle)?", ""),
            ("(needle)*", ""),
            ("(needle){0,5}", ""),
            ("ab?c", ""),
            ("a.*b.*c", ""),
            ("ab+c", ""),
            ("ß", "i"),
            ("İ", "i"),
            ("übe", "i"),
            ("日本", "i"),
            ("(?x)foo # comment", ""),
            ("(?-u)foo", ""),
            ("aaa|bbb|ccc|ddd|eee", ""),
            ("[A-[]|x]]needle", ""),
            ("[a-z&&[^c]]+widget[0-9]+", ""),
            ("[[:alpha:]]+widget", ""),
            ("ab", "q"),
            ("ab", "iq"),
        ] {
            assert!(!has_pf(p, f), "expected no prefilter for {p:?} flags={f:?}");
        }

        // Verify `.*sparkles.*` under `i` splits at both `'s'` and `'k'` to pick `"par"`,
        // `.*smith.*` splits at `'s'` to pick `"mith"`, and `.*desk.*` keeps `"desk"`
        // with `unicode_safe = false` (falling through on non-ASCII haystacks).
        let pf_sparkles = extract_regex_prefilter(".*sparkles.*", "i", None).unwrap();
        assert!(matches!(
            pf_sparkles.clauses.as_slice(),
            [PrefilterClause::Single(MandatoryLit::AsciiIcase(f))]
                if &*f.needle == b"par" && f.unicode_safe
        ));
        let pf_smith = extract_regex_prefilter(".*smith.*", "i", None).unwrap();
        assert!(matches!(
            pf_smith.clauses.as_slice(),
            [PrefilterClause::Single(MandatoryLit::AsciiIcase(f))]
                if &*f.needle == b"mith" && f.unicode_safe
        ));
        let pf_desk = extract_regex_prefilter(".*desk.*", "i", None).unwrap();
        assert!(matches!(
            pf_desk.clauses.as_slice(),
            [PrefilterClause::Single(MandatoryLit::AsciiIcase(f))]
                if &*f.needle == b"desk" && !f.unicode_safe
        ));
    }

    #[test]
    fn prefiltered_regex_matches_unfiltered_regex_across_edge_cases() {
        let terms: Vec<Term> = vec![
            Literal::new_simple_literal("").into(),
            Literal::new_simple_literal("a").into(),
            Literal::new_simple_literal("ab").into(),
            Literal::new_simple_literal("é").into(),
            Literal::new_simple_literal("ß").into(),
            Literal::new_simple_literal("İ").into(),
            Literal::new_simple_literal("needle").into(),
            Literal::new_simple_literal("xxNEEDLEyy").into(),
            Literal::new_simple_literal("sparkles").into(),
            Literal::new_simple_literal("ſparkleſ").into(),
            Literal::new_simple_literal("SPARKLES").into(),
            Literal::new_simple_literal("desk").into(),
            Literal::new_simple_literal("deſk").into(),
            Literal::new_simple_literal("deſ\u{212A}").into(),
            Literal::new_simple_literal("DESK").into(),
            Literal::new_simple_literal("kelvin").into(),
            Literal::new_simple_literal("\u{212A}elvin").into(),
            Literal::new_simple_literal("straße").into(),
            Literal::new_simple_literal("STRAßE").into(),
            Literal::new_simple_literal("STRAẞE").into(),
            Literal::new_simple_literal("STRASSE").into(),
            Literal::new_simple_literal("strasse").into(),
            Literal::new_simple_literal("İstanbul").into(),
            Literal::new_simple_literal("istanbul").into(),
            Literal::new_simple_literal("ISTANBUL").into(),
            Literal::new_simple_literal("ıstanbul").into(),
            Literal::new_simple_literal("İzmir").into(),
            Literal::new_simple_literal("izmir").into(),
            Literal::new_simple_literal("teſt").into(),
            Literal::new_simple_literal("TEST").into(),
            Literal::new_simple_literal("apple pie").into(),
            Literal::new_simple_literal("BANANA split").into(),
            Literal::new_simple_literal("foo-123-baz").into(),
            Literal::new_simple_literal("bar_baz").into(),
            Literal::new_simple_literal("def").into(),
            Literal::new_simple_literal("abcdef").into(),
            Literal::new_simple_literal("abccdef").into(),
            Literal::new_simple_literal("abbc").into(),
            Literal::new_simple_literal("foo\nneedle\rbar").into(),
            Literal::new_simple_literal("a.b*c?").into(),
            Literal::new_simple_literal("ABC_def").into(),
            Literal::new_simple_literal("abc_def").into(),
            Literal::new_language_tagged_literal_unchecked("needle", "en").into(),
            Literal::new_language_tagged_literal_unchecked("deſk", "EN-gb").into(),
            Literal::new_directional_language_tagged_literal_unchecked(
                "teſt",
                "en-US",
                oxrdf::BaseDirection::Ltr,
            )
            .into(),
            Literal::new_directional_language_tagged_literal_unchecked(
                "banana",
                "ar",
                oxrdf::BaseDirection::Rtl,
            )
            .into(),
            Literal::new_typed_literal("needle", NamedNode::new_unchecked("http://ex.org/dt"))
                .into(),
            Literal::new_typed_literal(
                "123",
                NamedNode::new_unchecked("http://www.w3.org/2001/XMLSchema#integer"),
            )
            .into(),
            NamedNode::new_unchecked("http://example.org/person/42/profile").into(),
            NamedNode::new_unchecked("http://example.org/deſk").into(),
            oxrdf::BlankNode::new_unchecked("needle").into(),
            Term::Triple(Box::new(oxrdf::Triple::new(
                NamedNode::new_unchecked("http://example.org/s"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::new_simple_literal("needle"),
            ))),
        ];
        let patterns: &[(&str, &str)] = &[
            (".*needle.*", ""),
            (".*needle.*", "i"),
            (".*sparkles.*", "i"),
            (".*desk.*", "i"),
            (".*kelvin.*", "i"),
            (".*test.*", "i"),
            (".*straße.*", ""),
            (".*straße.*", "i"),
            (".*strasse.*", "i"),
            (".*istanbul.*", "i"),
            (".*İzmir.*", "i"),
            (".*ß.*", "i"),
            ("apple|banana", ""),
            ("apple|banana", "i"),
            ("(foo|bar).*baz.*", ""),
            ("(abc)?def", ""),
            ("(abc)*def", ""),
            ("abc+def", ""),
            ("ab+c", ""),
            ("a|b", ""),
            ("foo|.*", ""),
            ("a.b*c?", "q"),
            ("a.b*c?", "iq"),
            ("n e e d l e", "x"),
            ("(?-i:ABC).*def", "i"),
            ("(?i:abc)_def", ""),
            ("foo|(?i)bar|baz", ""),
            (r"^http://example\.org/.*/profile$", ""),
            ("^foo.*bar$", ""),
            ("^foo.*bar$", "s"),
            ("[]a]needle", ""),
        ];
        let v = 0;
        for &(pattern, flags) in patterns {
            let reference = super::super::query_regex::RegexState::compile(None, pattern, flags)
                .unwrap()
                .unwrap();
            for stringified in [false, true] {
                let arg_expr = if stringified {
                    call(Function::Str, vec![Expr::Var(v)])
                } else {
                    Expr::Var(v)
                };
                let mut args = vec![arg_expr, lit(pattern)];
                if !flags.is_empty() {
                    args.push(lit(flags));
                }
                let expr = call(Function::Regex, args);
                let kf = KeyFilter::new(&[expr], v).unwrap();
                let bound = kf.bind();
                for term in &terms {
                    let k = key(term.clone());
                    let text: Option<&str> = match term {
                        Term::Literal(l)
                            if stringified
                                || l.language().is_some()
                                || l.datatype().as_str()
                                    == "http://www.w3.org/2001/XMLSchema#string" =>
                        {
                            Some(l.value())
                        }
                        Term::NamedNode(n) if stringified => Some(n.as_str()),
                        _ => None,
                    };
                    let expected = text.is_some_and(|s| reference.is_match(s));
                    assert_eq!(
                        kf.test(&k),
                        expected,
                        "KeyFilter::test mismatch: pattern={pattern:?} flags={flags:?} STR={stringified} term={term}"
                    );
                    assert_eq!(
                        bound.test(&k),
                        expected,
                        "BoundKeyFilter::test mismatch: pattern={pattern:?} flags={flags:?} STR={stringified} term={term}"
                    );
                }
            }
        }
    }

    #[test]
    fn vocab_block_prefilter_skips_blocks_and_matches_unfiltered_for_plain_and_fsst() {
        use crate::vocab::{Vocab, VocabWriter, fsst};
        let mut keys: Vec<Vec<u8>> = Vec::new();
        for i in 0..320 {
            let s = match i {
                17 => "Quantum widget".to_string(),
                83 => "deſk lamp".to_string(),
                129 => "STRAẞE north".to_string(),
                145 => "İstanbul bridge".to_string(),
                199 => "Zephyr breeze".to_string(),
                241 => "a".to_string(),
                242 => "ab".to_string(),
                243 => "".to_string(),
                260 => "\u{212A}elvin scale".to_string(),
                _ => format!("common_entry_{i:04}_alpha"),
            };
            let term: Term = match i % 5 {
                0 => Literal::new_simple_literal(&s).into(),
                1 => Literal::new_language_tagged_literal_unchecked(&s, "en").into(),
                2 => Literal::new_directional_language_tagged_literal_unchecked(
                    &s,
                    "en-US",
                    oxrdf::BaseDirection::Ltr,
                )
                .into(),
                3 => Literal::new_typed_literal(&s, NamedNode::new_unchecked("http://ex.org/dt"))
                    .into(),
                _ => Literal::new_simple_literal(&s).into(),
            };
            keys.push(key(term));
        }
        // Add triple terms and IRIs so vocab_spans and table 1 are exercised too.
        for i in 0..32 {
            keys.push(key(Term::Triple(Box::new(oxrdf::Triple::new(
                NamedNode::new_unchecked(format!("http://ex.org/s{i}")),
                NamedNode::new_unchecked("http://ex.org/p"),
                Literal::new_simple_literal(format!("Quantum_triple_{i}")),
            )))));
        }
        for i in 0..128 {
            let suffix = if i == 64 { "Quantum_iri" } else { "common_iri" };
            keys.push(key(NamedNode::new_unchecked(format!(
                "http://ex.org/{suffix}/{i:04}"
            ))
            .into()));
        }
        keys.sort();
        keys.dedup();

        let store = crate::store::Store::in_memory(Default::default());
        let ctx = super::super::ctx::Ctx::new(store.snapshot());

        for use_fsst in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut b = if use_fsst {
                let lits: Vec<&[u8]> = keys
                    .iter()
                    .filter(|k| k.first() == Some(&b'"'))
                    .map(Vec::as_slice)
                    .collect();
                let other: Vec<&[u8]> = keys
                    .iter()
                    .filter(|k| k.first() != Some(&b'"'))
                    .map(Vec::as_slice)
                    .collect();
                VocabWriter::create_fsst(dir.path(), fsst::Encoder::train([&lits, &other])).unwrap()
            } else {
                VocabWriter::create(dir.path()).unwrap()
            };
            for k in &keys {
                b.push(k).unwrap();
            }
            b.finish().unwrap();
            let vocab = Vocab::open_codec(dir.path(), use_fsst).unwrap();
            assert_eq!(vocab.is_fsst(), use_fsst);

            let payloads: Vec<u64> = (0..vocab.len()).collect();
            let v = 0;
            let str_v = || call(Function::Str, vec![Expr::Var(v)]);
            let cases: Vec<(Vec<Expr>, bool)> = vec![
                (
                    vec![call(Function::Regex, vec![str_v(), lit("^STRAẞE")])],
                    false,
                ),
                (
                    vec![call(Function::Contains, vec![str_v(), lit("İstanbul")])],
                    false,
                ),
                (
                    vec![call(Function::Contains, vec![Expr::Var(v), lit("Quantum")])],
                    true,
                ),
                (
                    vec![call(Function::Contains, vec![str_v(), lit("Quantum")])],
                    true,
                ),
                (
                    vec![call(
                        Function::Regex,
                        vec![Expr::Var(v), lit(".*Quantum.*")],
                    )],
                    true,
                ),
                (
                    vec![call(
                        Function::Regex,
                        vec![Expr::Var(v), lit(".*quantum.*"), lit("i")],
                    )],
                    true,
                ),
                (
                    vec![call(
                        Function::Regex,
                        vec![Expr::Var(v), lit(".*desk.*"), lit("i")],
                    )],
                    false,
                ),
                (
                    vec![call(
                        Function::Regex,
                        vec![Expr::Var(v), lit(".*kelvin.*"), lit("i")],
                    )],
                    true,
                ),
                (
                    vec![call(
                        Function::Regex,
                        vec![Expr::Var(v), lit("Quantum|Zephyr")],
                    )],
                    true,
                ),
                (
                    vec![call(Function::Regex, vec![str_v(), lit(".*Quantum_iri.*")])],
                    true,
                ),
                (
                    vec![call(Function::Contains, vec![Expr::Var(v), lit("ab")])],
                    false,
                ),
            ];

            for (exprs, expect_skip) in cases {
                let kf = KeyFilter::new(&exprs, v).unwrap();
                let bound = kf.bind();
                let bp = kf.block_prefilter(&vocab);
                if expect_skip {
                    assert!(bp.is_some(), "expected block prefilter (fsst={use_fsst})");
                }

                // Count skipped blocks directly to prove block-level skipping actually fires.
                let mut skipped_blocks = 0usize;
                let mut hit_filtered = vec![false; payloads.len()];
                if let Some(bp) = bp {
                    let mut j = 0usize;
                    vocab
                        .get_sorted_checked_filtered(
                            &payloads,
                            |blk, raw| {
                                let keep = bp.may_match_block(blk, raw);
                                if !keep {
                                    skipped_blocks += 1;
                                }
                                Ok::<bool, crate::error::Error>(keep)
                            },
                            |_| Ok(()),
                            |p, k| {
                                while payloads[j] != p {
                                    j += 1;
                                }
                                hit_filtered[j] = bound.test(k);
                                Ok(())
                            },
                        )
                        .unwrap();
                } else {
                    bound
                        .test_vocab_payloads(&ctx, &vocab, &payloads, None, &mut hit_filtered)
                        .unwrap();
                }
                if expect_skip {
                    assert!(
                        skipped_blocks > 0,
                        "expected at least one skipped block (fsst={use_fsst})"
                    );
                }

                // Compare against full unfiltered scan over every vocabulary key.
                let mut hit_full = vec![false; payloads.len()];
                bound
                    .test_vocab_payloads(&ctx, &vocab, &payloads, None, &mut hit_full)
                    .unwrap();
                assert_eq!(
                    hit_filtered, hit_full,
                    "block-prefiltered mask diverged from full scan (fsst={use_fsst})"
                );

                // Also verify vocab_spans covers every passing id.
                let mut hit_spans = vec![false; payloads.len()];
                for (a, b) in kf.vocab_spans(&vocab) {
                    let slice = &payloads[a as usize..b as usize];
                    bound
                        .test_vocab_payloads(
                            &ctx,
                            &vocab,
                            slice,
                            bp,
                            &mut hit_spans[a as usize..b as usize],
                        )
                        .unwrap();
                }
                assert_eq!(
                    hit_spans, hit_full,
                    "vocab_spans mask diverged from full scan (fsst={use_fsst})"
                );
            }
        }
    }

    #[test]
    fn char_class_range_open_bracket_declines_extraction_and_matches() {
        use super::super::Optimizations;
        use super::super::opt_tests::{run, solutions};
        use crate::io::{RdfFormat, Source};
        use crate::store::{Store, StoreOptions};

        // `[` is the upper endpoint of range `A-[`, so `]` closes the class and `|x]]needle`
        // is a top-level alternation branch; extraction must decline and `"A"` must match.
        let pattern = "[A-[]|x]]needle";
        assert!(extract_regex_prefilter(pattern, "", None).is_none());
        let v = 0;
        let expr = call(Function::Regex, vec![Expr::Var(v), lit(pattern)]);
        let kf = KeyFilter::new(&[expr], v).unwrap();
        let bound = kf.bind();
        let reference = super::super::query_regex::RegexState::compile(None, pattern, "")
            .unwrap()
            .unwrap();
        for sample in ["A", "B", "[", "x]]needle", "z", "needle", ""] {
            let k = key(Literal::new_simple_literal(sample).into());
            let expected = reference.is_match(sample);
            assert_eq!(kf.test(&k), expected, "sample={sample:?}");
            assert_eq!(bound.test(&k), expected, "sample={sample:?}");
        }
        assert!(kf.test(&key(Literal::new_simple_literal("A").into())));

        // End-to-end SPARQL differential check against unoptimized scalar evaluation.
        let trig = "@prefix ex: <http://ex.org/> .\n\
                    ex:s1 ex:v \"A\" .\n\
                    ex:s2 ex:v \"[\" .\n\
                    ex:s3 ex:v \"x]]needle\" .\n\
                    ex:s4 ex:v \"needle\" .\n\
                    ex:s5 ex:v \"z\" .\n";
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                trig.as_bytes().to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let q =
            "SELECT ?s ?v WHERE { ?s ex:v ?v FILTER(REGEX(?v, \"[A-[]|x]]needle\")) } ORDER BY ?s";
        let fast = run(&store, q, Optimizations::ALL);
        let slow = run(&store, q, Optimizations::NONE);
        assert_eq!(solutions(&fast), solutions(&slow));
        assert_eq!(solutions(&fast).len(), 3);
    }

    #[test]
    fn prefilter_construction_bounds_large_needles_and_alternations() {
        use crate::vocab::{Vocab, VocabWriter};

        // 1 MiB CONTAINS needle deduplicates via fixed `[bool; 256]` stack state.
        let mut huge_needle = "a".repeat(1 << 20);
        huge_needle.push('Q');
        let expr = call(Function::Contains, vec![Expr::Var(0), lit(&huge_needle)]);
        let kf = KeyFilter::new(&[expr], 0).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let mut w = VocabWriter::create(dir.path()).unwrap();
        let mut keys: Vec<Vec<u8>> = (0..64)
            .map(|i| key(Literal::new_simple_literal(format!("plain_{i:04}")).into()))
            .collect();
        keys.sort();
        for k in &keys {
            w.push(k).unwrap();
        }
        w.finish().unwrap();
        let vocab = Vocab::open_codec(dir.path(), false).unwrap();

        let bp = kf
            .block_prefilter(&vocab)
            .expect("Q byte should yield a block prefilter");
        let mut skipped = 0usize;
        let payloads: Vec<u64> = (0..vocab.len()).collect();
        vocab
            .get_sorted_checked_filtered(
                &payloads,
                |blk, raw| {
                    if !bp.may_match_block(blk, raw) {
                        skipped += 1;
                        return Ok::<bool, crate::error::Error>(false);
                    }
                    Ok(true)
                },
                |_| Ok(()),
                |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(skipped, 4, "every block lacking 'Q' must be skipped");

        // Short (< MAX_PATTERN_BYTES) 5-branch alternation directly reaches `parse_alt`
        // and exercises the `MAX_ANY_BRANCHES = 4` bailout, while 4 branches extract.
        assert!(extract_regex_prefilter("abc1|abc2|abc3|abc4", "", None).is_some());
        assert!(extract_regex_prefilter("abc1|abc2|abc3|abc4|abc5", "", None).is_none());

        // Group nesting depth up to MAX_PARSE_DEPTH extracts; deeper nesting bails cleanly.
        assert!(extract_regex_prefilter("((((needle))))", "", None).is_some());
        assert!(extract_regex_prefilter("(((((needle)))))", "", None).is_none());

        // Alternation exceeding MAX_PATTERN_BYTES also bails immediately.
        let mut many_branches = String::new();
        for i in 0..500 {
            if i > 0 {
                many_branches.push('|');
            }
            many_branches.push_str(&format!("b{i:03}"));
        }
        assert!(extract_regex_prefilter(&many_branches, "", None).is_none());

        // High-node pattern exceeding MAX_PARSE_NODES bails cleanly.
        let many_nodes = format!("{}needle", "(a)".repeat(600));
        assert!(extract_regex_prefilter(&many_nodes, "", None).is_none());

        // Long `iq` literal pattern still extracts a bounded prefilter without unbounded runs.
        let long_iq = format!("{}needle", "abé".repeat(2000));
        let pf = extract_regex_prefilter(&long_iq, "iq", None);
        assert!(pf.is_none()); // only 2-byte ASCII runs in first MAX_PATTERN_BYTES
        let long_iq_hit = format!("needle{}", "abé".repeat(2000));
        assert!(extract_regex_prefilter(&long_iq_hit, "iq", None).is_some());
    }

    #[test]
    fn memory_admission_and_cancellation_respected_by_prefiltered_scans() {
        use crate::vocab::{Vocab, VocabWriter};
        let dir = tempfile::tempdir().unwrap();
        let mut b = VocabWriter::create(dir.path()).unwrap();
        // 16 front-coded blocks * 16 keys * ~1 KiB unique suffix ≈ 256 KiB raw bytes (< 256
        // blocks), so byte-bounded polling (64 KiB stride) must fire multiple times mid-scan
        // even when every block is skipped.
        let pad = "x".repeat(1024);
        let mut keys: Vec<Vec<u8>> = (0..256)
            .map(|i| key(Literal::new_simple_literal(format!("entry_{i:04}_{pad}_{i:04}")).into()))
            .collect();
        keys.sort();
        for k in &keys {
            b.push(k).unwrap();
        }
        b.finish().unwrap();
        let vocab = Vocab::open_codec(dir.path(), false).unwrap();
        let payloads: Vec<u64> = (0..vocab.len()).collect();

        let store = crate::store::Store::in_memory(Default::default());
        let mut tiny = super::super::ctx::Ctx::new(store.snapshot());
        tiny.mem_limit = 64;
        let expr = call(
            Function::Regex,
            vec![Expr::Var(0), lit(".*Quantum.*"), lit("i")],
        );
        assert!(
            KeyFilter::new_for(&tiny, std::slice::from_ref(&expr), 0).is_none(),
            "tiny budget must decline KeyFilter admission cleanly"
        );

        let ctx = super::super::ctx::Ctx::new(store.snapshot());
        let kf = KeyFilter::new(&[expr], 0).unwrap();
        let bp = kf.block_prefilter(&vocab).expect("block prefilter");

        // 1. Verify `test_vocab_payloads` polls `ctx.check()` on the 64 KiB byte stride
        // across consecutive skipped blocks (< 256 blocks total, 0 keys decoded).
        let before_checks = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        let mut hit = vec![false; payloads.len()];
        kf.bind()
            .test_vocab_payloads(&ctx, &vocab, &payloads, Some(bp), &mut hit)
            .unwrap();
        let polls = super::super::ctx::CHECKS.with(std::cell::Cell::get) - before_checks;
        assert!(
            polls >= 4,
            "expected byte-bounded polls across ~256 KiB of skipped blocks, got {polls}"
        );
        assert!(hit.iter().all(|&h| !h));

        // 2. Trigger cancellation mid-scan (on the 2nd byte-stride poll, after skipping
        // multiple blocks and before reaching the end of the 16-block vocab).
        let mut blocks_seen = 0usize;
        let mut decoded_keys = 0usize;
        let mut poll_calls = 0usize;
        let mut bytes_since_check = 0usize;
        let err = vocab
            .get_sorted_checked_filtered(
                &payloads,
                |blk, raw| {
                    blocks_seen += 1;
                    let mut poll = || {
                        poll_calls += 1;
                        if poll_calls >= 2 {
                            ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        ctx.check()
                    };
                    bp.may_match_block_checked(blk, raw, &mut bytes_since_check, &mut poll)
                },
                |_| Ok(()),
                |_, _| {
                    decoded_keys += 1;
                    Ok(())
                },
            )
            .unwrap_err();
        assert!(matches!(err, crate::error::Error::Cancelled));
        assert!(
            blocks_seen > 1 && blocks_seen < 16,
            "expected mid-scan stop after skipping some blocks, saw {blocks_seen}/16"
        );
        assert_eq!(decoded_keys, 0);

        // 3. Trigger cancellation mid-block inside a single large (256 KiB) raw block.
        let giant_block = vec![b'a'; 256 << 10];
        let mut giant_polls = 0usize;
        let mut giant_bytes = 0usize;
        let err = bp
            .may_match_block_checked(0, &giant_block, &mut giant_bytes, &mut || {
                giant_polls += 1;
                if giant_polls >= 2 {
                    Err(crate::error::Error::Cancelled)
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert!(matches!(err, crate::error::Error::Cancelled));
        assert_eq!(giant_polls, 2, "must cancel on 2nd 64 KiB chunk mid-block");

        // 4. Verify consecutive sub-64 KiB blocks carry their scanned bytes into the next
        // poll interval so at most 64 KiB is ever scanned between polls.
        let near_limit = vec![b'a'; 60 << 10];
        let mut carry_polls = 0usize;
        let mut carry_bytes = 0usize;
        assert!(
            !bp.may_match_block_checked(0, &near_limit, &mut carry_bytes, &mut || {
                carry_polls += 1;
                Ok::<(), crate::error::Error>(())
            })
            .unwrap()
        );
        assert_eq!(carry_polls, 0);
        assert_eq!(carry_bytes, 60 << 10);
        assert!(
            !bp.may_match_block_checked(0, &near_limit, &mut carry_bytes, &mut || {
                carry_polls += 1;
                Ok::<(), crate::error::Error>(())
            })
            .unwrap()
        );
        assert_eq!(
            carry_polls, 1,
            "second 60 KiB block must poll before exceeding 64 KiB"
        );
        assert_eq!(
            carry_bytes,
            60 << 10,
            "second 60 KiB block must carry its own 60 KiB into the next interval"
        );
    }

    #[test]
    fn end_to_end_differential_contains_and_regex_with_delta_local_and_non_strings() {
        use super::super::Optimizations;
        use super::super::opt_tests::{run, solutions, update};
        use crate::io::{RdfFormat, Source};
        use crate::store::{Store, StoreOptions};

        let mut trig = String::from(
            "@prefix ex: <http://ex.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
        );
        let base_values = [
            "\"\"",
            "\"a\"",
            "\"ab\"",
            "\"é\"",
            "\"ß\"",
            "\"İ\"",
            "\"needle\"",
            "\"xxNEEDLEyy\"",
            "\"sparkles\"",
            "\"ſparkleſ\"",
            "\"SPARKLES\"",
            "\"desk\"",
            "\"deſk\"",
            "\"deſ\u{212A}\"",
            "\"kelvin\"",
            "\"\u{212A}elvin\"",
            "\"straße\"",
            "\"STRAßE\"",
            "\"STRAẞE\"",
            "\"STRASSE\"",
            "\"İstanbul\"",
            "\"istanbul\"",
            "\"ISTANBUL\"",
            "\"ıstanbul\"",
            "\"İzmir\"",
            "\"izmir\"",
            "\"teſt\"",
            "\"TEST\"",
            "\"apple pie\"",
            "\"BANANA split\"",
            "\"foo-123-baz\"",
            "\"bar_baz\"",
            "\"def\"",
            "\"abcdef\"",
            "\"abccdef\"",
            "\"abbc\"",
            "\"a.b*c?\"",
            "\"ABC_def\"",
            "\"abc_def\"",
            "\"needle\"@en",
            "\"deſk\"@EN-gb",
            "\"teſt\"@en-US--ltr",
            "\"banana\"@ar--rtl",
            "\"needle\"^^ex:dt",
            "42",
            "3.14",
            "true",
            "\"2026-12-05\"^^xsd:date",
            "ex:needle_iri",
            "ex:deſk_iri",
            "_:b1",
        ];
        for (i, val) in base_values.iter().enumerate() {
            trig.push_str(&format!("ex:s{i} ex:v {val} .\n"));
        }
        // Add enough filler terms to span multiple front-coded blocks and trigger block skipping.
        for i in 0..400 {
            trig.push_str(&format!("ex:f{i} ex:v \"filler_item_{i:04}\" .\n"));
            trig.push_str(&format!("ex:f{i} ex:tag ex:t{} .\n", i % 5));
        }
        for i in 0..base_values.len() {
            trig.push_str(&format!("ex:s{i} ex:tag ex:t0 .\n"));
        }

        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
            .unwrap();

        // Add delta terms via SPARQL Update (including short, Unicode, lang-tagged, typed, IRI).
        update(
            &store,
            "INSERT DATA { \
             ex:d0 ex:v \"delta_needle\" ; ex:tag ex:t0 . \
             ex:d1 ex:v \"deſk_delta\"@en ; ex:tag ex:t0 . \
             ex:d2 ex:v \"\u{212A}elvin_delta\" ; ex:tag ex:t0 . \
             ex:d3 ex:v \"STRAẞE_delta\" ; ex:tag ex:t0 . \
             ex:d4 ex:v \"ab\" ; ex:tag ex:t0 . \
             ex:d5 ex:v \"delta_needle\"^^ex:dt ; ex:tag ex:t0 . \
             ex:d6 ex:v ex:delta_needle_iri ; ex:tag ex:t0 . \
             ex:d7 ex:v \"İstanbul_delta\"@tr ; ex:tag ex:t0 \
             }",
        );

        let filters = [
            r#"CONTAINS(?v, "needle")"#,
            r#"CONTAINS(STR(?v), "needle")"#,
            r#"CONTAINS(?v, "ab")"#,
            r#"CONTAINS(?v, "needle"@en)"#,
            r#"CONTAINS(?v, "banana"@ar--rtl)"#,
            r#"REGEX(?v, ".*needle.*")"#,
            r#"REGEX(?v, ".*needle.*", "i")"#,
            r#"REGEX(STR(?v), ".*needle.*", "i")"#,
            r#"REGEX(?v, ".*sparkles.*", "i")"#,
            r#"REGEX(?v, ".*desk.*", "i")"#,
            r#"REGEX(?v, ".*kelvin.*", "i")"#,
            r#"REGEX(?v, ".*test.*", "i")"#,
            r#"REGEX(?v, ".*straße.*", "i")"#,
            r#"REGEX(?v, ".*strasse.*", "i")"#,
            r#"REGEX(?v, ".*istanbul.*", "i")"#,
            r#"REGEX(?v, ".*İzmir.*", "i")"#,
            r#"REGEX(?v, ".*ß.*", "i")"#,
            r#"REGEX(?v, "apple|banana", "i")"#,
            r#"REGEX(?v, "(foo|bar).*baz.*")"#,
            r#"REGEX(?v, "(abc)?def")"#,
            r#"REGEX(?v, "abc+def")"#,
            r#"REGEX(?v, "ab+c")"#,
            r#"REGEX(?v, "a.b*c?", "q")"#,
            r#"REGEX(?v, "(?-i:ABC).*def", "i")"#,
            r#"REGEX(?v, "n e e d l e", "x")"#,
        ];

        for f in filters {
            // 1. Direct scan + filter (runs / morsels)
            let q_scan = format!("SELECT ?s ?v WHERE {{ ?s ex:v ?v FILTER({f}) }} ORDER BY ?s ?v");
            let fast = run(&store, &q_scan, Optimizations::ALL);
            let slow = run(&store, &q_scan, Optimizations::NONE);
            assert_eq!(solutions(&fast), solutions(&slow), "{q_scan}");
            // Inline Rust flag syntax `(?-i:...)` is an engine extension not supported by
            // the XPath-only reference evaluator.
            if !f.contains("(?-") {
                super::super::opt_tests::same_as_reference(&store, &q_scan, &fast);
            }

            // 2. Post-join filter (exprcache::key_filter_mask)
            let q_join = format!(
                "SELECT ?s ?v WHERE {{ ?s ex:tag ex:t0 . ?s ex:v ?v FILTER({f}) }} ORDER BY ?s ?v"
            );
            let fast = run(&store, &q_join, Optimizations::ALL);
            let slow = run(&store, &q_join, Optimizations::NONE);
            assert_eq!(solutions(&fast), solutions(&slow), "{q_join}");

            // 3. Count over filtered scan (par_count_on_keys)
            let q_cnt =
                format!("SELECT (COUNT(DISTINCT ?v) AS ?c) WHERE {{ ?s ex:v ?v FILTER({f}) }}");
            let fast = run(&store, &q_cnt, Optimizations::ALL);
            let slow = run(&store, &q_cnt, Optimizations::NONE);
            assert_eq!(solutions(&fast), solutions(&slow), "{q_cnt}");
        }

        // 4. Query-local computed terms (Tag::Local via BIND + CONCAT)
        for f in [
            r#"CONTAINS(?loc, "local_needle")"#,
            r#"REGEX(?loc, ".*local_needle.*", "i")"#,
            r#"REGEX(?loc, ".*deſk_local.*|.*kelvin_local.*", "i")"#,
            r#"REGEX(?loc, ".*desk_local.*", "i")"#,
        ] {
            let q_local = format!(
                "SELECT ?s ?loc WHERE {{ ?s ex:tag ex:t0 . ?s ex:v ?v \
                 BIND(CONCAT(STR(?v), \"_local_needle\") AS ?loc) FILTER({f}) }} ORDER BY ?s ?loc"
            );
            let fast = run(&store, &q_local, Optimizations::ALL);
            let slow = run(&store, &q_local, Optimizations::NONE);
            assert_eq!(solutions(&fast), solutions(&slow), "{q_local}");
            super::super::opt_tests::same_as_reference(&store, &q_local, &fast);
        }
    }
}
