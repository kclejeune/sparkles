#!/usr/bin/env python3
"""Check BI q4/q5 float aggregates, q6 score intervals and q7 legal LIMIT ties from N-Triples.

For q4, q5 and q6 the verdict is binary32 summation-order equivalence, not identical RDF
datatypes. For q7 it accepts every result obtainable by choosing a legal tied inner LIMIT
boundary. Fingerprints only bind the independently computed verdict to a captured response.
"""
import argparse
from collections import Counter
from fractions import Fraction
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import re
import struct

V = b"<http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/"
TYPE = b"<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>"
PRODUCT, VENDOR, COUNTRY, PRODUCER, REVIEW_FOR = [V + x + b">" for x in
                                               [b"product", b"vendor", b"country", b"producer", b"reviewFor"]]
FEATURE, PRICE = V + b"productFeature>", V + b"price>"
REVIEWER = b"<http://purl.org/stuff/rev#reviewer>"
RATINGS = {V + f"rating{i}>".encode() for i in range(1, 5)}
EPS = Fraction(1, 2**24)
XSD = "http://www.w3.org/2001/XMLSchema#"
NUMERIC = {XSD + x for x in ["float", "double", "decimal"]}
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
BINARY32_OVERFLOW = Fraction((1 << 25) - 1) * Fraction(1 << 103)
POLICIES = {
    "q4": "binary32-price-ratio-equivalence",
    "q5": "binary32-avg-price-equivalence",
    "q6": "binary32-summation-equivalence",
    "q7": "legal-inner-limit-ties",
}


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
    if shift >= 0:
        res = Fraction(q_int << shift, 1)
    else:
        res = Fraction(q_int, 1 << (-shift))
    if res >= (1 << 128):
        return None
    return -res if neg else res


def binary32(value):
    if isinstance(value, Fraction):
        rounded = round_binary32(value)
    elif isinstance(value, str):
        rounded = round_binary32(Fraction(value))
    else:
        rounded = round_binary32(Fraction(value))
    if rounded is None:
        raise ValueError("binary32 overflow")
    return rounded


def parse_xsd_number(node, allowed_types=NUMERIC):
    """Parse a finite XSD numeric literal into the exact value represented by its declared datatype."""
    if not isinstance(node, dict):
        return None
    dt = node.get("datatype")
    if node.get("type") not in ("literal", "typed-literal") or not isinstance(dt, str) or dt not in allowed_types:
        return None
    raw = node.get("value")
    if not isinstance(raw, str) or len(raw) > 512:
        return None
    if dt == XSD + "decimal":
        if not XSD_DEC_RE.fullmatch(raw):
            return None
        try:
            return Fraction(raw)
        except (ValueError, OverflowError, ZeroDivisionError):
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
    except (ValueError, OverflowError, ZeroDivisionError):
        return None


def parse_xsd_int(node):
    """Parse an XSD integer literal strictly within its declared datatype's value-space bounds."""
    if not isinstance(node, dict):
        return None
    dt = node.get("datatype")
    if node.get("type") not in ("literal", "typed-literal") or not isinstance(dt, str) or dt not in INTEGER_BOUNDS:
        return None
    raw = node.get("value")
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


def _fmt_num(frac):
    try:
        return repr(float(frac))
    except OverflowError:
        return f"{frac.numerator}/{frac.denominator}"


QUERY_SHAPES = {
    "q4": "c59c026335a93f1cd374d8cddf358129f83749e7a70d579f4ea8e12b069762a2",
    "q5": "0b5b4eeaf4a33269dfc5f5461f716fcde6ef3528fdc41e3c8ff4fce47d7ce03b",
    "q6": "dee37c70a04db0ee67037598b4a6fa8c1079dbe5e51037dc2d782734829533a3",
    "q7": "6e701fed317bc140f8c632eead7a9795809bbc3f79d34960843d92abf3c81cd7",
}
PROD_TYPE_PAT = r"<http://www4\.wiwiss\.fu-berlin\.de/bizer/bsbm/v01/instances/ProductType\d+>"
PRODUCER_PAT = r"<http://www4\.wiwiss\.fu-berlin\.de/bizer/bsbm/v01/instances/dataFromProducer\d+/Producer\d+>"
COUNTRY_PAT = r"<http://downlode\.org/rdf/iso-3166/countries#[^>]+>"
LIMIT_PAT = r"(?i)\bLIMIT\s+(\d+)"
PARAM_PLACEHOLDER_PAT = re.compile(r"<PARAM(?::[A-Z_]+)?>")
EXPECTED_PARAM_COUNTS = {
    "q4": (3, 0, 0, 1),
    "q5": (3, 0, 0, 0),
    "q6": (0, 2, 0, 0),
    "q7": (1, 0, 1, 1),
}


