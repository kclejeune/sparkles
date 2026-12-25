//! Jena's highlighting of `text:query` literals (`"highlight:…"`), which runs Lucene's
//! `Highlighter` with a `SimpleFragmenter` and a `SimpleHTMLFormatter`.
//!
//! The literal is cut into fragments of about `z:` characters at token boundaries. A new
//! fragment starts at the first token that ends at or after the next multiple of the
//! fragment size. A fragment scores the number of distinct query words it contains, and
//! the best `m:` fragments are kept, best first. With `jf:`, adjacent ones are merged and
//! those without a match dropped. Each matching token is wrapped in the `s:` and `e:`
//! marks (a phrase only where it occurs), and with `jh:` two marked tokens separated by
//! one space are marked as one. The fragments are joined with `f:`.
//!
//! Tokens that overlap, such as CJK bigrams, form a group, as in Lucene's `TokenGroup`.
//! A group is marked once, from its first matching token to its last, and is never split
//! between fragments.

use super::HighlightOpts;
use super::lucene::Matchers;
use tantivy::tokenizer::TextAnalyzer;

/// The highlighted fragments of `text`, or `None` when no token matches.
pub fn highlight(
    text: &str,
    opts: &HighlightOpts,
    m: &Matchers,
    analyzer: &mut TextAnalyzer,
) -> Option<String> {
    // tokens: byte range, and whether the query matches them
    // The analyzer reuses its token. Copy normalized bytes into one arena
    // and keep byte offsets separate from positions used by phrase queries.
    let mut arena = String::new();
    let mut toks = Vec::new();
    let mut stream = analyzer.token_stream(text);
    while let Some(t) = stream.next() {
        let start = arena.len();
        arena.push_str(&t.text);
        toks.push((t.offset_from, t.offset_to, t.position, start..arena.len()));
    }
    let marks = m.marks(
        &toks
            .iter()
            .map(|t| (t.2, &arena[t.3.clone()]))
            .collect::<Vec<_>>(),
    );
    if !marks.contains(&true) {
        return None;
    }
    // groups of overlapping tokens: the byte range of the matching ones, or of the first
    // token when none matches, and whether any does
    let mut groups: Vec<(usize, usize, bool)> = Vec::new();
    // fragments: the byte offset each starts at, its tokens and its groups. As in Lucene,
    // the first group never starts one, and a fragment starts right after the range of the
    // group before its first, so it begins with the text between them.
    let mut frags = vec![(0usize, 0..0usize, 0..0usize)];
    let mut chars = 0usize;
    // the end of the text covered so far, which is the end of the current group
    let mut at = 0usize;
    let mut n = 1usize;
    for (i, &(from, to, ..)) in toks.iter().enumerate() {
        let distinct = from >= at;
        if to > at {
            chars += text[at..to].chars().count();
            at = to;
        }
        match groups.last_mut() {
            Some(g) if !distinct => {
                if marks[i] {
                    *g = if g.2 {
                        (g.0, g.1.max(to), true)
                    } else {
                        (from, to, true)
                    };
                }
            }
            last => {
                if let Some(g) = last
                    && chars >= opts.frag_size.saturating_mul(n)
                {
                    n += 1;
                    frags.push((g.1, i..i, groups.len()..groups.len()));
                }
                groups.push((from, to, marks[i]));
            }
        }
        let frag = frags.last_mut().unwrap();
        frag.1.end = i + 1;
        frag.2.end = groups.len();
    }
    let bounds = |f: usize| {
        let end = frags.get(f + 1).map_or(text.len(), |n| n.0);
        (frags[f].0, end)
    };
    let mut words = Vec::new();
    let mut score = |r: &std::ops::Range<usize>| {
        words.clear();
        words.extend(
            r.clone()
                .filter(|&i| marks[i])
                .map(|i| &arena[toks[i].3.clone()]),
        );
        words.sort_unstable();
        words.dedup();
        words.len()
    };
    // the best fragments, best first (an earlier one first on a tie)
    let mut best: Vec<(usize, usize, usize)> = (0..frags.len())
        .map(|f| (f, f, score(&frags[f].1)))
        .collect();
    let rank = |f: &(usize, usize, usize)| (std::cmp::Reverse(f.2), f.0);
    if best.len() > opts.max_frags {
        best.select_nth_unstable_by_key(opts.max_frags, rank);
        best.truncate(opts.max_frags);
    }
    best.sort_unstable_by_key(rank);
    let mut best: Vec<Option<(usize, usize, usize)>> = best.into_iter().map(Some).collect();
    if opts.join_frags {
        // merge kept fragments that follow each other in the text; the merged one takes
        // the place of the better of the two
        'merge: loop {
            for i in 0..best.len() {
                for j in 0..best.len() {
                    let (Some(a), Some(b)) = (best[i], best[j]) else {
                        continue;
                    };
                    if i != j && a.1 + 1 == b.0 {
                        let merged = (a.0, b.1, a.2.max(b.2));
                        let (keep, drop) = if a.2 > b.2 { (i, j) } else { (j, i) };
                        best[keep] = Some(merged);
                        best[drop] = None;
                        continue 'merge;
                    }
                }
            }
            break;
        }
    }
    // as in Lucene, only merging drops the fragments without a match
    let out: Vec<String> = best
        .into_iter()
        .flatten()
        .filter(|f| f.2 > 0 || !opts.join_frags)
        .map(|(first, last, _)| {
            let (start, _) = bounds(first);
            let (_, end) = bounds(last);
            let mut s = String::new();
            let mut pos = start;
            for &(from, to, marked) in &groups[frags[first].2.start..frags[last].2.end] {
                if marked {
                    s.push_str(&text[pos..from]);
                    s.push_str(&opts.start);
                    s.push_str(&text[from..to]);
                    s.push_str(&opts.end);
                    pos = to;
                }
            }
            s.push_str(&text[pos..end]);
            if opts.join_hi {
                s = s.replace(&format!("{} {}", opts.end, opts.start), " ");
            }
            s
        })
        .collect();
    (!out.is_empty()).then(|| out.join(&opts.frag_sep))
}
