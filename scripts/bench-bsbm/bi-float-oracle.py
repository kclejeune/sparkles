#!/usr/bin/env python3
"""Check engines' BSBM BI q4 and q5 answers against exact averages computed from the data.

    bi-float-oracle.py DATASET.nt QUERIES_DIR RAW_DIR [--json OUT]

Both queries average `xsd:float(xsd:string(?price))`. SPARQL 1.1 (section 18.5.1.4)
defines AVG as Sum(S) / Count(S), and Sum adds the values with op:numeric-add in an order
the specification leaves open. Each addition of two xsd:float values is rounded to xsd:float
(XPath 3.1 section 4.2), so engines that add in different orders, or that keep a wider
accumulator, legitimately return different floats. Their answers then differ beyond the 12
significant digits that scripts/bench-answers.py compares, and q4 can even rank rows
differently when two ratios are within that rounding.

This script parses the N-Triples once, computes for every instance of q4 and q5 the exact
rational mean of the float-rounded prices, and compares each engine's raw SPARQL JSON
answer (`<query>.<engine>.json`, as bench-answers.py writes it with ANSWERS_RAW_DIR) with
it. A value agrees when it is within the error bound of a float summation in any order,
n * 2^-24 of the sum of magnitudes plus one rounding of the quotient, which the bound
follows from the standard analysis of recursive summation. Integers (q5's review counts),
IRIs and the row set must match exactly, each row once, except that q4's top ten may leave
out a feature whose ratio can rank below every returned one within the bounds.
"""
import json
import math
import re
import struct
import sys
from fractions import Fraction

TYPE = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>"
V = "http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/"
FEATURE, PRODUCT, PRICE = f"<{V}productFeature>", f"<{V}product>", f"<{V}price>"
REVIEW_FOR, COUNTRY = f"<{V}reviewFor>", f"<{V}country>"
REVIEWER = "<http://purl.org/stuff/rev#reviewer>"
EPS = Fraction(1, 2 ** 24)  # unit roundoff of binary32
LINE = re.compile(r'^(<[^>]*>|_:\S+) (<[^>]*>) (<[^>]*>|_:\S+|"(?:[^"\\]|\\.)*"(?:\^\^<[^>]*>|@\S+)?) \.$')


BINARY32_OVERFLOW = Fraction((1 << 25) - 1) * Fraction(1 << 103)


def round_binary32(exact):
    """Round an exact rational directly to IEEE-754 binary32 (ties-to-even), or None on overflow."""
    if exact == 0:
        return Fraction(0)
    neg = exact < 0
    ax = -exact if neg else exact
    if ax >= BINARY32_OVERFLOW:
        return None
    num, den = ax.numerator, ax.denominator
    exp = num.bit_length() - den.bit_length()
    if exp >= 0:
        if num < (den << exp):
            exp -= 1
        elif num >= (den << (exp + 1)):
            exp += 1
    else:
        if (num << (-exp)) < den:
            exp -= 1
        elif (num << (-exp - 1)) >= den:
            exp += 1
    shift = max(exp - 23, -149)
    scaled = ax / (1 << shift) if shift >= 0 else ax * (1 << (-shift))
    q_int, rem = divmod(scaled.numerator, scaled.denominator)
    twice = rem * 2
    if twice > scaled.denominator or (twice == scaled.denominator and (q_int & 1)):
        q_int += 1
    res = Fraction(q_int << shift, 1) if shift >= 0 else Fraction(q_int, 1 << (-shift))
    if res >= (1 << 128):
        return None
    return -res if neg else res


def f32(text):
    """xsd:float of a decimal lexical form: the nearest binary32, as an exact fraction."""
    rounded = round_binary32(Fraction(text))
    if rounded is None:
        raise ValueError("binary32 overflow")
    return rounded


def load(path, types):
    """The triples the two queries read, for the product types they name."""
    d = {"type": {t: set() for t in types}, "feature": {}, "offer_product": {}, "price": {},
         "review_for": {}, "reviewer": {}, "country": {}}
    want = {f"<{t}>": t for t in types}
    with open(path, encoding="utf-8") as f:
        for line in f:
            m = LINE.match(line.rstrip("\n"))
            if not m:
                continue
            s, p, o = m.group(1), m.group(2), m.group(3)
            if p == TYPE:
                if o in want:
                    d["type"][want[o]].add(s)
            elif p == FEATURE:
                d["feature"].setdefault(s, set()).add(o)
            elif p == PRODUCT:
                d["offer_product"][s] = o
            elif p == PRICE:
                d["price"][s] = f32(o[1:o.index('"', 1)])
            elif p == REVIEW_FOR:
                d["review_for"][s] = o
            elif p == REVIEWER:
                d["reviewer"][s] = o
            elif p == COUNTRY:
                d["country"][s] = o
    return d