def query_shape(text):
    # Pin the generated template, allowing only its documented parameters to vary in their own slots.
    text = re.sub(PRODUCER_PAT, "<PARAM:PRODUCER>", text)
    text = re.sub(PROD_TYPE_PAT, "<PARAM:PRODUCT_TYPE>", text)
    text = re.sub(COUNTRY_PAT, "<PARAM:COUNTRY>", text)
    text = re.sub(r"(?i)\bLIMIT\s+\d+", "limit PARAM", text)
    return hashlib.sha256(" ".join(text.split()).encode()).hexdigest()


def parameters(text, kind, *, check_shape=True):
    if check_shape:
        if PARAM_PLACEHOLDER_PAT.search(text) or re.search(r"(?i)\blimit\s+PARAM\b", text):
            raise ValueError(f"unsupported BI {kind} query shape")
        pt = re.findall(PROD_TYPE_PAT, text)
        pr = re.findall(PRODUCER_PAT, text)
        co = re.findall(COUNTRY_PAT, text)
        li = re.findall(LIMIT_PAT, text)
        exp_pt, exp_pr, exp_co, exp_li = EXPECTED_PARAM_COUNTS[kind]
        if (len(pt) != exp_pt or len(pr) != exp_pr or len(co) != exp_co or len(li) != exp_li
                or (exp_pt and len(set(pt)) != 1)
                or (exp_pr and len(set(pr)) != 1)
                or (exp_co and len(set(co)) != 1)
                or (exp_li and len(set(li)) != 1)):
            raise ValueError(f"unsupported BI {kind} query shape")
        if kind in QUERY_SHAPES and query_shape(text) != QUERY_SHAPES[kind]:
            raise ValueError(f"unsupported BI {kind} query shape")
    def one(pattern):
        values = set(re.findall(pattern, text))
        if len(values) != 1:
            raise ValueError(f"expected one {pattern!r}, found {len(values)}")
        return values.pop()
    if kind == "q4":
        lim = re.findall(LIMIT_PAT, text)
        return {"type": one(PROD_TYPE_PAT).encode(),
                "limit": int(lim[-1]) if lim else 10}
    if kind == "q5":
        return {"type": one(PROD_TYPE_PAT).encode()}
    if kind == "q6":
        return {"producer": one(PRODUCER_PAT).encode()}
    return {"type": one(PROD_TYPE_PAT).encode(),
            "country": one(COUNTRY_PAT).encode(),
            "limit": int(one(LIMIT_PAT))}


def triples(path, digest=None):
    with open(path, "rb") as source:
        for line in source:
            if digest is not None:
                digest.update(line)
            if not line.strip() or line.startswith(b"#"):
                continue
            if not line.rstrip().endswith(b" ."):
                raise ValueError("expected one N-Triples statement per line")
            yield line.rstrip().removesuffix(b" .").split(b" ", 2)


def _literal_value(literal):
    match = re.fullmatch(rb'"([^"\\]*)"(?:\^\^<[^>]+>)?', literal)
    if not match:
        raise ValueError("unsupported BSBM numeric literal")
    return match[1].decode()


