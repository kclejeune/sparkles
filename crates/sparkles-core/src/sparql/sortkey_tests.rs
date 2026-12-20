//! The sort key and the top-k heap against `order_cmp`, which stays the reference.

use super::*;
use crate::sparql::value::Value;
use oxrdf::vocab::xsd;

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

fn typed(lex: &str, dt: &str) -> Value {
    Value::from_typed(lex, dt)
}

/// Values of every class `order_cmp` distinguishes, with ties, equal values of different
/// types, signed zeros, NaN, huge numbers, dates and times with and without timezones
/// near each other, durations of both kinds, composite literals and triple terms.
fn value(r: &mut Rng) -> Option<Value> {
    let small = r.below(9) as i64 - 4;
    Some(match r.below(26) {
        0 => return None,
        1 => Value::BNode(format!("b{}", r.below(4)).into()),
        2 => Value::Iri(
            r.pick(&["http://a", "http://a/b", "http://b", "urn:x", "http://a#"])
                .into(),
        ),
        3 => Value::Str(r.pick(&["", "a", "ab", "b", "B", "é", "a\u{0}"]).into()),
        4 => Value::Lang(
            r.pick(&["a", "ab", "b"]).into(),
            r.pick(&["en", "EN", "en-gb", "fr"]).into(),
        ),
        5 => Value::LangDir(
            r.pick(&["a", "b"]).into(),
            r.pick(&["en", "ar"]).into(),
            if r.below(2) == 0 {
                oxrdf::BaseDirection::Ltr
            } else {
                oxrdf::BaseDirection::Rtl
            },
        ),
        6 => typed(&small.to_string(), xsd::INTEGER.as_str()),
        7 => typed(
            r.pick(&[
                "9223372036854775807",
                "-9223372036854775808",
                "9007199254740993",
                "9007199254740992",
                "16777217",
            ]),
            xsd::INTEGER.as_str(),
        ),
        8 => typed(
            &format!("{small}.{}", r.below(3) * 5),
            xsd::DECIMAL.as_str(),
        ),
        9 => typed(
            r.pick(&[
                "0.1",
                "0.100000001490116",
                "16777216.0",
                "-0.0",
                "123456789012345678.5",
            ]),
            xsd::DECIMAL.as_str(),
        ),
        10 => typed(
            &format!("{small}.{}e0", r.below(3) * 5),
            xsd::DOUBLE.as_str(),
        ),
        11 => typed(
            r.pick(&[
                "NaN",
                "INF",
                "-INF",
                "0.0",
                "-0.0",
                "0.1",
                "9007199254740992",
                "1e300",
            ]),
            xsd::DOUBLE.as_str(),
        ),
        12 => typed(
            r.pick(&["NaN", "0.1", "-0.0", "0.0", "16777216", "2.5", "-1"]),
            xsd::FLOAT.as_str(),
        ),
        13 => typed(r.pick(&["true", "false", "1", "0"]), xsd::BOOLEAN.as_str()),
        14 => typed(
            r.pick(&[
                "2020-01-02T00:00:00+14:00",
                "2020-01-01T15:00:00",
                "2020-01-01T12:00:00Z",
                "2020-01-01T14:00:00+02:00",
                "2020-01-01T12:00:00",
                "2019-12-31T23:00:00-14:00",
                "2021-06-01T00:00:00",
                "2020-01-01T12:00:00.000Z",
            ]),
            xsd::DATE_TIME.as_str(),
        ),
        15 => typed(
            r.pick(&[
                "2020-01-01",
                "2020-01-01Z",
                "2020-01-02+14:00",
                "2019-12-31-10:00",
            ]),
            xsd::DATE.as_str(),
        ),
        16 => typed(
            r.pick(&["12:00:00", "12:00:00Z", "23:00:00-05:00", "01:00:00+14:00"]),
            xsd::TIME.as_str(),
        ),
        17 => typed(
            r.pick(&[
                "P1M", "P30D", "P31D", "P1Y", "PT24H", "P1D", "P0D", "P1MT1H",
            ]),
            xsd::DURATION.as_str(),
        ),
        18 => typed(
            r.pick(&["P1M", "P2M", "P1Y"]),
            xsd::YEAR_MONTH_DURATION.as_str(),
        ),
        19 => typed(
            r.pick(&["P1D", "PT1H", "P30D"]),
            xsd::DAY_TIME_DURATION.as_str(),
        ),
        20 => typed(
            r.pick(&["[1, 2]", "[1]", "[\"a\"]", "[]", "not a list"]),
            super::super::cdt::LIST,
        ),
        21 => typed(
            r.pick(&["{1: 2}", "{}", "{\"a\": 1}"]),
            super::super::cdt::MAP,
        ),
        22 => typed(r.pick(&["x", "y", "1"]), r.pick(&["urn:dt1", "urn:dt2"])),
        23 => typed(
            r.pick(&["abc", "1.5", "99999999999999999999999999"]),
            xsd::INTEGER.as_str(),
        ),
        24 => typed(&small.to_string(), "http://www.w3.org/2001/XMLSchema#int"),
        _ => Value::Triple(std::sync::Arc::new(oxrdf::Triple::new(
            oxrdf::NamedNode::new_unchecked(r.pick(&["http://a", "http://b"])),
            oxrdf::NamedNode::new_unchecked(RDF_TYPE),
            oxrdf::Literal::new_typed_literal(small.to_string(), xsd::INTEGER),
        ))),
    })
}

fn pool(seed: u64, n: usize) -> Vec<Option<Value>> {
    let mut r = Rng(seed);
    (0..n).map(|_| value(&mut r)).collect()
}

#[test]
fn key_order_is_order_cmp_on_every_pair() {
    for seed in 0..4 {
        let values = pool(seed, 600);
        let keys: Vec<SortKey> = values.iter().cloned().map(SortKey::new).collect();
        for (a, ka) in values.iter().zip(&keys) {
            for (b, kb) in values.iter().zip(&keys) {
                let expected = order_cmp(a.as_ref(), b.as_ref());
                assert_eq!(ka.cmp(kb), expected, "{a:?} vs {b:?}");
            }
        }
    }
}