class Mean:
    """The exact mean of float values and the bound of any float summation of them."""

    def __init__(self):
        self.total, self.mag, self.n = Fraction(0), Fraction(0), 0

    def add(self, x):
        self.total += x
        self.mag += abs(x)
        self.n += 1

    def value(self):
        return self.total / self.n

    def bound(self):
        # (n - 1) roundings of partial sums, one of the division by n
        return (self.n * EPS * self.mag) / self.n + EPS * abs(self.value())


def q4(d, ptype):
    products = d["type"][ptype]
    offers = {}
    for offer, product in d["offer_product"].items():
        if product in products and offer in d["price"]:
            offers.setdefault(product, []).append(d["price"][offer])
    features = set().union(*(d["feature"].get(p, set()) for p in products)) if products else set()
    rows = {}
    for feat in features:
        w, wo = Mean(), Mean()
        for product, prices in offers.items():
            has = feat in d["feature"].get(product, set())
            for x in prices:
                (w if has else wo).add(x)
        if w.n and wo.n:
            r = w.value() / wo.value()
            # relative bounds of numerator and denominator add, plus the rounding of the quotient
            rel = w.bound() / w.value() + wo.bound() / wo.value() + EPS
            rows[feat] = (r, r * rel)
    order = sorted(rows, key=lambda f: (-rows[f][0], f))
    return rows, order


def q5(d, ptype):
    products = d["type"][ptype]
    reviews = {}
    for review, product in d["review_for"].items():
        if product in products:
            country = d["country"].get(d["reviewer"].get(review))
            if country:
                reviews[(country, product)] = reviews.get((country, product), 0) + 1
    best = {}
    for (country, _), n in reviews.items():
        best[country] = max(best.get(country, 0), n)
    prices = {}
    for offer, product in d["offer_product"].items():
        if product in products and offer in d["price"]:
            prices.setdefault(product, Mean()).add(d["price"][offer])
    rows = {}
    for (country, product), n in reviews.items():
        if n == best[country] and product in prices:
            m = prices[product]
            rows[(country, product)] = (n, m.value(), m.bound())
    return rows


XSD = "http://www.w3.org/2001/XMLSchema#"
NUMERIC = {XSD + x for x in ("float", "double", "decimal")}
INTEGER_BOUNDS = {
    XSD + "integer": (None, None),
    XSD + "nonPositiveInteger": (None, 0),
    XSD + "negativeInteger": (None, -1),
    XSD + "nonNegativeInteger": (0, None),
    XSD + "positiveInteger": (1, None),
    XSD + "long": (-(1 << 63), (1 << 63) - 1),
    XSD + "int": (-(1 << 31), (1 << 31) - 1),
    XSD + "short": (-(1 << 15), (1 << 15) - 1),
    XSD + "byte": (-128, 127),
    XSD + "unsignedLong": (0, (1 << 64) - 1),
    XSD + "unsignedInt": (0, (1 << 32) - 1),
    XSD + "unsignedShort": (0, (1 << 16) - 1),
    XSD + "unsignedByte": (0, 255),
}
INTEGER_TYPES = set(INTEGER_BOUNDS)
XSD_DEC_RE = re.compile(r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)$")
XSD_FLOAT_RE = re.compile(r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE]([+-]?[0-9]+))?$")
XSD_INT_RE = re.compile(r"^[+-]?[0-9]+$")


def term(b):
    if not isinstance(b, dict):
        return None
    val = b.get("value")
    if not isinstance(val, str):
        return None
    return f"<{val}>" if b.get("type") == "uri" else val


def _uri_value(b):
    if not isinstance(b, dict) or b.get("type") != "uri" or not isinstance(b.get("value"), str):
        return None
    return b["value"]


def _fmt_num(frac):
    try:
        return repr(float(frac))
    except OverflowError:
        return f"{frac.numerator}/{frac.denominator}"