def inputs(path, specs):
    """Streaming passes over N-Triples, retaining only records needed for selected BI queries."""
    producers = {p["producer"] for k, p in specs.values() if k == "q6"}
    q7_classes = {p["type"] for k, p in specs.values() if k == "q7"}
    q4_classes = {p["type"] for k, p in specs.values() if k == "q4"}
    q5_classes = {p["type"] for k, p in specs.values() if k == "q5"}
    q45_classes = q4_classes | q5_classes
    classes = q7_classes | q45_classes
    countries = {p["country"] for k, p in specs.values() if k == "q7"}
    products = {p: set() for p in producers}
    members = {t: set() for t in classes}
    vendors = {c: set() for c in countries}
    offers = {}
    digest = hashlib.sha256()
    for s, p, o in triples(path, digest):
        if p == TYPE and o in members:
            members[o].add(s)
        elif p == PRODUCER and o in products:
            products[o].add(s)
        elif p == COUNTRY and o in vendors:
            vendors[o].add(s)
        elif p == PRODUCT and q7_classes:
            previous = offers.setdefault(s, o)
            if previous != o:
                raise ValueError("BSBM offer has more than one product")
    product_producers = {}
    for producer, items in products.items():
        for product in items:
            product_producers.setdefault(product, set()).add(producer)
    q4_products = set().union(*(members[t] for t in q4_classes)) if q4_classes else set()
    q5_products = set().union(*(members[t] for t in q5_classes)) if q5_classes else set()
    q45_products = q4_products | q5_products
    reviews, q5_reviews = {}, {}
    excluded = {c: set() for c in countries}
    q4_features, q45_offer_product = {}, {}
    if product_producers or countries or q45_products:
        for s, p, o in triples(path):
            if p == REVIEW_FOR:
                if o in product_producers:
                    reviews.setdefault(s, set()).add(o)
                if o in q5_products:
                    q5_reviews.setdefault(s, set()).add(o)
            elif p == VENDOR and s in offers:
                for country, values in vendors.items():
                    if o in values:
                        excluded[country].add(offers[s])
            elif p == FEATURE and s in q4_products:
                q4_features.setdefault(s, set()).add(o)
            elif p == PRODUCT and o in q45_products:
                q45_offer_product[s] = o
    scores, reviewers, q45_prices = {}, {}, {}
    if producers or q45_offer_product or q5_reviews:
        for s, p, o in triples(path):
            if s in reviews and p in RATINGS:
                scores.setdefault(s, set()).add((p, o))
            elif p == REVIEWER and (s in reviews or s in q5_reviews):
                reviewers.setdefault(s, set()).add(o)
            elif p == PRICE and s in q45_offer_product:
                q45_prices[s] = binary32(_literal_value(o))
    reviewer_countries = {}
    if q5_reviews:
        q5_people = set().union(*(reviewers.get(r, set()) for r in q5_reviews)) if q5_reviews else set()
        if q5_people:
            for s, p, o in triples(path):
                if p == COUNTRY and s in q5_people:
                    reviewer_countries.setdefault(s, set()).add(o)
    return {"source_sha256": digest.hexdigest(), "members": members,
            "counts": Counter(offers.values()), "excluded": excluded,
            "products": product_producers, "reviews": reviews,
            "scores": scores, "reviewers": reviewers,
            "q4_features": q4_features, "q45_offer_product": q45_offer_product,
            "q45_prices": q45_prices, "q5_reviews": q5_reviews,
            "reviewer_countries": reviewer_countries}


class Mean:
    def __init__(self):
        self.total, self.mag, self.n = Fraction(0), Fraction(0), 0
        self.integral = True

    def add(self, value):
        self.total += value
        self.mag += abs(value)
        self.n += 1
        self.integral &= value.denominator == 1

    def interval(self):
        value = self.total / self.n
        # The usual forward bound for recursive binary32 summation, plus division.
        rounds = (self.n - 1) * EPS
        if rounds >= 1:
            raise ValueError("too many scores for the binary32 summation bound")
        error = rounds / (1 - rounds) * self.mag / self.n
        # Integer ratings whose partial sums fit binary32 have no sum rounding.
        if self.integral and self.mag <= 2**24 and self.n <= 2**24:
            error = Fraction(0)
        error += EPS * (abs(value) + error)
        return value - error, value + error


    def value(self):
        return self.total / self.n

    def bound(self):
        lo, hi = self.interval()
        return max((hi - lo) / 2, EPS * self.mag + EPS * abs(self.value()))