/// The row comparator of the full ORDER BY sort before the keys: `order_cmp` per key,
/// each ascending or descending, ties by row.
fn reference(rows: &[Vec<Option<Value>>], asc: &[bool]) -> impl Fn(usize, usize) -> Ordering {
    move |a, b| {
        for (k, up) in asc.iter().enumerate() {
            let o = order_cmp(rows[a][k].as_ref(), rows[b][k].as_ref());
            let o = if *up { o } else { o.reverse() };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    }
}

fn rows(r: &mut Rng, n: usize, width: usize, families: &[u64]) -> Vec<Vec<Option<Value>>> {
    (0..n)
        .map(|_| {
            (0..width)
                .map(|_| {
                    loop {
                        let v = value(r);
                        if families.is_empty() || families.contains(&class_of(&v)) {
                            break v;
                        }
                    }
                })
                .collect()
        })
        .collect()
}

fn class_of(v: &Option<Value>) -> u64 {
    u64::from(SortKey::new(v.clone()).class)
}

fn keyed(rows: &[Vec<Option<Value>>]) -> Vec<Vec<SortKey>> {
    rows.iter()
        .map(|row| row.iter().cloned().map(SortKey::new).collect())
        .collect()
}

#[test]
fn full_sort_by_keys_is_the_comparator_sort() {
    // Same comparisons, same algorithm: the same permutation, totally ordered or not.
    let mut r = Rng(7);
    for case in 0..200 {
        let width = 1 + case % 3;
        let n = [0, 1, 2, 5, 40, 300, 2500][case % 7];
        let asc: Vec<bool> = (0..width).map(|_| r.below(2) == 0).collect();
        let rows = rows(&mut r, n, width, &[]);
        let keys = keyed(&rows);
        let expected = sort_positions(n, reference(&rows, &asc));
        let actual = sort_positions(n, |a, b| cmp_keys(&keys[a], &keys[b], &asc));
        assert_eq!(actual, expected, "case {case}");
    }
}

/// Whether `order` is consistent with every pairwise comparison, which makes it the only
/// order a correct sort or selection can produce.
fn consistent(order: &[usize], cmp: &impl Fn(usize, usize) -> Ordering) -> bool {
    for (i, &a) in order.iter().enumerate() {
        for &b in &order[i + 1..] {
            if cmp(a, b).then(a.cmp(&b)) != Ordering::Less {
                return false;
            }
        }
    }
    true
}

fn top_k(keys: &[Vec<SortKey>], asc: &[bool], k: usize, lazy: bool) -> Vec<usize> {
    let mut heap = TopK::new(k, asc.to_vec());
    for (i, row) in keys.iter().enumerate() {
        if lazy && heap.screen(&row[0]) == Screen::Reject {
            heap.skip();
            continue;
        }
        heap.offer(row.clone(), i);
    }
    heap.into_sorted().into_iter().map(|e| e.payload).collect()
}

#[test]
fn heap_is_the_prefix_of_the_sort_when_values_are_totally_ordered() {
    // Families whose order is total among themselves: unbound, blank nodes, IRIs,
    // strings, language strings, booleans and other literals; numbers are drawn
    // separately below.
    let total = [0, 1, 2, 3, 4, 6, 13];
    let mut r = Rng(11);
    let mut checked = 0;
    for case in 0..400 {
        let width = 1 + case % 3;
        let n = [1, 3, 17, 64, 500][case % 5];
        let asc: Vec<bool> = (0..width).map(|_| r.below(2) == 0).collect();
        let families: &[u64] = if case % 4 == 0 { &[5] } else { &total };
        let rows = rows(&mut r, n, width, families);
        let keys = keyed(&rows);
        let cmp = reference(&rows, &asc);
        let sorted = sort_positions(n, &cmp);
        if !consistent(&sorted, &cmp) {
            continue;
        }
        checked += 1;
        for k in [1, 2, 7, n / 2, n.saturating_sub(1), n, n + 3] {
            if k == 0 {
                continue;
            }
            let want = &sorted[..k.min(n)];
            assert_eq!(top_k(&keys, &asc, k, false), want, "case {case} k {k}");
            assert_eq!(top_k(&keys, &asc, k, true), want, "case {case} k {k} lazy");
        }
    }
    assert!(checked > 300, "{checked}");
}

#[test]
fn heap_ties_keep_input_order() {
    let v = |i: i64| Some(typed(&i.to_string(), xsd::INTEGER.as_str()));
    let rows: Vec<Vec<Option<Value>>> = [3, 1, 3, 2, 1, 3, 1].iter().map(|&i| vec![v(i)]).collect();
    let keys = keyed(&rows);
    assert_eq!(top_k(&keys, &[true], 4, true), [1, 4, 6, 3]);
    assert_eq!(top_k(&keys, &[false], 4, true), [0, 2, 5, 3]);
    // equal numbers of different types are ordered by lexical form, then datatype
    let rows = vec![
        vec![Some(typed("1.0e0", xsd::DOUBLE.as_str()))],
        vec![Some(typed("1", xsd::INTEGER.as_str()))],
        vec![Some(typed("1.0", xsd::DECIMAL.as_str()))],
        vec![Some(typed("01", xsd::INTEGER.as_str()))],
    ];
    let keys = keyed(&rows);
    let sorted = sort_positions(rows.len(), reference(&rows, &[true]));
    assert_eq!(top_k(&keys, &[true], 3, false), sorted[..3]);
}

#[test]
fn errors_and_unbound_sort_first_and_tie() {
    let rows = vec![
        vec![
            Some(Value::Str("a".into())),
            Some(Value::Iri("http://b".into())),
        ],
        vec![None, Some(Value::Iri("http://c".into()))],
        vec![Some(Value::Iri("http://a".into())), None],
        vec![None, Some(Value::Iri("http://a".into()))],
        vec![None, None],
    ];
    let keys = keyed(&rows);
    assert_eq!(top_k(&keys, &[true, true], 3, true), [4, 3, 1]);
    assert_eq!(top_k(&keys, &[false, true], 2, true), [0, 2]);
    assert_eq!(top_k(&keys, &[true, false], 5, true), [1, 3, 4, 2, 0]);
}

#[test]
fn partial_dates_are_compared_by_the_comparator() {
    // 2020-01-02T00:00:00+14:00 (10:00Z) < 2020-01-01T12:00:00Z (12:00Z) <
    // 2020-01-01T15:00:00 (15:00 implicit UTC): strict weak order with no cycle.
    let dates = [
        "2020-01-02T00:00:00+14:00",
        "2020-01-01T15:00:00",
        "2020-01-01T12:00:00Z",
    ];
    let values: Vec<Option<Value>> = dates
        .iter()
        .map(|d| Some(typed(d, xsd::DATE_TIME.as_str())))
        .collect();
    let keys: Vec<SortKey> = values.iter().cloned().map(SortKey::new).collect();
    for (a, ka) in values.iter().zip(&keys) {
        for (b, kb) in values.iter().zip(&keys) {
            assert_eq!(ka.cmp(kb), order_cmp(a.as_ref(), b.as_ref()));
        }
    }
    assert_eq!(keys[0].cmp(&keys[2]), Ordering::Less);
    assert_eq!(keys[2].cmp(&keys[1]), Ordering::Less);
    assert_eq!(keys[0].cmp(&keys[1]), Ordering::Less);
    // the heap is deterministic for each input order, and keeps the heap's answer
    // whether rows arrive one at a time or are offered after a screen
    for perm in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let rows: Vec<Vec<SortKey>> = [perm[0], perm[0], perm[1], perm[2]]
            .iter()
            .map(|&i| vec![keys[i].clone()])
            .collect();
        for k in 1..=4 {
            let a = top_k(&rows, &[true], k, false);
            assert_eq!(a, top_k(&rows, &[true], k, true), "{perm:?} {k}");
            assert_eq!(a.len(), k);
        }
    }
}

#[test]
fn descending_multiple_keys_match_the_comparator() {
    let mut r = Rng(23);
    for case in 0..300 {
        let rows = rows(&mut r, 120, 3, &[0, 2, 3, 5]);
        let asc = [case % 2 == 0, case % 3 == 0, case % 5 == 0];
        let keys = keyed(&rows);
        let cmp = reference(&rows, &asc);
        let sorted = sort_positions(rows.len(), &cmp);
        if !consistent(&sorted, &cmp) {
            continue;
        }
        for k in [1, 10, 119, 120] {
            assert_eq!(
                top_k(&keys, &asc, k, true),
                sorted[..k],
                "case {case} k {k}"
            );
        }
    }
}

fn test_ctx() -> (crate::store::Store, crate::sparql::ctx::Ctx) {
    let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
    let ctx = crate::sparql::ctx::Ctx::new(store.snapshot());
    (store, ctx)
}

fn cols_from_rows(rows: &[Vec<Option<Value>>]) -> Vec<Column<Option<Value>>> {
    let width = rows.first().map_or(0, Vec::len);
    (0..width)
        .map(|k| Column::Rows {
            vals: rows.iter().map(|r| r[k].clone()).collect(),
            _charge: None,
        })
        .collect()
}