def parse_fraction(binding, var):
    cell = binding.get(var)
    if not isinstance(cell, dict):
        return None
    dt = cell.get("datatype")
    if cell.get("type") not in ("literal", "typed-literal") or not isinstance(dt, str) or dt not in NUMERIC:
        return None
    raw = cell.get("value")
    if not isinstance(raw, str) or len(raw) > 512:
        return None
    if dt == XSD + "decimal":
        if not XSD_DEC_RE.fullmatch(raw):
            return None
        try:
            return Fraction(raw)
        except (ValueError, TypeError, OverflowError, ZeroDivisionError):
            return None
    m = XSD_FLOAT_RE.fullmatch(raw)
    if not m:
        return None
    if m.group(1) is not None and abs(int(m.group(1))) > 308:
        return None
    try:
        if dt == XSD + "float":
            return round_binary32(Fraction(raw))
        f64 = float(raw)
        if not math.isfinite(f64):
            return None
        return Fraction(f64)
    except (ValueError, TypeError, OverflowError, ZeroDivisionError):
        return None


def parse_int_literal(binding, var):
    cell = binding.get(var)
    if not isinstance(cell, dict):
        return None
    dt = cell.get("datatype")
    if cell.get("type") not in ("literal", "typed-literal") or not isinstance(dt, str) or dt not in INTEGER_BOUNDS:
        return None
    raw = cell.get("value")
    if not isinstance(raw, str) or not XSD_INT_RE.fullmatch(raw):
        return None
    sign = raw[0] if raw[0] in "+-" else ""
    digits = (raw[1:] if sign else raw).lstrip("0") or "0"
    if len(digits) > 512:
        return None
    val = int(sign + digits)
    lo, hi = INTEGER_BOUNDS[dt]
    if (lo is not None and val < lo) or (hi is not None and val > hi):
        return None
    return val


def check_q4(rows, order, answer, limit=10):
    if not isinstance(answer, dict):
        return ["invalid SPARQL JSON results structure"]
    results = answer.get("results")
    bindings = results.get("bindings") if isinstance(results, dict) else None
    if not isinstance(bindings, list):
        return ["invalid SPARQL JSON results structure"]
    problems = []
    got = []
    for b in bindings:
        if not isinstance(b, dict):
            problems.append("non-object binding row")
            continue
        feat_uri = _uri_value(b.get("feature"))
        if feat_uri is None:
            problems.append("feature is not an IRI")
            continue
        feat = f"<{feat_uri}>"
        val = parse_fraction(b, "priceRatio")
        if val is None:
            problems.append(f"{feat}: priceRatio is not a valid finite numeric literal")
            continue
        got.append((feat, feat_uri, val))
    want = min(limit, len(order))
    if len(bindings) != want:
        problems.append(f"{len(bindings)} rows, expected {want}")
    feats = [f for f, _, _ in got]
    for f in sorted({f for f in feats if feats.count(f) > 1}, key=str):
        problems.append(f"{f} appears {feats.count(f)} times")
    for feat, _, val in got:
        if feat not in rows:
            problems.append(f"{feat} is not a feature with both averages")
            continue
        exact, bound = rows[feat]
        if abs(val - exact) > bound:
            problems.append(f"{feat}: {_fmt_num(val)} is {_fmt_num(abs(val - exact) / bound)} bounds from {_fmt_num(exact)}")
    for (_, uri_a, val_a), (_, uri_b, val_b) in zip(got, got[1:]):
        if val_a < val_b:
            problems.append(f"<{uri_a}> ({_fmt_num(val_a)}) precedes <{uri_b}> ({_fmt_num(val_b)}) out of DESC(?priceRatio) order")
        elif val_a == val_b and uri_a > uri_b:
            problems.append(f"tied priceRatio {_fmt_num(val_a)}: <{uri_a}> precedes <{uri_b}> out of ASC(?feature) order")
    # The returned features must be a top `limit` that some float summation can produce: every
    # feature left out must be able to rank below every feature returned, and the returned
    # order must be possible too.
    kept = [f for f in dict.fromkeys(feats) if f in rows]
    if kept:
        lowest = min(kept, key=lambda f: rows[f][0] + rows[f][1])
        floor = rows[lowest][0] + rows[lowest][1]
        for f in order:
            if f not in kept and rows[f][0] - rows[f][1] > floor:
                problems.append(f"{f} is left out, but it ranks above {lowest} by more than the rounding")
        for a, b in zip(kept, kept[1:]):
            if rows[a][0] + rows[a][1] < rows[b][0] - rows[b][1]:
                problems.append(f"{a} is ranked above {b} by more than the rounding allows")
    return problems