def q4_rows(data, ptype, limit=10):
    products = data["members"][ptype]
    offers = {}
    for offer, product in data["q45_offer_product"].items():
        if product in products and offer in data["q45_prices"]:
            offers.setdefault(product, []).append(data["q45_prices"][offer])
    features = set().union(*(data["q4_features"].get(p, set()) for p in products)) if products else set()
    rows = {}
    for feat in features:
        w, wo = Mean(), Mean()
        for product, prices in offers.items():
            has = feat in data["q4_features"].get(product, set())
            for x in prices:
                (w if has else wo).add(x)
        if w.n and wo.n and wo.value() != 0:
            r = w.value() / wo.value()
            rel = (w.bound() / abs(w.value()) if w.value() != 0 else Fraction(0)) + wo.bound() / abs(wo.value()) + EPS
            rows[feat] = (r, abs(r) * rel)
    order = sorted(rows, key=lambda f: (-rows[f][0], f))
    return rows, order, limit


def check_q4(expected, answer):
    rows, order, limit = expected
    problems = []
    if sorted(answer.get("head", {}).get("vars", [])) != ["feature", "priceRatio"]:
        problems.append("unexpected projected variables")
    bindings = answer["results"]["bindings"]
    got = []
    for b in bindings:
        feat_node, ratio_node = b.get("feature", {}), b.get("priceRatio", {})
        if not isinstance(feat_node, dict) or feat_node.get("type") != "uri" or not isinstance(feat_node.get("value"), str):
            problems.append("feature is not an IRI")
            continue
        feat_uri = feat_node["value"]
        feat = ("<" + feat_uri + ">").encode()
        val = parse_xsd_number(ratio_node)
        if val is None:
            problems.append("priceRatio is not a valid finite numeric float, double or decimal literal")
            continue
        got.append((feat, feat_uri, val))
    want = min(limit, len(order))
    if len(bindings) != want:
        problems.append(f"{len(bindings)} rows, expected {want}")
    feats = [f for f, _, _ in got]
    for f in sorted({f for f in feats if feats.count(f) > 1}):
        problems.append(f"{f.decode()} appears {feats.count(f)} times")
    for feat, _, val in got:
        if feat not in rows:
            problems.append(f"{feat.decode()} is not a feature with both averages")
            continue
        exact, bound = rows[feat]
        if abs(val - exact) > bound:
            problems.append(f"{feat.decode()}: {_fmt_num(val)} is outside binary32 summation bounds around {_fmt_num(exact)}")
    # Enforce exact returned order: DESC(?priceRatio), ASC(?feature) on returned values.
    for (_, uri_a, val_a), (_, uri_b, val_b) in zip(got, got[1:]):
        if val_a < val_b:
            problems.append(f"<{uri_a}> ({_fmt_num(val_a)}) precedes <{uri_b}> ({_fmt_num(val_b)}) out of DESC(?priceRatio) order")
        elif val_a == val_b and uri_a > uri_b:
            problems.append(f"tied priceRatio {_fmt_num(val_a)}: <{uri_a}> precedes <{uri_b}> out of ASC(?feature) order")
    # Retain interval comparisons for top-limit candidate eligibility at the LIMIT boundary.
    kept = [f for f in dict.fromkeys(feats) if f in rows]
    if kept:
        lowest = min(kept, key=lambda f: rows[f][0] + rows[f][1])
        floor = rows[lowest][0] + rows[lowest][1]
        for f in order:
            if f not in kept and rows[f][0] - rows[f][1] > floor:
                problems.append(f"{f.decode()} is left out, but it ranks above {lowest.decode()} by more than rounding")
        for a, b in zip(kept, kept[1:]):
            if rows[a][0] + rows[a][1] < rows[b][0] - rows[b][1]:
                problems.append(f"{a.decode()} is ranked above {b.decode()} by more than rounding allows")
    return problems


def q5_rows(data, ptype):
    products = data["members"][ptype]
    reviews = {}
    for review, reviewed in data["q5_reviews"].items():
        for product in reviewed:
            if product not in products:
                continue
            for person in data["reviewers"].get(review, set()):
                for country in data["reviewer_countries"].get(person, set()):
                    reviews[(country, product)] = reviews.get((country, product), 0) + 1
    best = {}
    for (country, _), n in reviews.items():
        best[country] = max(best.get(country, 0), n)
    prices = {}
    for offer, product in data["q45_offer_product"].items():
        if product in products and offer in data["q45_prices"]:
            prices.setdefault(product, Mean()).add(data["q45_prices"][offer])
    rows = {}
    for (country, product), n in reviews.items():
        if n == best[country] and product in prices:
            m = prices[product]
            rows[(country, product)] = (n, m.value(), m.bound())
    return rows