fn assert_radix_matches_reference(
    ctx: &crate::sparql::ctx::Ctx,
    rows: &[Vec<Option<Value>>],
    asc: &[bool],
    label: &str,
) {
    let n = rows.len();
    let expected = sort_positions(n, reference(rows, asc));

    let cols = cols_from_rows(rows);
    let actual_vals = sort_positions_by_keys(ctx, n, &cols, asc).expect(label);
    assert_eq!(actual_vals, expected, "{label}: sort_positions_by_keys");

    let sk_owned = keyed(rows);
    let sk_refs: Vec<&[SortKey]> = sk_owned.iter().map(Vec::as_slice).collect();
    let actual_sk = sort_positions_by_sortkeys(ctx, &sk_refs, asc).expect(label);
    assert_eq!(actual_sk, expected, "{label}: sort_positions_by_sortkeys");
}

#[test]
fn f64_order_key_matches_order_cmp_on_all_edge_cases() {
    let vals = [
        f64::NEG_INFINITY,
        -f64::MAX,
        -1.0e100,
        -1.0,
        -f64::MIN_POSITIVE,
        -f64::from_bits(1),
        -0.0,
        0.0,
        f64::from_bits(1),
        f64::MIN_POSITIVE,
        1.0,
        1.0e100,
        f64::MAX,
        f64::INFINITY,
        f64::NAN,
        -f64::NAN,
    ];
    for &a in &vals {
        let ka = f64_to_order_key(a);
        assert!(ka > 0, "UNDEF key 0 must stay below all f64 values: {a}");
        let va = Some(Value::Double(a.into()));
        for &b in &vals {
            let kb = f64_to_order_key(b);
            let vb = Some(Value::Double(b.into()));
            assert_eq!(
                ka.cmp(&kb),
                order_cmp(va.as_ref(), vb.as_ref()),
                "mismatch for {a:?} ({:#018x}) vs {b:?} ({:#018x})",
                a.to_bits(),
                b.to_bits()
            );
        }
    }
}

#[test]
fn radix_homogeneous_i64_edge_cases_and_undef() {
    let (_store, ctx) = test_ctx();
    let mut r = Rng(101);
    let n = RADIX_THRESHOLD + 513;
    let specials = [
        i64::MIN,
        i64::MIN + 1,
        -1_000_000_000_000,
        -1,
        0,
        1,
        1_000_000_000_000,
        i64::MAX - 1,
        i64::MAX,
    ];

    for with_undef in [false, true] {
        let rows: Vec<Vec<Option<Value>>> = (0..n)
            .map(|i| {
                let v = if with_undef && i % 17 == 0 {
                    None
                } else if i < specials.len() * 4 {
                    Some(Value::Integer(specials[i % specials.len()].into()))
                } else {
                    Some(Value::Integer((r.next() as i64).into()))
                };
                vec![v]
            })
            .collect();
        for asc in [true, false] {
            assert_radix_matches_reference(
                &ctx,
                &rows,
                &[asc],
                &format!("i64 undef={with_undef} asc={asc}"),
            );
        }
    }
}

#[test]
fn radix_homogeneous_f64_and_f32_edge_cases() {
    let (_store, ctx) = test_ctx();
    let mut r = Rng(202);
    let n = RADIX_THRESHOLD + 333;
    let f64_specials = [
        f64::NEG_INFINITY,
        -f64::MAX,
        -1.5,
        -f64::from_bits(1),
        -0.0,
        0.0,
        f64::from_bits(1),
        1.5,
        f64::MAX,
        f64::INFINITY,
        f64::NAN,
        -f64::NAN,
    ];

    let rows_f64: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = if i % 19 == 0 {
                None
            } else if i < f64_specials.len() * 8 {
                Some(Value::Double(f64_specials[i % f64_specials.len()].into()))
            } else {
                let bits = r.next();
                Some(Value::Double(f64::from_bits(bits).into()))
            };
            vec![v]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_f64, &[asc], &format!("f64 asc={asc}"));
    }

    let f32_specials = [
        f32::NEG_INFINITY,
        -f32::MAX,
        -2.5,
        -f32::from_bits(1),
        -0.0,
        0.0,
        f32::from_bits(1),
        2.5,
        f32::MAX,
        f32::INFINITY,
        f32::NAN,
    ];
    let rows_f32: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = if i % 23 == 0 {
                None
            } else if i < f32_specials.len() * 8 {
                Some(Value::Float(f32_specials[i % f32_specials.len()].into()))
            } else {
                Some(Value::Float(f32::from_bits(r.next() as u32).into()))
            };
            vec![v]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_f32, &[asc], &format!("f32 asc={asc}"));
    }
}

#[test]
fn radix_homogeneous_bool_decimal_temporal_iri_str_undef() {
    let (_store, ctx) = test_ctx();
    let mut r = Rng(303);
    let n = RADIX_THRESHOLD + 257;

    // Bool + UNDEF
    let rows_bool: Vec<Vec<Option<Value>>> = (0..n)
        .map(|_| {
            vec![match r.below(3) {
                0 => None,
                1 => Some(Value::Bool(false)),
                _ => Some(Value::Bool(true)),
            }]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_bool, &[asc], &format!("bool asc={asc}"));
    }

    // Decimal (including values differing only in the lowest 10^-18 digits)
    let rows_dec: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = if i % 29 == 0 {
                None
            } else if i % 5 == 0 {
                // Cluster near 1e18 + small delta so f64 keys collide and exercise tie-break.
                let raw = 100_000_000_000_000_000_000_000i128 + (r.below(16) as i128) - 8;
                Some(Value::Decimal(oxsdatatypes::Decimal::from_be_bytes(
                    raw.to_be_bytes(),
                )))
            } else {
                let raw = ((r.next() as i64) as i128) * 1_000_000;
                Some(Value::Decimal(oxsdatatypes::Decimal::from_be_bytes(
                    raw.to_be_bytes(),
                )))
            };
            vec![v]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_dec, &[asc], &format!("decimal asc={asc}"));
    }

    // DateTime with mixed timezones and equal instants
    let dt_pool = [
        "2020-01-02T00:00:00+14:00",
        "2020-01-01T15:00:00",
        "2020-01-01T12:00:00Z",
        "2020-01-01T14:00:00+02:00",
        "2020-01-01T12:00:00.0000001Z",
        "2020-01-01T12:00:00.0000002Z",
        "2019-12-31T23:00:00-14:00",
        "2025-06-15T08:30:00Z",
    ];
    let rows_dt: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = if i % 31 == 0 {
                None
            } else {
                Some(typed(r.pick(&dt_pool), xsd::DATE_TIME.as_str()))
            };
            vec![v]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_dt, &[asc], &format!("datetime asc={asc}"));
    }

    // IRIs (including common prefix and varied prefixes)
    let rows_iri: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = if i % 37 == 0 {
                None
            } else if i % 3 == 0 {
                Some(Value::Iri(
                    format!("http://example.org/item/{:06}", r.below(500)).into(),
                ))
            } else {
                Some(Value::Iri(format!("urn:x:{:08x}", r.next() as u32).into()))
            };
            vec![v]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_iri, &[asc], &format!("iri asc={asc}"));
    }

    // Strings (including empty string, NUL bytes, and long shared prefixes)
    let rows_str: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = match i % 11 {
                0 => None,
                1 => Some(Value::Str("".into())),
                2 => Some(Value::Str("\0".into())),
                3 => Some(Value::Str(
                    format!("prefix_shared_{:04}", r.below(64)).into(),
                )),
                _ => Some(Value::Str(format!("s{:06x}", r.below(4096)).into())),
            };
            vec![v]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_str, &[asc], &format!("str asc={asc}"));
    }

    // All UNDEF
    let rows_undef: Vec<Vec<Option<Value>>> = vec![vec![None]; n];
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_undef, &[asc], &format!("undef asc={asc}"));
    }
}

