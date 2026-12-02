#!/usr/bin/env python3
"""Recompute summary.tsv from raw samples.tsv and answers.tsv."""

import collections
import random
import statistics
import sys

samples = collections.defaultdict(list)
per = collections.defaultdict(lambda: collections.defaultdict(list))
per_round = collections.defaultdict(list)
with open(sys.argv[1], encoding="utf-8") as fh:
    for line in fh:
        r, arm, mode, q, e, p = line.rstrip("\n").split("\t")
        val = float(e)
        samples[(q, arm)].append(val)
        per[(q, arm)][int(p)].append(val)
        per_round[(q, arm, int(r))].append(val)

ans = collections.defaultdict(set)
with open(sys.argv[2], encoding="utf-8") as fh:
    for line in fh:
        r, arm, mode, q, h = line.rstrip("\n").split("\t")
        ans[q].add(h)

expected_ans = {
    "class-exists": "d03230387b6069c9",
    "class-fail": "d03230387b6069c9",
    "knows-exists": "1286be70b0a7141f",
    "knows-fail": "a5a0d8ea6b6add40",
    "knows-mixed": "6f206e00190d3f2d",
}


def spread(k):
    ms = [statistics.median(v) for v in per[k].values()]
    return (max(ms) - min(ms)) / statistics.median(ms)


def boot_ci(vals, draws=10000, seed=20261201):
    rng = random.Random(seed)
    n = len(vals)
    bs = sorted(statistics.median(rng.choices(vals, k=n)) for _ in range(draws))
    return bs[int(0.025 * draws)], bs[int(0.975 * draws)]


ma, mb = sys.argv[3], sys.argv[4]
print(
    f"query\t{ma}_ms\t{mb}_ms\t{mb}/{ma}\tround_min\tround_max\trounds\t"
    f"{ma}_spread\t{mb}_spread\tci95_lo\tci95_hi\tans_ok\tn_a\tn_b"
)
for q in sorted({q for q, _ in samples}):
    ea, st = samples[(q, "a")], samples[(q, "b")]
    me, ms = statistics.median(ea), statistics.median(st)
    ratios = []
    for r in range(1, 7):
        re_m = statistics.median(per_round[(q, "a", r)])
        rs_m = statistics.median(per_round[(q, "b", r)])
        ratios.append(rs_m / re_m)
    lo, hi = boot_ci(ratios)
    ok = ans[q] == {expected_ans[q]}
    rstr = ",".join(f"{x:.4f}" for x in ratios)
    sp_a = spread((q, "a"))
    sp_b = spread((q, "b"))
    print(
        f"{q}\t{me:.2f}\t{ms:.2f}\t{ms/me:.4f}\t{min(ratios):.4f}\t{max(ratios):.4f}\t"
        f"{rstr}\t{sp_a:.4f}\t{sp_b:.4f}\t{lo:.4f}\t{hi:.4f}\t{ok}\t{len(ea)}\t{len(st)}"
    )