def check_q5(expected, answer):
    problems, seen, seq = [], {}, []
    if sorted(answer.get("head", {}).get("vars", [])) != ["avgPrice", "country", "nrOfReviews", "product"]:
        problems.append("unexpected projected variables")
    for b in answer["results"]["bindings"]:
        c_node, p_node = b.get("country", {}), b.get("product", {})
        if (not isinstance(c_node, dict) or c_node.get("type") != "uri" or not isinstance(c_node.get("value"), str)
                or not isinstance(p_node, dict) or p_node.get("type") != "uri" or not isinstance(p_node.get("value"), str)):
            problems.append("country or product is not an IRI")
            continue
        c_uri, p_uri = c_node["value"], p_node["value"]
        key = (("<" + c_uri + ">").encode(), ("<" + p_uri + ">").encode())
        seen[key] = seen.get(key, 0) + 1
        got_n = parse_xsd_int(b.get("nrOfReviews"))
        if got_n is None:
            problems.append("nrOfReviews is not a valid XSD integer literal")
        else:
            seq.append((-got_n, c_uri, p_uri, got_n))
        if key not in expected:
            problems.append(f"{key[0].decode()}/{key[1].decode()} is not a country's most reviewed product")
            continue
        n, exact, bound = expected[key]
        if got_n is not None and got_n != n:
            problems.append(f"{key[0].decode()}/{key[1].decode()}: {got_n} reviews, expected {n}")
        val = parse_xsd_number(b.get("avgPrice"))
        if val is None:
            problems.append("avgPrice is not a valid finite numeric float, double or decimal literal")
            continue
        if abs(val - exact) > bound:
            problems.append(f"{key[0].decode()}/{key[1].decode()}: {_fmt_num(val)} is outside binary32 summation bounds around {_fmt_num(exact)}")
    for a, b in zip(seq, seq[1:]):
        if a[:3] > b[:3]:
            problems.append(f"(<{a[1]}>, <{a[2]}>, {a[3]}) precedes (<{b[1]}>, <{b[2]}>, {b[3]}) out of ORDER BY DESC(?nrOfReviews) ?country ?product order")
    for key, k in seen.items():
        if k > 1:
            problems.append(f"{key[0].decode()}/{key[1].decode()} appears {k} times")
    for key in set(expected) - set(seen):
        problems.append(f"{key[0].decode()}/{key[1].decode()} is missing")
    return problems


def q6_rows(data, producer, proof=None):
    overall = Mean()
    people = {}
    for review, products in data["reviews"].items():
        copies = sum(producer in data["products"][product] for product in products)
        if not copies:
            continue
        for _, literal in data["scores"].get(review, set()):
            match = re.fullmatch(rb'"([^"\\]*)"(?:\^\^<[^>]+>)?', literal)
            if not match:
                raise ValueError("unsupported BSBM rating literal")
            score = binary32(match[1].decode())
            for _ in range(copies):
                overall.add(score)
                for person in data["reviewers"].get(review, set()):
                    people.setdefault(person, Mean()).add(score)
    if not overall.n:
        return {}, set()
    lo, hi = overall.interval()
    threshold = (lo * Fraction(3, 2), hi * Fraction(3, 2))
    threshold = (threshold[0] - EPS * abs(threshold[0]), threshold[1] + EPS * abs(threshold[1]))
    rows, mandatory = {}, set()
    if proof is not None:
        proof.update({"producer": producer.decode(), "overall_sum": str(overall.total),
                      "overall_count": overall.n, "overall_mean": str(overall.total / overall.n),
                      "having_threshold_interval": [str(x) for x in threshold], "reviewers": {}})
    for person, mean in people.items():
        low, high = mean.interval()
        if high > threshold[0]:
            rows[person] = (low, high)
        if low > threshold[1]:
            mandatory.add(person)
        if proof is not None:
            proof["reviewers"][person.decode()] = {"sum": str(mean.total), "count": mean.n,
                "exact_mean": str(mean.total / mean.n), "interval": [str(low), str(high)],
                "qualification": "mandatory" if person in mandatory else "possible" if person in rows else "excluded"}
    return rows, mandatory