#[test]
fn radix_mixed_numerics_and_heterogeneous_fallback_match_reference() {
    let (_store, ctx) = test_ctx();
    let mut r = Rng(404);
    let n = RADIX_THRESHOLD + 200;

    // Int + Double near 2^53 (must not lose precision!)
    let boundary_ints = [
        9_007_199_254_740_991i64,
        9_007_199_254_740_992,
        9_007_199_254_740_993,
        9_007_199_254_740_994,
        9_007_199_254_740_995,
        9_007_199_254_740_996,
        0,
        -1,
    ];
    let boundary_f64 = [
        9_007_199_254_740_992.0f64,
        9_007_199_254_740_994.0,
        9_007_199_254_740_996.0,
        -0.0,
        0.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    let rows_int_f64: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = match i % 5 {
                0 => None,
                1 | 2 => Some(Value::Integer(
                    boundary_ints[r.below(boundary_ints.len() as u64) as usize].into(),
                )),
                _ => Some(Value::Double(
                    boundary_f64[r.below(boundary_f64.len() as u64) as usize].into(),
                )),
            };
            vec![v]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(
            &ctx,
            &rows_int_f64,
            &[asc],
            &format!("int+f64 near 2^53 asc={asc}"),
        );
    }

    // Int + Decimal
    let rows_int_dec: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = if i % 2 == 0 {
                Some(Value::Integer((r.below(100) as i64 - 50).into()))
            } else {
                Some(typed(
                    &format!("{}.{}", r.below(100) as i64 - 50, r.below(10)),
                    xsd::DECIMAL.as_str(),
                ))
            };
            vec![v]
        })
        .collect();
    for asc in [true, false] {
        assert_radix_matches_reference(&ctx, &rows_int_dec, &[asc], &format!("int+dec asc={asc}"));
    }
}

#[test]
fn radix_multi_key_ties_and_recursive_secondary_key() {
    let (_store, ctx) = test_ctx();
    let mut r = Rng(505);
    // Large enough that each bool bucket has > RADIX_THRESHOLD rows, exercising recursive
    // secondary-key radix sort as well as tie-breaking on tertiary keys.
    let n = RADIX_THRESHOLD * 3 + 77;
    let rows: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let k0 = match i % 3 {
                0 => Some(Value::Bool(false)),
                1 => Some(Value::Bool(true)),
                _ => None,
            };
            let k1 = Some(Value::Integer((r.below(2048) as i64 - 1024).into()));
            let k2 = Some(Value::Str(format!("v{:02}", r.below(16)).into()));
            vec![k0, k1, k2]
        })
        .collect();

    for asc in [
        [true, true, true],
        [false, true, false],
        [true, false, true],
        [false, false, false],
    ] {
        assert_radix_matches_reference(&ctx, &rows, &asc, &format!("multi-key asc={asc:?}"));
    }
}

#[test]
fn radix_base_iri_sortkeys_and_topk_into_sorted_with_ctx() {
    let (_store, ctx) = test_ctx();
    let mut r = Rng(606);
    let n = RADIX_THRESHOLD + 256;

    let ordinals: Vec<Option<u64>> = (0..n)
        .map(|i| {
            if i % 13 == 0 {
                None
            } else {
                Some(r.below(10_000))
            }
        })
        .collect();

    let key_rows: Vec<Vec<SortKey>> = ordinals
        .iter()
        .map(|&ord| match ord {
            None => vec![SortKey::NULL],
            Some(id) => vec![
                SortKey::new(Some(Value::Iri(format!("http://ex/{id:06}").into())))
                    .with_base_iri(id),
            ],
        })
        .collect();
    let key_refs: Vec<&[SortKey]> = key_rows.iter().map(Vec::as_slice).collect();

    for asc in [true, false] {
        let expected = sort_positions(n, |a, b| cmp_keys(&key_rows[a], &key_rows[b], &[asc]));
        let actual = sort_positions_by_sortkeys(&ctx, &key_refs, &[asc]).unwrap();
        assert_eq!(actual, expected, "BaseIri asc={asc}");

        let mut heap = TopK::new(n + 10, vec![asc]);
        for (i, row) in key_rows.iter().enumerate() {
            heap.offer(row.clone(), i);
        }
        let got: Vec<usize> = heap
            .into_sorted_with_ctx(&ctx)
            .unwrap()
            .into_iter()
            .map(|e| e.payload)
            .collect();
        assert_eq!(got, expected, "TopK::into_sorted_with_ctx asc={asc}");
    }
}

