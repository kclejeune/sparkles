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


def f32(text):
    """xsd:float of a decimal lexical form: the nearest binary32, as an exact fraction."""
    return Fraction(struct.unpack("<f", struct.pack("<f", float(text)))[0])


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


def term(b):
    if b is None:
        return None
    return f"<{b['value']}>" if b["type"] == "uri" else b["value"]


def parse_fraction(binding, var):
    cell = binding.get(var)
    if not isinstance(cell, dict) or "value" not in cell:
        return None
    try:
        return Fraction(cell["value"])
    except (ValueError, TypeError, ZeroDivisionError):
        return None


def check_q4(rows, order, answer, limit=10):
    bindings = (answer.get("results") or {}).get("bindings")
    if not isinstance(bindings, list):
        return ["invalid SPARQL JSON results structure"]
    problems = []
    got = []
    for b in bindings:
        if not isinstance(b, dict):
            problems.append("non-object binding row")
            continue
        feat = term(b.get("feature"))
        val = parse_fraction(b, "priceRatio")
        if val is None:
            problems.append(f"{feat}: priceRatio is not a finite number")
            continue
        got.append((feat, val))
    want = min(limit, len(order))
    if len(bindings) != want:
        problems.append(f"{len(bindings)} rows, expected {want}")
    feats = [f for f, _ in got]
    for f in sorted({f for f in feats if feats.count(f) > 1}, key=str):
        problems.append(f"{f} appears {feats.count(f)} times")
    for feat, val in got:
        if feat not in rows:
            problems.append(f"{feat} is not a feature with both averages")
            continue
        exact, bound = rows[feat]
        if abs(val - exact) > bound:
            problems.append(f"{feat}: {float(val)!r} is {float(abs(val - exact) / bound):.1f} bounds from {float(exact)!r}")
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
    bindings = (answer.get("results") or {}).get("bindings")
    if not isinstance(bindings, list):
        return ["invalid SPARQL JSON results structure"]
    problems, seen = [], {}
    for b in bindings:
        if not isinstance(b, dict):
            problems.append("non-object binding row")
            continue
        key = (term(b.get("country")), term(b.get("product")))
        seen[key] = seen.get(key, 0) + 1
        if key not in rows:
            problems.append(f"{key} is not a country's most reviewed product")
            continue
        n, exact, bound = rows[key]
        raw_n = (b.get("nrOfReviews") or {}).get("value") if isinstance(b.get("nrOfReviews"), dict) else None
        try:
            got_n = int(raw_n)
        except (ValueError, TypeError):
            problems.append(f"{key}: nrOfReviews {raw_n!r} is not an integer")
            got_n = None
        if got_n is not None and got_n != n:
            problems.append(f"{key}: {raw_n} reviews, expected {n}")
        val = parse_fraction(b, "avgPrice")
        if val is None:
            problems.append(f"{key}: avgPrice is not a finite number")
            continue
        if abs(val - exact) > bound:
            problems.append(f"{key}: {float(val)!r} is {float(abs(val - exact) / bound):.1f} bounds from {float(exact)!r}")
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
            problems = check_q4(rows, order, answer) if n.startswith("bi-q4") else check_q5(rows, answer)
            var = "priceRatio" if n.startswith("bi-q4") else "avgPrice"
            # SPARQL gives xsd:float for an average or a quotient of xsd:float values
            dts = sorted({b[var].get("datatype", "") for b in answer["results"]["bindings"] if var in b})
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