def check_q6(expected, answer):
    rows, mandatory = expected
    seen, problems = set(), []
    if sorted(answer.get("head", {}).get("vars", [])) != ["reviewer", "reviewerAvgScore"]:
        problems.append("unexpected projected variables")
    for binding in answer["results"]["bindings"]:
        person, score = binding.get("reviewer", {}), binding.get("reviewerAvgScore", {})
        key = ("<" + person.get("value", "") + ">").encode()
        if person.get("type") != "uri" or key not in rows:
            problems.append("unexpected reviewer or impossible HAVING result")
            continue
        if key in seen:
            problems.append("repeated reviewer")
        seen.add(key)
        if score.get("type") not in ("literal", "typed-literal") or score.get("datatype") not in NUMERIC:
            problems.append("score is not a numeric float, double or decimal")
            continue
        value = parse_xsd_number(score)
        if value is None:
            problems.append("score is not a finite number")
            continue
        low, high = rows[key]
        if not low <= value <= high:
            problems.append("score is outside the data-derived float summation interval")
    if mandatory - seen:
        problems.append("missing reviewer whose HAVING condition always holds")
    return problems


def q7_rows(data, spec):
    counts = data["counts"]
    eligible = {p for p in data["members"][spec["type"]] if counts[p]}
    if spec["limit"] == 0:
        above, boundary, slots, cutoff = set(), set(), 0, None
    elif len(eligible) <= spec["limit"]:
        above, boundary, slots, cutoff = eligible, set(), 0, None
    else:
        cutoff = sorted((counts[p] for p in eligible), reverse=True)[spec["limit"] - 1]
        above = {p for p in eligible if counts[p] > cutoff}
        boundary = {p for p in eligible if counts[p] == cutoff}
        slots = spec["limit"] - len(above)
    hidden = data["excluded"][spec["country"]]
    mandatory, possible = above - hidden, boundary - hidden
    low, high = max(0, slots - len(boundary & hidden)), min(slots, len(possible))
    return {"mandatory": mandatory, "boundary": possible, "low": low, "high": high,
            "cutoff_offer_count": cutoff, "above_cutoff": len(above), "boundary_products": len(boundary),
            "boundary_slots": slots, "hidden_boundary": len(boundary & hidden)}


def check_q7(expected, answer):
    bindings = answer["results"]["bindings"]
    products = set()
    problems = []
    if answer.get("head", {}).get("vars", []) != ["product"]:
        problems.append("unexpected projected variables")
    for row in bindings:
        product = row.get("product", {})
        if product.get("type") != "uri":
            problems.append("product is not an IRI")
        products.add(("<" + product.get("value", "") + ">").encode())
    if len(products) != len(bindings):
        problems.append("repeated product")
    if expected["mandatory"] - products:
        problems.append("omitted mandatory above-cutoff product")
    if products - (expected["mandatory"] | expected["boundary"]):
        problems.append("ineligible, below-cutoff or excluded-country product")
    if not expected["low"] <= len(products & expected["boundary"]) <= expected["high"]:
        problems.append("no legal cutoff selection produces this answer")
    return problems