#[test]
fn radix_inline_ids_fast_path_and_fallbacks() {
    let (_store, ctx) = test_ctx();
    let mut r = Rng(707);
    let n = RADIX_THRESHOLD + 300;

    // 1. Homogeneous inline Tag::Int + Tag::Undef
    let int_ids: Vec<Id> = (0..n)
        .map(|i| {
            if i % 17 == 0 {
                Id::UNDEF
            } else {
                Id::from_i64((r.below(100_000) as i64) - 50_000).unwrap()
            }
        })
        .collect();
    let int_rows: Vec<Vec<Option<Value>>> = int_ids
        .iter()
        .map(|&id| {
            vec![if id.is_undef() {
                None
            } else {
                Some(Value::Integer(id.as_i64().into()))
            }]
        })
        .collect();
    for asc in [true, false] {
        let expected = sort_positions(n, reference(&int_rows, &[asc]));
        let got = sort_positions_by_ids(&ctx, &int_ids, asc)
            .unwrap()
            .expect("inline Tag::Int should use radix fast path");
        assert_eq!(got, expected, "inline Tag::Int asc={asc}");
    }

    // 2. Homogeneous inline Tag::Double (including -0.0, +0.0, +/-INF, NaN) + UNDEF
    let d_specials = [
        f64::NEG_INFINITY,
        -123.5,
        -0.0,
        0.0,
        123.5,
        f64::INFINITY,
        f64::NAN,
    ];
    let double_ids: Vec<Id> = (0..n)
        .map(|i| {
            if i % 19 == 0 {
                Id::UNDEF
            } else if i < d_specials.len() * 8 {
                Id::from_f64(d_specials[i % d_specials.len()]).unwrap()
            } else {
                let f = ((r.below(10_000) as i64) - 5_000) as f64 * 0.25;
                Id::from_f64(f).unwrap()
            }
        })
        .collect();
    let double_rows: Vec<Vec<Option<Value>>> = double_ids
        .iter()
        .map(|&id| {
            vec![if id.is_undef() {
                None
            } else {
                Some(Value::Double(id.as_f64().into()))
            }]
        })
        .collect();
    for asc in [true, false] {
        let expected = sort_positions(n, reference(&double_rows, &[asc]));
        let got = sort_positions_by_ids(&ctx, &double_ids, asc)
            .unwrap()
            .expect("inline Tag::Double should use radix fast path");
        assert_eq!(got, expected, "inline Tag::Double asc={asc}");
    }

    // 3. Homogeneous inline Tag::Bool + UNDEF
    let bool_ids: Vec<Id> = (0..n)
        .map(|_| match r.below(3) {
            0 => Id::UNDEF,
            1 => Id::from_bool(false),
            _ => Id::from_bool(true),
        })
        .collect();
    let bool_rows: Vec<Vec<Option<Value>>> = bool_ids
        .iter()
        .map(|&id| {
            vec![if id.is_undef() {
                None
            } else {
                Some(Value::Bool(id.as_bool()))
            }]
        })
        .collect();
    for asc in [true, false] {
        let expected = sort_positions(n, reference(&bool_rows, &[asc]));
        let got = sort_positions_by_ids(&ctx, &bool_ids, asc)
            .unwrap()
            .expect("inline Tag::Bool should use radix fast path");
        assert_eq!(got, expected, "inline Tag::Bool asc={asc}");
    }

    // 4. Homogeneous inline Tag::Decimal + UNDEF
    let dec_ids: Vec<Id> = (0..n)
        .map(|i| {
            if i % 23 == 0 {
                Id::UNDEF
            } else {
                let d: oxsdatatypes::Decimal =
                    format!("{}.{}", r.below(500) as i64 - 250, r.below(1000))
                        .parse()
                        .unwrap();
                Id::new(Tag::Decimal, crate::id::pack_decimal(d).unwrap())
            }
        })
        .collect();
    let dec_rows: Vec<Vec<Option<Value>>> = dec_ids
        .iter()
        .map(|&id| {
            vec![if id.is_undef() {
                None
            } else {
                Some(Value::Decimal(crate::id::unpack_decimal(id.payload())))
            }]
        })
        .collect();
    for asc in [true, false] {
        let expected = sort_positions(n, reference(&dec_rows, &[asc]));
        let got = sort_positions_by_ids(&ctx, &dec_ids, asc)
            .unwrap()
            .expect("inline Tag::Decimal should use radix fast path");
        assert_eq!(got, expected, "inline Tag::Decimal asc={asc}");
    }

    // 5. Same-timezone inline Tag::DateTime + UNDEF
    let dt_same_tz_ids: Vec<Id> = (0..n)
        .map(|i| {
            if i % 29 == 0 {
                Id::UNDEF
            } else {
                let day = 1 + r.below(28);
                let hour = r.below(24);
                let sec = r.below(60);
                let lex = format!("2024-03-{day:02}T{hour:02}:00:{sec:02}Z");
                crate::id::inline_literal(&lex, xsd::DATE_TIME.as_str()).unwrap()
            }
        })
        .collect();
    let dt_rows: Vec<Vec<Option<Value>>> = dt_same_tz_ids
        .iter()
        .map(|&id| {
            vec![if id.is_undef() {
                None
            } else {
                let lex = crate::id::unpack_date_time(id.payload(), false);
                Some(typed(&lex, xsd::DATE_TIME.as_str()))
            }]
        })
        .collect();
    for asc in [true, false] {
        let expected = sort_positions(n, reference(&dt_rows, &[asc]));
        let got = sort_positions_by_ids(&ctx, &dt_same_tz_ids, asc)
            .unwrap()
            .expect("same-tz inline Tag::DateTime should use radix fast path");
        assert_eq!(got, expected, "inline Tag::DateTime asc={asc}");
    }

    // 6. Mixed-timezone Tag::DateTime must fall back (Ok(None))
    let mut dt_mixed_tz = dt_same_tz_ids.clone();
    dt_mixed_tz[n / 2] =
        crate::id::inline_literal("2024-03-10T12:00:00+02:00", xsd::DATE_TIME.as_str()).unwrap();
    assert!(
        sort_positions_by_ids(&ctx, &dt_mixed_tz, true)
            .unwrap()
            .is_none()
    );

    // 7. Mixed Tag::Int + Tag::Double must fall back (Ok(None))
    let mut mixed_num = int_ids.clone();
    mixed_num[n / 2] = Id::from_f64(1.5).unwrap();
    assert!(
        sort_positions_by_ids(&ctx, &mixed_num, true)
            .unwrap()
            .is_none()
    );

    // 8. Non-inline Tag::Vocab must fall back (Ok(None))
    let mut with_vocab = int_ids.clone();
    with_vocab[n / 2] = Id::new(crate::id::Tag::Vocab, 42);
    assert!(
        sort_positions_by_ids(&ctx, &with_vocab, true)
            .unwrap()
            .is_none()
    );

    // 9. All Tag::Undef returns identity
    let all_undef = vec![Id::UNDEF; n];
    let got = sort_positions_by_ids(&ctx, &all_undef, true)
        .unwrap()
        .unwrap();
    assert_eq!(got, (0..n).collect::<Vec<_>>());
}

#[test]
fn radix_tight_memory_budget_falls_back_cleanly_without_latching_error() {
    let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
    let mut ctx = crate::sparql::ctx::Ctx::new(store.snapshot());
    // Smaller than 2 * n * 16 bytes (~136 KiB) so try_charge_optional refuses the radix
    // scratch buffer and falls back to in-place comparison sort.
    ctx.mem_limit = 4_096;

    let mut r = Rng(808);
    let n = RADIX_THRESHOLD + 128;
    let rows: Vec<Vec<Option<Value>>> = (0..n)
        .map(|_| vec![Some(Value::Integer((r.next() as i64).into()))])
        .collect();

    assert_radix_matches_reference(&ctx, &rows, &[true], "tight budget ASC");
    assert_radix_matches_reference(&ctx, &rows, &[false], "tight budget DESC");
    // Context must remain healthy (no memory refusal latched).
    ctx.check().unwrap();

    // Direct inline-Id fast path must return Ok(None) under tight budget without latching.
    let ids: Vec<Id> = (0..n)
        .map(|i| Id::from_i64((n - i) as i64).unwrap())
        .collect();
    assert!(sort_positions_by_ids(&ctx, &ids, true).unwrap().is_none());
    ctx.check().unwrap();
}

#[test]
fn radix_respects_cancellation() {
    let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
    let ctx = crate::sparql::ctx::Ctx::new(store.snapshot());
    ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);

    let n = RADIX_THRESHOLD + 64;
    let rows: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| vec![Some(Value::Integer((i as i64).into()))])
        .collect();
    let cols = cols_from_rows(&rows);
    assert!(sort_positions_by_keys(&ctx, n, &cols, &[true]).is_err());

    let sk_owned = keyed(&rows);
    let sk_refs: Vec<&[SortKey]> = sk_owned.iter().map(Vec::as_slice).collect();
    assert!(sort_positions_by_sortkeys(&ctx, &sk_refs, &[true]).is_err());

    let ids: Vec<Id> = (0..n).map(|i| Id::from_i64(i as i64).unwrap()).collect();
    assert!(sort_positions_by_ids(&ctx, &ids, true).is_err());

    let mut heap = TopK::new(n + 1, vec![true]);
    for (i, row) in sk_owned.iter().enumerate() {
        heap.offer(row.clone(), i);
    }
    assert!(heap.into_sorted_with_ctx(&ctx).is_err());
}