def check_q5(rows, answer):
    if not isinstance(answer, dict):
        return ["invalid SPARQL JSON results structure"]
    results = answer.get("results")
    bindings = results.get("bindings") if isinstance(results, dict) else None
    if not isinstance(bindings, list):
        return ["invalid SPARQL JSON results structure"]
    problems, seen, seq = [], {}, []
    for b in bindings:
        if not isinstance(b, dict):
            problems.append("non-object binding row")
            continue
        c_uri, p_uri = _uri_value(b.get("country")), _uri_value(b.get("product"))
        if c_uri is None or p_uri is None:
            problems.append("country or product is not an IRI")
            continue
        key = (f"<{c_uri}>", f"<{p_uri}>")
        seen[key] = seen.get(key, 0) + 1
        got_n = parse_int_literal(b, "nrOfReviews")
        if got_n is None:
            problems.append(f"{key}: nrOfReviews is not a valid integer literal")
        else:
            seq.append((-got_n, c_uri, p_uri, got_n))
        if key not in rows:
            problems.append(f"{key} is not a country's most reviewed product")
            continue
        n, exact, bound = rows[key]
        if got_n is not None and got_n != n:
            problems.append(f"{key}: {got_n} reviews, expected {n}")
        val = parse_fraction(b, "avgPrice")
        if val is None:
            problems.append(f"{key}: avgPrice is not a valid finite numeric literal")
            continue
        if abs(val - exact) > bound:
            problems.append(f"{key}: {_fmt_num(val)} is {_fmt_num(abs(val - exact) / bound)} bounds from {_fmt_num(exact)}")
    for a, b in zip(seq, seq[1:]):
        if a[:3] > b[:3]:
            problems.append(f"(<{a[1]}>, <{a[2]}>, {a[3]}) precedes (<{b[1]}>, <{b[2]}>, {b[3]}) out of ORDER BY DESC(?nrOfReviews) ?country ?product order")
    for key, k in seen.items():
        if k > 1:
            problems.append(f"{key} appears {k} times")
    for key in set(rows) - set(seen):
        problems.append(f"{key} is missing")
    return problems


def ptype_of(path):
    m = re.search(r"instances/(ProductType\d+)>", open(path).read())
    return "http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/instances/" + m.group(1)


def main():
    data, qdir, raw = sys.argv[1:4]
    out = sys.argv[sys.argv.index("--json") + 1] if "--json" in sys.argv else None
    import glob
    import os
    names = sorted(os.path.basename(p)[:-3] for p in glob.glob(f"{qdir}/bi-q[45]-*.rq"))
    if not names:
        sys.exit(f"no bi-q4-* or bi-q5-* queries in {qdir}")
    types = {n: ptype_of(f"{qdir}/{n}.rq") for n in names}
    d = load(data, set(types.values()))
    report = {}
    for n in names:
        if n.startswith("bi-q4"):
            rows, order = q4(d, types[n])
        else:
            rows = q5(d, types[n])
        for path in sorted(glob.glob(f"{raw}/{n}.*.json")):
            engine = os.path.basename(path)[len(n) + 1:-5]
            try:
                answer = json.load(open(path))
            except ValueError as e:
                report.setdefault(n, {})[engine] = {"status": "unreadable", "problems": [str(e)]}
                continue
            try:
                problems = check_q4(rows, order, answer) if n.startswith("bi-q4") else check_q5(rows, answer)
            except Exception as e:  # noqa: BLE001 - isolate malformed peers
                problems = [f"invalid SPARQL JSON result structure: {e}"]
            var = "priceRatio" if n.startswith("bi-q4") else "avgPrice"
            # SPARQL gives xsd:float for an average or a quotient of xsd:float values
            raw_bindings = answer.get("results", {}).get("bindings") if isinstance(answer, dict) and isinstance(answer.get("results"), dict) else None
            dts = sorted({b[var].get("datatype", "") for b in raw_bindings
                          if isinstance(b, dict) and isinstance(b.get(var), dict)
                          and isinstance(b[var].get("datatype", ""), str)}) if isinstance(raw_bindings, list) else []
            report.setdefault(n, {})[engine] = {"status": "ok" if not problems else "disagrees",
                                                "datatypes": dts, "problems": problems[:5]}
            print(f"{n} {engine}: {'ok' if not problems else '; '.join(problems[:3])}")
    if out:
        json.dump(report, open(out, "w"), indent=1)
    if not report:
        sys.exit(f"no raw answers to {', '.join(names)} in {raw}, so nothing was checked")
    sys.exit(1 if any(v["status"] != "ok" for r in report.values() for v in r.values()) else 0)


if __name__ == "__main__":
    main()