def query_kind(stem):
    for kind in ("q4", "q5", "q6", "q7"):
        if stem.startswith(f"bi-{kind}-"):
            return kind
    raise ValueError(f"unsupported BI oracle query {stem!r}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data")
    parser.add_argument("queries")
    parser.add_argument("raw")
    parser.add_argument("--json", required=True)
    parser.add_argument("--names", nargs="*")
    parser.add_argument("--engines", nargs="*")
    args = parser.parse_args()
    paths = sorted(Path(args.queries).glob("bi-q[4567]-*.rq"))
    if args.names is not None:
        paths = [p for p in paths if p.stem in args.names]
    specs = {p.stem: (query_kind(p.stem), parameters(p.read_text(), query_kind(p.stem))) for p in paths}
    if not specs:
        Path(args.json).write_text(json.dumps({"version": 1, "queries": {}}) + "\n")
        return
    data = inputs(args.data, specs)
    module = importlib.util.spec_from_file_location("fingerprints", Path(__file__).parents[1] / "bench-answers.py")
    fingerprints = importlib.util.module_from_spec(module)
    module.loader.exec_module(fingerprints)
    report = {"version": 1, "source_sha256": data["source_sha256"], "queries": {}, "expected": {}}
    for path in paths:
        name, text = path.stem, path.read_text()
        kind, spec = specs[name]
        proof = {}
        if kind == "q4":
            expected = q4_rows(data, spec["type"], spec["limit"])
            rows, order, limit = expected
            report["expected"][name] = {
                "product_type": spec["type"].decode(),
                "limit": limit,
                "eligible_features": len(rows),
                "top_features": [f.decode() for f in order[:limit]],
            }
        elif kind == "q5":
            expected = q5_rows(data, spec["type"])
            report["expected"][name] = {
                "product_type": spec["type"].decode(),
                "rows": len(expected),
            }
        elif kind == "q6":
            expected = q6_rows(data, spec["producer"], proof)
            report["expected"][name] = proof
        else:
            expected = q7_rows(data, spec)
            report["expected"][name] = {
                **{k: v for k, v in expected.items() if k not in ("mandatory", "boundary")},
                "mandatory": sorted(p.decode() for p in expected["mandatory"]),
                "boundary": sorted(p.decode() for p in expected["boundary"]),
                "excluded_country": spec["country"].decode(),
            }
        engines = {}
        for raw in sorted(Path(args.raw).glob(name + ".*.json")):
            engine = raw.name[len(name) + 1:-5]
            if args.engines is not None and engine not in args.engines:
                continue
            raw_digest = None
            try:
                body = raw.read_bytes()
                raw_digest = hashlib.sha256(body).hexdigest()
                answer = json.loads(body)
                fingerprint = fingerprints.select_record(text, answer, False)
            except Exception:  # Match bench-answers, including numeric fingerprint failures.
                # Use the same parse boundary as bench-answers. Such a capture has
                # no fingerprint there, so it cannot acquire an acceptance verdict.
                engines[engine] = {"status": "capture-error", "problems": ["unreadable or invalid SPARQL JSON"],
                    "query_sha256": hashlib.sha256(path.read_bytes()).hexdigest(), "raw_sha256": raw_digest}
                continue
            try:
                if (not isinstance(answer.get("head"), dict)
                        or not isinstance(answer["head"].get("vars"), list)
                        or not all(isinstance(v, str) for v in answer["head"]["vars"])
                        or not isinstance(answer.get("results"), dict)
                        or not isinstance(answer["results"].get("bindings"), list)
                        or any(not isinstance(row, dict) or any(not isinstance(v, dict) for v in row.values())
                               for row in answer["results"]["bindings"])):
                    raise ValueError("invalid SPARQL JSON result structure")
                if kind == "q4":
                    problems = check_q4(expected, answer)
                elif kind == "q5":
                    problems = check_q5(expected, answer)
                elif kind == "q6":
                    problems = check_q6(expected, answer)
                else:
                    problems = check_q7(expected, answer)
            except (ValueError, TypeError, KeyError, AttributeError):
                # A fingerprintable response still must have the expected SELECT
                # shape. Bind its failed verdict so recording and valid peers proceed.
                problems = ["invalid SPARQL JSON result structure"]
            engines[engine] = {"status": "ok" if not problems else "disagrees", "problems": problems,
                "policy": POLICIES[kind],
                "query_sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                "raw_sha256": raw_digest,
                "fingerprint": fingerprint}
            if kind in ("q4", "q5", "q6") and not problems:
                var = {"q4": "priceRatio", "q5": "avgPrice", "q6": "reviewerAvgScore"}[kind]
                engines[engine]["datatypes"] = sorted({b.get(var, {}).get("datatype", "")
                    for b in answer["results"]["bindings"]
                    if isinstance(b.get(var, {}).get("datatype", ""), str)})
        report["queries"][name] = engines
    Path(args.json).write_text(json.dumps(report, indent=1) + "\n")


if __name__ == "__main__":
    main()