#[test]
fn radix_mid_run_cancellation_in_tiebreak_and_scan() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    let n = 16_384usize;
    let mut r = Rng(909);

    // 1. Mid-run cancellation inside heapsort_entries_fallible on a 16,384-row
    // shared-prefix string run (every row collides on the 8-byte prefix key).
    {
        let (_store, ctx) = test_ctx();
        let vals: Vec<Option<Value>> = (0..n)
            .map(|_| {
                Some(Value::Str(
                    format!("prefix_shared_{:06}", r.below(10_000)).into(),
                ))
            })
            .collect();
        let col = Column::Rows {
            vals,
            _charge: None,
        };
        let mut src: Vec<RadixEntry> = (0..n)
            .map(|i| RadixEntry {
                key: 0,
                pos: i as u32,
            })
            .collect();
        let strict = extract_value_keys(&ctx, &col, true, &mut src)
            .unwrap()
            .expect("homogeneous Str column");
        assert!(!strict);
        let mut dst = vec![RadixEntry { key: 0, pos: 0 }; n];
        let in_dst = lsd_radix_sort(&ctx, &mut src, &mut dst).unwrap();
        let (sorted, scratch) = if in_dst {
            (&mut dst[..], &mut src[..])
        } else {
            (&mut src[..], &mut dst[..])
        };

        let comps = AtomicUsize::new(0);
        let res = resolve_radix_runs(
            &ctx,
            sorted,
            scratch,
            0,
            strict,
            1,
            &|_, _, _| Ok(None),
            &|a, b| {
                let c = comps.fetch_add(1, AtomicOrdering::Relaxed);
                if c == 500 {
                    ctx.cancel.store(true, AtomicOrdering::Relaxed);
                }
                order_cmp(col.get(a).as_ref(), col.get(b).as_ref())
            },
        );
        assert!(res.is_err(), "expected mid-run cancellation error");
        let total = comps.load(AtomicOrdering::Relaxed);
        assert!(
            total < 16_000,
            "cancellation should stop promptly within ~4096 sift steps, ran {total} comparisons"
        );
    }

    // 2. Mid-run cancellation on a 16,384-row repeated-decimal tie run.
    {
        let (_store, ctx) = test_ctx();
        let vals: Vec<Option<Value>> = (0..n)
            .map(|_| {
                let raw = 100_000_000_000_000_000_000_000i128 + (r.below(1024) as i128);
                Some(Value::Decimal(oxsdatatypes::Decimal::from_be_bytes(
                    raw.to_be_bytes(),
                )))
            })
            .collect();
        let col = Column::Rows {
            vals,
            _charge: None,
        };
        let mut src: Vec<RadixEntry> = (0..n)
            .map(|i| RadixEntry {
                key: 0,
                pos: i as u32,
            })
            .collect();
        let strict = extract_value_keys(&ctx, &col, true, &mut src)
            .unwrap()
            .expect("homogeneous Decimal column");
        assert!(!strict);
        let mut dst = vec![RadixEntry { key: 0, pos: 0 }; n];
        let in_dst = lsd_radix_sort(&ctx, &mut src, &mut dst).unwrap();
        let (sorted, scratch) = if in_dst {
            (&mut dst[..], &mut src[..])
        } else {
            (&mut src[..], &mut dst[..])
        };

        let comps = AtomicUsize::new(0);
        let res = resolve_radix_runs(
            &ctx,
            sorted,
            scratch,
            0,
            strict,
            1,
            &|_, _, _| Ok(None),
            &|a, b| {
                let c = comps.fetch_add(1, AtomicOrdering::Relaxed);
                if c == 250 {
                    ctx.cancel.store(true, AtomicOrdering::Relaxed);
                }
                order_cmp(col.get(a).as_ref(), col.get(b).as_ref())
            },
        );
        assert!(res.is_err(), "expected mid-run decimal cancellation error");
        let total = comps.load(AtomicOrdering::Relaxed);
        assert!(
            total < 16_000,
            "decimal cancellation should stop promptly, ran {total} comparisons"
        );
    }

    // 3. Mid-run cancellation inside the equal-key run scan itself: a tiny 2-element
    // run triggers cancel, and the following 16,384-element constant-key run aborts
    // during the run-length scan before even entering the comparator.
    {
        let (_store, ctx) = test_ctx();
        let mut sorted = Vec::with_capacity(n + 2);
        sorted.push(RadixEntry { key: 1, pos: 0 });
        sorted.push(RadixEntry { key: 1, pos: 1 });
        for i in 0..n {
            sorted.push(RadixEntry {
                key: 2,
                pos: (i + 2) as u32,
            });
        }
        let mut scratch = vec![RadixEntry { key: 0, pos: 0 }; sorted.len()];
        let run2_entered = AtomicUsize::new(0);
        let res = resolve_radix_runs(
            &ctx,
            &mut sorted,
            &mut scratch,
            0,
            false,
            1,
            &|_, _, _| Ok(None),
            &|a, b| {
                if a < 2 && b < 2 {
                    ctx.cancel.store(true, AtomicOrdering::Relaxed);
                } else {
                    run2_entered.fetch_add(1, AtomicOrdering::Relaxed);
                }
                a.cmp(&b)
            },
        );
        assert!(
            res.is_err(),
            "expected cancellation during equal-key run scan"
        );
        assert_eq!(
            run2_entered.load(AtomicOrdering::Relaxed),
            0,
            "run scan must abort before sorting the 16,384-row run"
        );
    }

    // 4. Inline Tag::Decimal colliding run (16,384 rows): verify both the O(N)
    // already-ordered shortcut and prompt mid-run cancellation during tie-break.
    {
        let (_store, ctx) = test_ctx();
        let base_mantissa = 1i128 << 54;
        // All 4 values share the exact same f64 coarse key (54+ bits > 53-bit significand).
        let ids: Vec<Id> = (0..n)
            .map(|i| {
                let raw = (base_mantissa + (3 - (i % 4)) as i128) * 1_000_000_000_000_000_000;
                let d = oxsdatatypes::Decimal::from_be_bytes(raw.to_be_bytes());
                Id::new(Tag::Decimal, crate::id::pack_decimal(d).unwrap())
            })
            .collect();
        let got = sort_positions_by_ids(&ctx, &ids, true)
            .unwrap()
            .expect("inline Tag::Decimal colliding run should use radix fast path");
        let mut expected: Vec<usize> = (0..n).collect();
        expected.sort_by(|&a, &b| {
            let va = i128::from_be_bytes(crate::id::unpack_decimal(ids[a].payload()).to_be_bytes());
            let vb = i128::from_be_bytes(crate::id::unpack_decimal(ids[b].payload()).to_be_bytes());
            va.cmp(&vb).then(a.cmp(&b))
        });
        assert_eq!(got, expected, "colliding inline Tag::Decimal sort");

        // Mid-run cancellation inside heapsort_entries_fallible on the 16,384 colliding
        // inline Tag::Decimal entries.
        let mut entries: Vec<RadixEntry> = (0..n)
            .map(|i| RadixEntry {
                key: 0,
                pos: i as u32,
            })
            .collect();
        let comps = AtomicUsize::new(0);
        let res = heapsort_entries_fallible(&ctx, &mut entries, &|a, b| {
            let c = comps.fetch_add(1, AtomicOrdering::Relaxed);
            if c == 250 {
                ctx.cancel.store(true, AtomicOrdering::Relaxed);
            }
            let va = i128::from_be_bytes(
                crate::id::unpack_decimal(ids[a.pos as usize].payload()).to_be_bytes(),
            );
            let vb = i128::from_be_bytes(
                crate::id::unpack_decimal(ids[b.pos as usize].payload()).to_be_bytes(),
            );
            va.cmp(&vb).then(a.pos.cmp(&b.pos))
        });
        assert!(
            res.is_err(),
            "expected mid-run cancellation on colliding inline Tag::Decimal"
        );
        let total = comps.load(AtomicOrdering::Relaxed);
        assert!(
            total < 16_000,
            "inline Tag::Decimal cancellation should stop promptly, ran {total} comparisons"
        );
    }
}

#[test]
fn e2e_select_order_by_5000_rows() {
    use crate::io::{RdfFormat, Source};
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use oxrdf::Term;

    let n = 5_000usize;
    let mut r = Rng(1234);
    let mut ttl = String::with_capacity(n * 128);
    ttl.push_str("@prefix ex: <http://example.org/> .\n");
    ttl.push_str("@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n");

    let mut expected_int: Vec<(i64, usize)> = Vec::with_capacity(n);
    let mut expected_double: Vec<(f64, usize)> = Vec::with_capacity(n);
    let mut expected_multi: Vec<(i64, i64, usize)> = Vec::with_capacity(n);
    let mut expected_str: Vec<(String, usize)> = Vec::with_capacity(n);

    for i in 0..n {
        let score = (r.below(100_000) as i64) - 50_000;
        let bucket = (i % 5) as i64;
        let weight = ((r.below(10_000) as i64) - 5_000) as f64 * 0.25;
        let label = format!("lbl_{:04}_{:04}", r.below(500), i);
        ttl.push_str(&format!(
            "ex:r{i:04} ex:score {score} ; ex:bucket {bucket} ; ex:weight \"{weight}E0\"^^xsd:double ; ex:label \"{label}\" .\n"
        ));
        expected_int.push((score, i));
        expected_double.push((weight, i));
        expected_multi.push((bucket, score, i));
        expected_str.push((label, i));
    }

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let opts = QueryOptions::default();

    let run_int_query = |sparql: &str| -> Vec<i64> {
        query(snap.clone(), sparql, &opts)
            .unwrap()
            .test_application_rows()
            .iter()
            .map(|row| match row[0].as_ref() {
                Some(Term::Literal(l)) => l.value().parse::<i64>().unwrap(),
                other => panic!("unexpected term: {other:?}"),
            })
            .collect()
    };

    // 1. Single-key inline integer ASC (exercises sort_positions_by_ids fast path)
    let got_int_asc =
        run_int_query("SELECT ?s WHERE { ?x <http://example.org/score> ?s } ORDER BY ?s");
    let mut want_int: Vec<i64> = expected_int.iter().map(|&(s, _)| s).collect();
    want_int.sort();
    assert_eq!(got_int_asc, want_int, "ORDER BY ?s ASC");

    // 2. Single-key inline integer DESC
    let got_int_desc =
        run_int_query("SELECT ?s WHERE { ?x <http://example.org/score> ?s } ORDER BY DESC(?s)");
    want_int.reverse();
    assert_eq!(got_int_desc, want_int, "ORDER BY DESC(?s)");

    // 3. Single-key inline double ASC
    let got_double: Vec<f64> = query(
        snap.clone(),
        "SELECT ?w WHERE { ?x <http://example.org/weight> ?w } ORDER BY ?w",
        &opts,
    )
    .unwrap()
    .test_application_rows()
    .iter()
    .map(|row| match row[0].as_ref() {
        Some(Term::Literal(l)) => l.value().parse::<f64>().unwrap(),
        other => panic!("unexpected term: {other:?}"),
    })
    .collect();
    let mut want_double: Vec<f64> = expected_double.iter().map(|&(w, _)| w).collect();
    want_double.sort_by(f64::total_cmp);
    assert_eq!(got_double, want_double, "ORDER BY ?w ASC");

    // 4. Multi-key ORDER BY ?bucket ASC, ?score DESC (exercises sort_positions_by_keys)
    let got_multi: Vec<(i64, i64)> = query(
        snap.clone(),
        "SELECT ?b ?s WHERE { ?x <http://example.org/bucket> ?b ; <http://example.org/score> ?s } ORDER BY ?b DESC(?s)",
        &opts,
    )
    .unwrap()
    .test_application_rows()
    .iter()
    .map(|row| {
        let b = match row[0].as_ref() {
            Some(Term::Literal(l)) => l.value().parse::<i64>().unwrap(),
            other => panic!("unexpected b: {other:?}"),
        };
        let s = match row[1].as_ref() {
            Some(Term::Literal(l)) => l.value().parse::<i64>().unwrap(),
            other => panic!("unexpected s: {other:?}"),
        };
        (b, s)
    })
    .collect();
    let mut want_multi: Vec<(i64, i64)> = expected_multi.iter().map(|&(b, s, _)| (b, s)).collect();
    want_multi.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    assert_eq!(got_multi, want_multi, "ORDER BY ?b DESC(?s)");

    // 5. String ORDER BY ?label ASC (exercises decoded Str radix + tie-break path)
    let got_str: Vec<String> = query(
        snap.clone(),
        "SELECT ?l WHERE { ?x <http://example.org/label> ?l } ORDER BY ?l",
        &opts,
    )
    .unwrap()
    .test_application_rows()
    .iter()
    .map(|row| match row[0].as_ref() {
        Some(Term::Literal(l)) => l.value().to_string(),
        other => panic!("unexpected l: {other:?}"),
    })
    .collect();
    let mut want_str: Vec<String> = expected_str.into_iter().map(|(l, _)| l).collect();
    want_str.sort();
    assert_eq!(got_str, want_str, "ORDER BY ?l ASC");

    // 6. Cursor SELECT ... ORDER BY ?s LIMIT 5000 (exercises TopK::into_sorted_with_ctx)
    let cursor_opts = crate::sparql::cursor::CursorOptions {
        batch_rows: 256,
        ..crate::sparql::cursor::CursorOptions::default()
    };
    let mut cursor = crate::sparql::cursor::select_cursor(
        snap,
        "SELECT ?s WHERE { ?x <http://example.org/score> ?s } ORDER BY ?s LIMIT 5000",
        &opts,
        &cursor_opts,
    )
    .unwrap();
    let mut got_cursor_int = Vec::with_capacity(n);
    while let Some(batch) = cursor.next_batch().unwrap() {
        for row_idx in 0..batch.len() {
            let owned = batch.term(row_idx, 0).unwrap();
            match owned.as_ref().map(|t| t.as_term()) {
                Some(Term::Literal(l)) => {
                    got_cursor_int.push(l.value().parse::<i64>().unwrap());
                }
                other => panic!("unexpected cursor term: {other:?}"),
            }
        }
    }
    let mut want_int_asc: Vec<i64> = expected_int.iter().map(|&(s, _)| s).collect();
    want_int_asc.sort();
    assert_eq!(
        got_cursor_int, want_int_asc,
        "cursor ORDER BY ?s LIMIT 5000"
    );
}

#[test]
fn parallel_radix_foaf_name_strings_and_long_shared_prefixes() {
    let (_store, ctx) = test_ctx();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let single = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();

    let first = [
        "Ada", "Alan", "Barbara", "Frances", "Margaret", "Niklaus", "Fei-Fei", "Donald",
    ];
    let last = [
        "Lovelace",
        "Turing",
        "Hopper",
        "Dijkstra",
        "Knuth",
        "Hamilton",
        "Berners-Lee",
    ];

    let n = PAR_SORT_THRESHOLD * 2 + 123;
    let mut r = Rng(2026);

    // 1. foaf:name-style strings with heavy 8-byte prefix collisions, NULs, empty, and UNDEF.
    let foaf_rows: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = match i % 251 {
                0 => None,
                1 => Some(Value::Str("".into())),
                2 => Some(Value::Str("\0".into())),
                3 => Some(Value::Str("Margaret".into())),
                4 => Some(Value::Str("Margaret\0a".into())),
                5 => Some(Value::Str(
                    format!("Organization {}", r.below(5_000)).into(),
                )),
                _ => {
                    let f = first[r.below(first.len() as u64) as usize];
                    let l = last[r.below(last.len() as u64) as usize];
                    Some(Value::Str(format!("{f} {l} {}", r.below(50_000)).into()))
                }
            };
            vec![v]
        })
        .collect();

    for asc in [true, false] {
        pool.install(|| {
            assert_radix_matches_reference(
                &ctx,
                &foaf_rows,
                &[asc],
                &format!("par4 foaf:name asc={asc}"),
            );
        });
        single.install(|| {
            assert_radix_matches_reference(
                &ctx,
                &foaf_rows,
                &[asc],
                &format!("par1 foaf:name asc={asc}"),
            );
        });
    }

    // 2. Long shared-prefix IRIs (> 64 bytes identical prefix -> exercises prefix refinement
    //    cap + parallel fallible introsort fallback).
    let long_prefix = "http://example.org/very/long/shared/namespace/prefix/beyond/64/bytes/item/";
    assert!(long_prefix.len() > STRING_PREFIX_MAX_OFFSET);
    let iri_rows: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let v = if i % 101 == 0 {
                None
            } else {
                Some(Value::Iri(
                    format!("{long_prefix}{:06}", r.below(20_000)).into(),
                ))
            };
            vec![v]
        })
        .collect();

    for asc in [true, false] {
        pool.install(|| {
            assert_radix_matches_reference(
                &ctx,
                &iri_rows,
                &[asc],
                &format!("par4 long-prefix IRI asc={asc}"),
            );
        });
    }

    // 3. Multi-key (strict primary Bool + secondary foaf:name Str + tertiary Int) above
    //    PAR_SORT_THRESHOLD, exercising parallel recursive secondary-key + text prefix sort.
    let multi_rows: Vec<Vec<Option<Value>>> = (0..n)
        .map(|i| {
            let k0 = Some(Value::Bool(i % 2 == 0));
            let f = first[r.below(first.len() as u64) as usize];
            let l = last[r.below(last.len() as u64) as usize];
            let k1 = Some(Value::Str(format!("{f} {l} {}", r.below(1_000)).into()));
            let k2 = Some(Value::Integer((r.below(512) as i64 - 256).into()));
            vec![k0, k1, k2]
        })
        .collect();
    pool.install(|| {
        assert_radix_matches_reference(
            &ctx,
            &multi_rows,
            &[true, false, true],
            "par4 multi-key (Bool, Str, Int)",
        );
    });
}

#[test]
fn parallel_radix_inline_ids_and_colliding_decimals() {
    let (_store, ctx) = test_ctx();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let n = PAR_SORT_THRESHOLD * 2 + 77;
    let mut r = Rng(3030);

    // 1. Homogeneous inline Tag::Int + UNDEF above PAR_SORT_THRESHOLD
    let int_ids: Vec<Id> = (0..n)
        .map(|i| {
            if i % 37 == 0 {
                Id::UNDEF
            } else {
                Id::from_i64((r.next() as i64) >> 4).unwrap()
            }
        })
        .collect();
    let int_rows: Vec<Vec<Option<Value>>> = int_ids
        .iter()
        .map(|&id| {
            vec![if id.is_undef() {
                None
            } else {
                Some(Value::Integer(id.as_i64().into()))
            }]
        })
        .collect();
    for asc in [true, false] {
        pool.install(|| {
            let expected = sort_positions(n, reference(&int_rows, &[asc]));
            let got = sort_positions_by_ids(&ctx, &int_ids, asc)
                .unwrap()
                .expect("parallel inline Tag::Int radix path");
            assert_eq!(got, expected, "par4 inline Tag::Int asc={asc}");
        });
    }

    // 2. Late non-inline Tag::Vocab (past the 64-entry pre-check) must fall back cleanly
    //    across parallel extraction chunks.
    let mut late_vocab = int_ids.clone();
    late_vocab[n - 1] = Id::new(crate::id::Tag::Vocab, 7);
    pool.install(|| {
        assert!(
            sort_positions_by_ids(&ctx, &late_vocab, true)
                .unwrap()
                .is_none()
        );
    });

    // 3. Colliding inline Tag::Decimal (> PAR_SORT_THRESHOLD rows sharing coarse f64 keys)
    let base_mantissa = 1i128 << 54;
    let dec_ids: Vec<Id> = (0..n)
        .map(|i| {
            if i % 53 == 0 {
                Id::UNDEF
            } else {
                let raw = (base_mantissa + (r.below(32) as i128)) * 1_000_000_000_000_000_000;
                let d = oxsdatatypes::Decimal::from_be_bytes(raw.to_be_bytes());
                Id::new(Tag::Decimal, crate::id::pack_decimal(d).unwrap())
            }
        })
        .collect();
    let dec_rows: Vec<Vec<Option<Value>>> = dec_ids
        .iter()
        .map(|&id| {
            vec![if id.is_undef() {
                None
            } else {
                Some(Value::Decimal(crate::id::unpack_decimal(id.payload())))
            }]
        })
        .collect();
    for asc in [true, false] {
        pool.install(|| {
            let expected = sort_positions(n, reference(&dec_rows, &[asc]));
            let got = sort_positions_by_ids(&ctx, &dec_ids, asc)
                .unwrap()
                .expect("parallel colliding Tag::Decimal radix path");
            assert_eq!(got, expected, "par4 colliding Tag::Decimal asc={asc}");
        });
    }
}

#[test]
fn parallel_radix_cancellation_and_tight_budget() {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let n = PAR_SORT_THRESHOLD * 2 + 17;
    let mut r = Rng(4040);

    let rows: Vec<Vec<Option<Value>>> = (0..n)
        .map(|_| {
            vec![Some(Value::Str(
                format!("Margaret Lovelace {}", r.below(10_000)).into(),
            ))]
        })
        .collect();
    let cols = cols_from_rows(&rows);

    // 1. Pre-cancelled context aborts cleanly on parallel path.
    let (_store, ctx) = test_ctx();
    ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    pool.install(|| {
        assert!(sort_positions_by_keys(&ctx, n, &cols, &[true]).is_err());
    });

    // 2. Tight memory budget falls back to comparison sort cleanly without latching error.
    let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
    let mut tight_ctx = crate::sparql::ctx::Ctx::new(store.snapshot());
    tight_ctx.mem_limit = 4_096;
    pool.install(|| {
        assert_radix_matches_reference(&tight_ctx, &rows, &[true], "par4 tight budget");
        tight_ctx.check().unwrap();
    });
}

#[test]
fn parallel_year_histograms_on_ordinary_worker_stacks() {
    // Run in a child so a worker stack fault fails just this regression.
    const CHILD: &str = "SPARKLES_TEST_YEAR_HISTOGRAM_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("parallel_year_histograms_on_ordinary_worker_stacks")
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success(), "radix worker exited with {status}");
        return;
    }
    let (_store, ctx) = test_ctx();
    let n = 9_100_003;
    let ids: Vec<_> = (0..n)
        .map(|i| Id::from_i64(1950 + (i * 31 % 84) as i64).unwrap())
        .collect();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(20)
        .stack_size(2 << 20)
        .build()
        .unwrap();
    pool.install(|| {
        let positions = sort_positions_by_ids(&ctx, &ids, true).unwrap().unwrap();
        assert_eq!(positions.len(), n);
        assert!(
            positions
                .windows(2)
                .all(|p| (ids[p[0]], p[0]) < (ids[p[1]], p[1]))
        );
    });
}

#[test]
fn refused_parallel_histogram_preserves_sequential_buffer_parity() {
    let (_store, mut ctx) = test_ctx();
    ctx.mem_limit = 1024;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    pool.install(|| {
        let mut src: Vec<_> = (0..50_000)
            .map(|pos| RadixEntry {
                key: u64::from(pos % 13),
                pos,
            })
            .collect();
        let mut dst = src.clone();
        let in_dst = par_radix_sort_masked(&ctx, &mut src, &mut dst, 1).unwrap();
        let sorted = if in_dst { dst } else { src };
        assert!(
            sorted
                .windows(2)
                .all(|w| (w[0].key, w[0].pos) < (w[1].key, w[1].pos))
        );
        ctx.check().unwrap();
    });
}
