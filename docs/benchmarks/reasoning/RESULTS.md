---
description: Published LUBM query and closure materialization results for Sparkles.
---

# LUBM and reasoning results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup and answer checks](../reference/README.md)

## Comparison summary

Over the 24.3M triples of the OWL 2 RL closure, which Sparkles materializes in 17.8 s,
paired `q2` means are 26.8 ms for Sparkles and 60.6 ms for QLever. The query guard
preserves all fourteen answers.

## LUBM and reasoning

### LUBM(100)

LUBM's generator, UBA 1.7, made 13,876,262 triples for 100 universities. Sparkles'
reasoner materialized the OWL 2 RL closure, 10,907,029 derived triples, in 17.8 s at a
peak RSS of 3,967 MiB, and every engine then loaded and queried the closure of 24,312,703
triples, so no query needs reasoning at query time. All 14 queries returned the same
answers on all five engines. Times are mean ± σ in ms. The paired Sparkles and QLever
`q2` cells combine sixty samples across both engine orders, with ten warm-ups before
each thirty-request process. The other cells use ten runs after two warm-ups.
`mise run bench:lubm 100` reproduces the run.

| query | sparkles (ms) | jena-fuseki (ms) | qlever (ms) | fluree (ms) | oxigraph (ms) |
|---|---:|---:|---:|---:|---:|
| q1 | **3.5 ± 0.1** | 7.5 ± 0.8 | 7.0 ± 0.7 | 3.6 ± 0.2 | 959.2 ± 7.0 |
| q2 | **26.8 ± 3.5** | 1274.3 ± 27.3 | 60.6 ± 6.9 | 2856.2 ± 25.9 | 4295.6 ± 19.5 |
| q3 | **3.4 ± 0.1** | 6.9 ± 0.5 | 8.4 ± 1.0 | 3.7 ± 0.2 | 2388.5 ± 28.5 |
| q4 | **3.6 ± 0.1** | 7.4 ± 0.3 | 11.7 ± 1.3 | 4.0 ± 0.1 | 286.4 ± 20.1 |
| q5 | **3.7 ± 0.2** | 8.5 ± 0.5 | 7.5 ± 0.5 | 6.8 ± 0.2 | 3166.5 ± 17.2 |
| q6 | **72.7 ± 0.7** | 944.7 ± 56.6 | 647.1 ± 4.0 | 407.6 ± 9.7 | 1701.9 ± 11.3 |
| q7 | **3.7 ± 0.1** | 6.6 ± 0.4 | 11.9 ± 0.7 | 3.9 ± 0.1 | 4.8 ± 0.2 |
| q8 | **10.3 ± 0.2** | 67.9 ± 18.3 | 153.5 ± 7.2 | 33.3 ± 1.1 | 9527.7 ± 33.4 |
| q9 | **67.0 ± 5.0** | 4446.1 ± 82.9 | 221.6 ± 9.2 | 7273.9 ± 50.2 | 17660.2 ± 29.5 |
| q10 | **3.5 ± 0.1** | 6.0 ± 0.6 | 6.7 ± 0.2 | 4.3 ± 1.4 | 2975.5 ± 14.7 |
| q11 | **3.8 ± 0.1** | 7.4 ± 0.5 | 5.5 ± 0.3 | 4.6 ± 0.2 | 147.4 ± 6.2 |
| q12 | **3.7 ± 0.1** | 7.9 ± 0.4 | 7.8 ± 0.5 | 5.9 ± 0.2 | 30.5 ± 1.9 |
| q13 | **4.1 ± 0.2** | 8.4 ± 0.5 | 11.3 ± 0.6 | 5.9 ± 0.2 | 7.1 ± 1.2 |
| q14 | **58.1 ± 0.8** | 561.3 ± 64.9 | 494.5 ± 4.8 | 328.6 ± 12.2 | 1370.7 ± 29.2 |

*The Sparkles and QLever `q2` cells come from the secondary-probe run, and the remaining
cells and materialization costs come from the LUBM(100) suite run; both records use a
closure with the same SHA-256. See [Run environment](#run-environment) for revisions and
records.*

The secondary-key probe avoids enumerating incompatible students within each
university's range. Sparkles beats QLever in both peer orders. All fourteen
guarded answers match the published QLever fingerprints.

In the recorded cold runs, the median of 3 restarts with the engine's files
evicted, Sparkles is fastest on all 14 queries and answers 0.09 s after a restart.

Sparkles loads the closure in 7.57 s, against 18.96 s for QLever, 20.03 s for Fluree,
48.23 s for Oxigraph and 60.38 s for TDB2, into the smallest index, 236 MiB. Its load
peaks at 5,158 MiB, the highest after TDB2's 6,299 MiB, against QLever's 1,778 MiB. The
RDFS closure derives 5,527,675 triples in 11.3 to 12.7 s.

### Materialization at scale

These runs materialize closures that forge's 16 GiB cannot hold, so they ran on a
Namespace instance with 16 vCPUs and 32 GiB, each materialization alone in a cgroup of
28 GiB without swap, with `--max-inferred 0` and 16 Rayon threads. They are development
numbers, not forge numbers.

| Run | Time | Peak RSS | Derived triples |
|---|---:|---:|---:|
| LUBM(100), `rdfs` | 8.6 s | 3,125 MiB | |
| LUBM(1000), `rdfs`, 138,278,680 input triples | 90.9 s | 15,187 MiB | 55,069,413 |

*Measured on a Namespace instance (see [Run environment](#run-environment)).*

[The materialization study](../../specs/F16-materialization-at-scale.md#outcome) describes the method.

### OWL2Bench

Closure operators evaluate transitive and equivalence rules
([closure operator design](../../specs/F23-reasoner-core/SPEC.md#closure-operators)).
Each `sparkles infer --full --max-inferred 0` run materialized a fresh store loaded
from the same N-Triples on forge with 20 threads, alone and in a cgroup of 14 GiB without
swap. Times include writing the inferred graph. The ranges cover three interleaved rounds,
and a run that failed was not repeated.

| Run | Operators | Operators, peak RSS | Derived triples |
|---|---:|---:|---:|
| OWL2Bench, 1 university, `owl-rl` | 1.31 to 1.39 s | 675 to 709 MiB | 1,400,688 |
| OWL2Bench, 2 universities, `owl-rl` | 5.01 to 5.34 s | 1,296 to 1,396 MiB | 4,915,635 |
| OWL2Bench, 5 universities, `owl-rl` | 43.8 to 44.9 s | 9.0 to 9.5 GiB | 52,966,139 |
| OWL2Bench, 10 universities, `owl-rl` | killed at 14 GiB after 15 s | | |
| LUBM(100), `owl-rl` | 15.5 to 15.6 s | 4,158 to 4,184 MiB | 10,907,379 |
| LUBM(100), `rdfs` | 11.8 to 12.1 s | 3,083 to 3,120 MiB | |

*Measured on Forge; revisions and full run record appear in
[Run environment](#run-environment).*

On the five-university dataset, the join-based run exhausted the same
14 GiB allowance after 13 minutes and 38 seconds.

With and without operators, `examples/lubm.rs` returned identical order-free
digests on one build. The OWL 2 RL rules from the Profiles tables account
for 720 facts per OWL2Bench run and 350 on LUBM(100). OWL2Bench(10) also
exhausted a 28 GiB limit on Wally, a 32 GiB development host.

### Query-time closure operators on OWL2Bench

Derivation on demand closes the adorned copies of transitive rules with closure operators
([closure operator design](../../specs/F23-reasoner-core/SPEC.md#closure-operators)). On Forge, the benchmark
host, each query ran `sparkles query --reasoning demand --profile owl-rl --max-derived 0`
on an unmaterialized OWL2Bench(1) store. Figures are medians of three rounds.
GNU time measured peak RSS. Each round returned the same rows.

| Query | Operators | Operators, peak RSS | Rows |
|---|---:|---:|---:|
| q2 | 8.33 s | 1,222 MiB | 7,422 |
| q7 | 8.39 s | 1,226 MiB | 1,685 |
| q12 | 8.50 s | 1,203 MiB | 2,495 |
| q19 | 8.53 s | 1,236 MiB | 859 |

### Sampled rule-body planning

The planner orders rule bodies from sampled bindings. On Atlas, one build of
`examples/lubm.rs` ran each workload with the greedy orders and with the sampled orders in
interleaved rounds, with one thread pinned to one core or 20 threads. The rules' time is
the time of `infer`, which derives the closure in memory, and the materialization's is
that of `materialize` on a fresh copy of the database.

| Workload | Threads | Greedy orders | Sampled orders | Pairs |
|---|---|---|---|---|
| OWL2Bench(5), rules | 1 | 51.6 to 51.8 s | 29.9 s | 3 |
| OWL2Bench(5), rules | 20 | 12.5 to 12.8 s | 9.5 to 9.7 s | 5 |
| OWL2Bench(5), materialization | 1 | 102.5 to 102.8 s | 80.6 to 80.8 s | 2 |
| OWL2Bench(5), materialization | 20 | 45.5 to 49.2 s | 42.5 to 42.7 s | 3 |
| OWL2Bench(1), rules | 1 | 976 to 988 ms | 662 to 696 ms | 7 |
| OWL2Bench(1), rules | 20 | 403 to 451 ms | 319 to 355 ms | 7 |
| LUBM(100), rules | 1 | 14.50 to 14.55 s | 14.51 to 14.55 s | 6 |
| LUBM(100), rules | 20 | 2.85 to 2.91 s | 2.82 to 2.89 s | 6 |
| LUBM(100), materialization | 1 | 40.7 to 41.3 s | 40.7 to 40.8 s | 3 |
| LUBM(100), materialization | 20 | 18.4 to 18.8 s | 18.5 to 18.7 s | 3 |
| LUBM(10), rules | 1 | 926 to 933 ms | 930 to 970 ms | 7 |
| LUBM(10), rules | 20 | 236 to 291 ms | 213 to 317 ms | 7 |
| LUBM(100), long-body user rules | 1 | 5.69 to 5.74 s | 5.68 to 5.70 s | 4 |
| LUBM(100), long-body user rules | 20 | 1.08 to 1.11 s | 1.08 to 1.14 s | 5 |
| LUBM(10), long-body user rules | 1 | 375 to 383 ms | 376 to 417 ms | 7 |
| LUBM(10), long-body user rules | 20 | 147 to 169 ms | 152 to 176 ms | 7 |

Every pair of `infer` runs derived the same facts, with equal digests. Under OWL 2 RL
they are 52,966,139 facts on OWL2Bench(5), 1,400,688 on OWL2Bench(1), 10,907,379 on
LUBM(100) and 1,038,100 on LUBM(10), and the long-body rules derive 416,960 on LUBM(100)
and 39,667 on LUBM(10). `materialize` prints no digest, and every pair of its runs
inferred the same number of facts. The planner counts the plans that take a sampled
order. On the same databases that count is zero in every iteration of the four LUBM
workloads and four on OWL2Bench(1), where `prp-key` is the rule that reads a key's value
before it joins the keyed class with itself. The difference on LUBM is therefore taken to
be the cost of planning. On LUBM(10) at one thread six of the seven sampled runs took
930 to 936 ms and one took 970 ms. The median of the seven paired differences is 4 ms and
their mean 9 ms. The highest peak heap of the
sampled runs of a workload is within 3.1 MiB of that of the greedy runs under OWL 2 RL,
where single pairs at 20 threads differ by up to 13.7 MiB. With the long-body rules it is
805.9 against 790.6 MiB on LUBM(100) at one thread, 804.7 against 791.2 MiB at 20 threads,
where one pair differs by 19.6 MiB, and 95.6 against 90.2 MiB on LUBM(10) at 20 threads.
These are benchmark-worker measurements; the item's later commits, which make the planner
keep the greedy order in more cases and bound its reads, and the benchmark host have not
repeated them (see [Run environment](#run-environment) for the revision and run files).

### Small incremental runs

Each run materializes the closure, then changes 1,000 triples, undoes the change and makes
it again, each time from the closure kept in memory. The data is LUBM-style data with 100
universities from the generator of `examples/lubm.rs`, 13.1 million triples in index format
3, not the UBA data above. The table gives the medians of six interleaved rounds at 16
threads, each run alone on a fresh copy of the dataset.

| Run, 16 threads | Change | Undo | Change again | Full run | Kept closure |
|---|---:|---:|---:|---:|---:|
| RDFS | 18 ms | 13.5 ms | 12 ms | 14.7 s | 927 MiB |
| OWL 2 RL | 40.5 ms | 44.5 ms | 25 ms | 20.8 s | 1,244 MiB |

*Measured on Forge; revisions and kept-closure dataset format appear in
[Run environment](#run-environment).*

The kept closure leaves out the explicit facts, so it needs 41% and 47% of the 2,267 and
2,654 MiB that a closure keeping them needs.

`churn` of `examples/lubm.rs` makes many changes over one kept closure. Each change goes to a university that no
earlier change touched and is followed by its undo, the change again and a second undo. A process makes 40 changes of 100 triples, 20 of 1,000 and 6 of 10,000 on the
same dataset. The table gives the medians of three interleaved rounds, each process alone
on a fresh copy of the dataset, at one thread and on a reasoning pool of 16 threads.

| Run | Change | Undo | Change again | Second undo |
|---|---:|---:|---:|---:|
| RDFS, 100 triples, 1 thread | 8.0 ms | 2.7 ms | 2.3 ms | 2.1 ms |
| RDFS, 1,000 triples, 1 thread | 19.4 ms | 14.0 ms | 12.7 ms | 11.7 ms |
| RDFS, 10,000 triples, 1 thread | 130 ms | 127 ms | 106 ms | 105 ms |
| OWL 2 RL, 100 triples, 1 thread | 12.0 ms | 10.7 ms | 6.2 ms | 8.7 ms |
| OWL 2 RL, 1,000 triples, 1 thread | 48.6 ms | 83.3 ms | 37.2 ms | 69.3 ms |
| OWL 2 RL, 10,000 triples, 1 thread | 379 ms | 957 ms | 366 ms | 823 ms |
| RDFS, 100 triples, pool of 16 | 5.5 ms | 2.8 ms | 2.1 ms | 2.1 ms |
| RDFS, 1,000 triples, pool of 16 | 11.4 ms | 10.6 ms | 9.5 ms | 9.9 ms |
| RDFS, 10,000 triples, pool of 16 | 79.3 ms | 88.0 ms | 77.4 ms | 78.0 ms |
| OWL 2 RL, 100 triples, pool of 16 | 8.8 ms | 11.3 ms | 5.8 ms | 10.2 ms |
| OWL 2 RL, 1,000 triples, pool of 16 | 27.2 ms | 53.4 ms | 24.3 ms | 48.4 ms |
| OWL 2 RL, 10,000 triples, pool of 16 | 210 ms | 411 ms | 200 ms | 367 ms |

*Measured on Atlas; the benchmark host has not rerun these (see
[Run environment](#run-environment)).*

A join that binds only a column of a relation's tail scans the relation. For example,
on 200,000 facts of a 5-ary relation joined on its second column, the run takes 30 times
as long as the same program over tuple nodes with one triple per column, while a binary
relation joined on its object takes 0.6 times as long.

[Additional measurements](../../specs/F16-materialization-at-scale.md#roadmap-follow-ups-2026-10-18) give
the ranges, the other sizes and the 1-thread runs.

### The rule plug-in against the reasoner's maintenance

`plugin` of `examples/lubm.rs` runs the RDFS rules without axioms or builtins two ways over
the same dataset, through the reasoner with a kept closure and through `RuleProgram` on the
fixed-point operator, which keeps a record for every fact and deletes by its one-step
backward check. Each round removes `K` triples of a university and adds `K` new ones, then
undoes the change. The reasoner's time includes the commit of its inferred graph, and the
operator's includes the read of the change. Both closures had the same size after every
step. The table gives the medians over the rounds.

| Data | Change, reasoner | Change, operator | Undo, reasoner | Undo, operator |
|---|---:|---:|---:|---:|
| LUBM(1), 100 triples, 6 rounds | 31.8 ms | 133 ms | 23.0 ms | 347 ms |
| LUBM(1), 1,000 triples, 6 rounds | 11.3 ms | 677 ms | 14.4 ms | 1,526 ms |
| LUBM(10), 100 triples, 10 rounds | 4.7 ms | 705 ms | 4.6 ms | 1,325 ms |
| LUBM(10), 1,000 triples, 10 rounds | 10.9 ms | 7,136 ms | 9.6 ms | 15,063 ms |

*Measured on Stanley, a shared development laptop (see [Run environment](#run-environment)).
The reasoner's small runs vary by several times between processes on this host.*

The operator is 4 to 1,600 times slower, and the undo, which deletes the added triples'
consequences through records, costs it about twice its change. The reasoner keeps 57 to
82 bytes per derived fact. The operator holds the explicit triples beside the derived
ones, 1.63 million facts for 339,224 derived on LUBM(10), at 206 to 266 bytes per fact,
or about 1,000 bytes per derived fact. The reasoner's maintenance therefore moves onto
the operator as an exact program over its own derived tier and evaluation, not through
`RuleProgram`.

### Reasoner witnesses

Reasoner witnesses are off by default
([explanation settings](../../specs/F18-explanations-and-entailment-diffs.md#reasoner-witnesses-item-416)).
On a Namespace instance, `examples/lubm.rs` generated the LUBM-style data and
materialized fresh datasets with 8 threads. These approximate measurements
use one run per case with a witness bound of 8 and a limit of
11 GB of address space.

| Run, bound 8 | Run | Witnesses | Facts | Truncated | Kept witnesses | Witness heap | Peak heap |
|---|---:|---:|---:|---:|---:|---:|---:|
| LUBM, 1 university, `rdfs` | 1.2 s | 1.1 s | 74,203 | 28,429 | 246,063 | 58 MiB | 238 MiB |
| LUBM, 1 university, `owl-rl` | 5.2 s | 5.0 s | 132,492 | 89,285 | 729,859 | 190 MiB | 458 MiB |
| LUBM, 10 universities, `rdfs` | 15.9 s | 13.5 s | 677,738 | 248,201 | 2,139,973 | 574 MiB | 1,416 MiB |
| LUBM, 10 universities, `owl-rl` | 51.1 s | 48.8 s | 1,233,449 | 828,320 | 6,763,141 | 1,753 MiB | 3,286 MiB |
| OWL2Bench, 1 university, `owl-rl` | ran out of memory | | | | | | |

The facts include the explicit facts that a rule can derive, which count as their own
witness. Most of the time goes to finding each fact's rule instances and multiplying
their witnesses, and many OWL 2 RL facts are truncated because one of their premises is.

The incremental runs change 1,000 triples of the LUBM data with 10 universities under
`rdfs`, undo the change and make it again, each time from the closure kept in memory.

| Run, `rdfs` | Without witnesses | With witnesses, bound 8 |
|---|---:|---:|
| Full run | 1.5 s | 14.6 s |
| Settle after reading the closure back | 0.23 s | 12.0 s |
| Change | 12 ms | 5.3 s |
| Undo | 10 ms | 4.5 s |
| Change again | 8 ms | 6.6 s |
| Kept closure | 83 MiB | 849 MiB |

A change evaluated about 230,000 facts again, a third of the closure, because it reaches
many truncated facts. Reading the closure back from the dataset builds the witnesses
again, since they are not stored. Commands, host details and latency logs appear in
[Run environment](#run-environment).

### OWL 2 RL reference agreement

The [OWL 2 RL reference](README.md#the-owl-2-rl-reference) runs the OWL 2 RL/RDF rules on
Nemo 0.10.1. Each row compares the triples that `sparkles infer --profile owl-rl`
derived with those of the reference on the same stored data. The aligned program adds
Sparkles' RDFS and OWL vocabulary additions to the W3C rules, and its derived graph must
be equal. The W3C program alone must derive nothing that Sparkles lacks.

| Input | Base triples | Derived by Sparkles | Aligned difference | Derived by the W3C program | Missing from Sparkles |
|---|---:|---:|---:|---:|---:|
| LUBM(1) | 100,836 | 85,098 | 0 | 67,268 | 0 |
| OWL2Bench(1) | 54,815 | 1,400,688 | 0 | 1,395,689 | 0 |
| 66 W3C OWL 2 RL test cases | | 28,004 | 0 | 3,946 | 0 |

*Checked on Stanley; revisions and comparison counts appear in
[Run environment](#run-environment).*

The test cases are those of the approved W3C OWL 2 test cases that list the RL profile and
have an RDF/XML premise and no imports, 66 of 70. The closures that incremental
maintenance left after inserting and after deleting a change of 1% of LUBM(1)'s data
triples equal the reference's closures of the same data, and so do the closures after
inserting the change into OWL2Bench(1) and after deleting it. The deletion passes the
bound on incremental maintenance, because its `hasSameHomeTownWith` closure is a clique of
about 1,100 people, and the run materializes in full. In three rounds on 16 threads it
took 1.4 to 3.4 s at a peak RSS of 808 to 866 MiB, against 1.7 to 4.0 s and 556 to
641 MiB for a full run. These deletion runs come from a shared development laptop while it
ran other builds, and are not benchmark measurements.

### Against Nemo

`scripts/rl-reference/bench.sh` timed full materialization by Sparkles and by Nemo 0.10.1
on the same stored data, with the programs of the
[OWL 2 RL reference](README.md#the-owl-2-rl-reference). Each row is the median of three
rounds. Sparkles ran `sparkles infer --full` from a loaded store on one thread and on 20,
and its time includes writing the derived graph to the store. Nemo has no setting for
threads and evaluates its rules on one. Its time includes reading the encoded N-Triples
input and writing the derived triples, and its own report gives the reasoning time
apart. Peak RSS is the largest of the three rounds.

| Input | Profile | Derived triples | Nemo | Nemo reasoning | Sparkles, 1 thread | Sparkles, 20 threads | Peak RSS, Nemo and Sparkles at 20 threads |
|---|---|---:|---:|---:|---:|---:|---:|
| LUBM(10) | `owl-rl` | 1,038,100 | 27.3 s | 18.7 s | 2.14 s | 1.46 s | 437 and 921 MiB |
| LUBM(100) | `owl-rl` | 10,907,379 | 304.3 s | 202.4 s | 32.8 s | 21.1 s | 4,230 and 3,713 MiB |
| OWL2Bench(1) | `owl-rl` | 1,400,688 | 19.6 s | 17.4 s | 1.36 s | 1.11 s | 129 and 792 MiB |
| OWL2Bench(5) | `owl-rl` | 52,966,139 | 752.8 s | 680.0 s | 72.0 s | 55.0 s | 2,933 and 9,808 MiB |
| LUBM(10) | `rdfs` | 526,316 | 8.33 s | 3.60 s | 2.55 s | 2.31 s | 229 and 812 MiB |
| LUBM(100) | `rdfs` | 5,527,675 | 93.0 s | 38.8 s | 19.5 s | 15.0 s | 2,234 and 2,861 MiB |
| OWL2Bench(1) | `rdfs` | 23,335 | 0.48 s | 0.19 s | 0.11 s | 0.12 s | 22 and 221 MiB |
| OWL2Bench(5) | `rdfs` | 148,189 | 2.83 s | 1.12 s | 0.54 s | 0.47 s | 75 and 560 MiB |

*Measured on Atlas; Sparkles and harness revisions and run files appear in
[Run environment](#run-environment).*

Every timed run derived the closure check's number of triples, and the first round's
Sparkles runs on 1 and 20 threads equal that round's Nemo closure triple for triple.
Sparkles is ahead in every row, and on one thread it is also ahead of Nemo's reasoning
time alone. On OWL 2 RL, Sparkles on one thread is 9.3 to 14.4 times as fast as Nemo's
whole run. On RDFS it is 3.3 to 5.2 times as fast, and 1.4 to 2.1 times as fast as Nemo's
reasoning step alone. Twenty threads reduce the elapsed time by 9 to 36% against one,
except on the smallest RDFS input, OWL2Bench(1), where they give no gain. Sparkles at 20
threads holds 1.3 to 9.8 times Nemo's peak memory on every row but LUBM(100) under OWL 2
RL, where it holds less than Nemo.

## Derived-table cache calibration

The cache calibration recorded these results on Linux x86_64. The calibrated estimate
equals live requested heap plus 16 bytes per allocation in each case. [Methodology](README.md#derived-table-cache-calibration)

| Cache shape | Live requested heap | Allocations | Calibrated estimate |
|---|--:|--:|--:|
| Empty table with long cache-key strings | 2,120 B | 5 | 2,200 B |
| Spare fact-vector and local-key capacity | 58,231 B | 26 | 58,647 B |
| Hash-table growth across 64 entries | 28,848 B | 387 | 35,040 B |
| Shared chunks across three progressive session tables | 43,041 B | 21 | 43,377 B |
| One shared table across five cache keys | 13,272 B | 19 | 13,576 B |

On a Boat worker, the one-university LUBM diagnostic retained 80 tables,
reported 528 hits and 80 misses, and matched all 14 materialized answers for
both `rdfs` and `owl-rl`. The calibrated estimate was 8,136,068 bytes. This
small cache saw no sustained eviction.

On Atlas, a resize removed 256 borrowed entries while three readers looked
up a hot entry. With incremental caller-hold accounting, the median resize
took 239 µs and the median slowest lookup per trial took 244 µs over 48
trials. The cache retained 768 entries with zero reader misses.
See [Run environment](#run-environment).

## Query-time reasoning latency

`mise run bench:reasoning-latency` is the rewrite gate of derivation on demand and RDFS
on read, as [BENCHMARKING.md](../../BENCHMARKING.md#derivation-on-demand-and-rdfs-on-read)
describes. Its baseline ran on Forge alone with 12 Rayon threads. The data was 10
LUBM-style universities, about 1.3 million asserted triples. The rdfs profile inferred
565,906 triples in 2.3 s and owl-rl 1,233,089 in 1.7 s. Every timed run of every mode
returned the materialized answer of its profile to all 14 queries. Each figure is the
median of 15 timed runs in milliseconds, from five rounds that visit the modes in a
rotated order.

| Query | rdfs materialized | rdfs demand | rdfs demand, cached | RDFS on read | owl-rl materialized | owl-rl demand | owl-rl demand, cached |
|---|--:|--:|--:|--:|--:|--:|--:|
| q1 | 0.064 | 42.6 | 0.331 | 0.380 | 0.042 | 2,017 | 1,517 |
| q2 | 0.633 | 49.5 | 3.87 | 14.4 | 3.01 | 2,212 | 2,989 |
| q3 | 0.060 | 43.7 | 0.394 | 2.50 | 0.053 | 1,995 | 1,535 |
| q4 | 0.164 | 44.1 | 1.35 | 0.653 | 0.139 | 2,060 | 2,549 |
| q5 | 0.142 | 48.6 | 1.42 | 9.09 | 0.130 | 2,058 | 1,556 |
| q6 | 0.915 | 106 | 51.5 | 1.63 | 1.19 | 2,344 | 1,204 |
| q7 | 0.116 | 44.3 | 0.644 | 2.63 | 0.093 | 2,012 | 2,173 |
| q8 | 2.67 | 127 | 76.9 | 12.2 | 2.96 | 2,043 | 2,599 |
| q9 | 7.84 | 96.4 | 49.6 | 7.28 | 8.60 | 2,565 | 2,986 |
| q10 | 0.063 | 42.1 | 0.424 | 1.70 | 0.058 | 2,029 | 1,537 |
| q11 | 0.061 | 43.3 | 0.360 | 0.109 | 0.098 | 2,005 | 1,544 |
| q12 | 0.059 | 43.6 | 0.740 | 0.167 | 0.168 | 2,049 | 2,247 |
| q13 | 0.039 | 41.1 | 0.300 | 0.109 | 0.081 | 2,025 | 1,549 |
| q14 | 0.929 | 41.6 | 0.456 | 1.34 | 0.905 | 2,244 | 1,203 |

Derivation on demand with the rdfs profile costs about 44 ms per query when it makes its
tables again, and a few tenths of a millisecond to tens of milliseconds with them cached.
RDFS on read stays within a few milliseconds except on the queries that read broad
classes, `q2`, `q5` and `q8`. Under owl-rl every query takes about two seconds on demand,
including `q1`, which needs no inference. The cached mode does not help. The
process-wide table cache, whose default capacity is 256 MiB, filled to 266 MB at this
size, and it missed about 85 times in every round, so tables were evicted between
queries.
A server answering
`reasoning=demand` on a smaller copy of this data took more than a second for `q1` as
well, so the cost is not an artifact of the harness.

Every sample, answer fingerprint, compiler identity, log and command script is retained in
[Run environment](#run-environment). The benchmark excludes equality-stage fixtures.

### Reuse of tables across commits

On quiet Atlas with 20 Rayon threads, the reasoner's `table_reuse` example
measured the first `reasoning=demand` query after a commit with table reuse enabled. The data was
10 LUBM-style universities. Before each timed query the example commits one triple, either
a literal of a predicate the rules do not read, the unrelated kind, or the type of a new
graduate student, the relevant kind. Every answer matched the same state read through a
view that no cache serves. Each `owl-rl` time in milliseconds is the mean of
two runs' medians over five rounds each.

| Query | unrelated, reuse | tables read | relevant, reuse |
|---|--:|--:|--:|
| q1 | 64.9 | 2 of 10 | 225 |
| q2 | 146 | 6 of 30 | 386 |
| q3 | 2.63 | 2 of 10 | 248 |
| q4 | 10.5 | 5 of 25 | 258 |
| q5 | 52.8 | 2 of 10 | 321 |
| q6 | 1,785 | 1 of 5 | 2,199 |
| q7 | 9.71 | 4 of 20 | 226 |
| q8 | 731 | 9 of 25 | 2,327 |
| q9 | 755 | 6 of 30 | 1,038 |
| q10 | 6.07 | 6 of 10 | 234 |
| q11 | 2.23 | 6 of 10 | 257 |
| q12 | 87.7 | 12 of 20 | 343 |
| q13 | 25.2 | 2 of 10 | 260 |
| q14 | 0.63 | 5 of 5 | 236 |

After an unrelated commit, the session reads the schema's table and the completeness
proof of the anchor's commit, and the query's own tables where the anchor's view already
holds them. The tables column counts those reads over five rounds. The
queries' own derivations dominate in queries 2, 6, 8 and 9. After a relevant commit every table is
derived again. Instrumentation put anchor lookup and traversal of the changed
quads at 8 µs on average per session, specialization's extra work below a
millisecond and anchoring below 0.1 ms. The `rdfs` profile reads every fact
through `rdfs4`, so it never reuses tables.
See [Run environment](#run-environment).

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| LUBM(100) full suite and materialization | `forge` | Sparkles `6699f27d`, 2026-10-23 | [2026-10-23-lubm-100-forge.json](../2026-10-23-lubm-100-forge.json) |
| LUBM(100) paired `q2` secondary probes | `forge` | Sparkles `187f3170`, 2026-10-25 | [2026-10-25-lubm-secondary-probes-forge.json](../2026-10-25-lubm-secondary-probes-forge.json) |
| Materialization at scale (LUBM(1000)) | Namespace (16 vCPU, 32 GiB, 28 GiB cgroup, no swap) | Sparkles `0e0fa5b4` | [Materialization study](../../specs/F16-materialization-at-scale.md#outcome) |
| OWL2Bench and closure operators | `forge` (20 threads, 14 GiB cgroup, no swap) | Operators `29f54c39`, 2026-11-01 | [2026-11-01-reasoning-closures-forge.json](../2026-11-01-reasoning-closures-forge.json) |
| Query-time closure operators on OWL2Bench(1) | `forge` | Operators `365cffcf`, 2026-11-20 | [env.txt](runs/2026-11-20-item-521-forge/env.txt), [gate.sh.txt](runs/2026-11-20-item-521-forge/gate.sh.txt), [gate.log.txt](runs/2026-11-20-item-521-forge/gate.log.txt), [owl2bench-summary.txt](runs/2026-11-20-item-521-forge/owl2bench-summary.txt) |
| Sampled rule-body planning | `atlas` (Intel Core i5-13500) | Sparkles `a63916c0`, 2026-11-14 | [run.sh.txt](runs/2026-11-14-item-939-atlas/run.sh.txt), [env.txt](runs/2026-11-14-item-939-atlas/env.txt), [long-bodies.rules](runs/2026-11-14-item-939-atlas/long-bodies.rules), [plan-counts.txt](runs/2026-11-14-item-939-atlas/plan-counts.txt), [results-part1.txt](runs/2026-11-14-item-939-atlas/results-part1.txt), [results-part2.txt](runs/2026-11-14-item-939-atlas/results-part2.txt), [summary.txt](runs/2026-11-14-item-939-atlas/summary.txt) |
| Small incremental runs (1,000 triples) | `forge` (16 threads) | Sparkles `77789822` (2026-10-23); format-2 kept-closure size `534a7ad3` | [Materialization measurements](../../specs/F16-materialization-at-scale.md#roadmap-follow-ups-2026-10-18) |
| Incremental `churn` and fixed-point / relations maintenance | `atlas` (benchmark worker) | Sparkles `1590064b`, 2026-11-14 to 2026-11-16 | Churn · [run.sh.txt](runs/2026-11-14-item-113-atlas/run.sh.txt), [env.txt](runs/2026-11-14-item-113-atlas/env.txt), [results.txt](runs/2026-11-14-item-113-atlas/results.txt), [steps.txt](runs/2026-11-14-item-113-atlas/steps.txt); Fixed point · [run.sh.txt](runs/2026-11-14-item-837-atlas/run.sh.txt), [env.txt](runs/2026-11-14-item-837-atlas/env.txt), [results.txt](runs/2026-11-14-item-837-atlas/results.txt), [keep-938.txt](runs/2026-11-14-item-837-atlas/keep-938.txt); Relations · [run.sh.txt](runs/2026-11-15-item-839-atlas/run.sh.txt), [env.txt](runs/2026-11-15-item-839-atlas/env.txt), [results.txt](runs/2026-11-15-item-839-atlas/results.txt); Additional relation tests · [run.sh.txt](runs/2026-11-16-item-839-phase3-atlas/run.sh.txt), [env.txt](runs/2026-11-16-item-839-phase3-atlas/env.txt), [results.txt](runs/2026-11-16-item-839-phase3-atlas/results.txt) |
| Rule plug-in vs. reasoner maintenance | `stanley` (shared development laptop) | Sparkles `4a5bcac9`, 2026-11-14 | [run.sh.txt](runs/2026-11-14-item-547-stanley/run.sh.txt), [env.txt](runs/2026-11-14-item-547-stanley/env.txt), [l10-k1000.txt](runs/2026-11-14-item-547-stanley/l10-k1000.txt) |
| Reasoner witnesses | Namespace (8-core AMD EPYC, 16 GB) | Witnesses `25f927df`, 2026-11-01 | [run.sh.txt](runs/2026-11-01-witnesses-nsc/run.sh.txt), [env.txt](runs/2026-11-01-witnesses-nsc/env.txt), [mat.txt](runs/2026-11-01-witnesses-nsc/mat.txt), [latency-base.jsonl](runs/2026-11-01-witnesses-nsc/latency-base.jsonl), [latency-witnesses.jsonl](runs/2026-11-01-witnesses-nsc/latency-witnesses.jsonl) |
| OWL 2 RL reference agreement and deletion check | `stanley` (development laptop) | Sparkles `233f0362`, Nemo 0.10.1, 2026-11-09 | [commands.txt](runs/2026-11-09-rl-reference-agreement-stanley/commands.txt), [env.txt](runs/2026-11-09-rl-reference-agreement-stanley/env.txt), [deletion commands.txt](runs/2026-11-09-item-798-delete-stanley/commands.txt) |
| Materialization against Nemo 0.10.1 | `atlas` (benchmark worker) | Sparkles `faaddcdb`, harness `fcf8623a` (`acc3f8ad` for OWL2Bench(5) `owl-rl`), 2026-11-15 | [commands.txt](runs/2026-11-15-rl-reference-timing-atlas/commands.txt), [env.txt](runs/2026-11-15-rl-reference-timing-atlas/env.txt) |
| Derived-table cache calibration and resize | Boat worker `bx_4utxt2gu` (LUBM(1)) and `atlas` (Intel Core i5-13500, resize) | Calibration `9fb52238` and incremental caller-hold accounting | [record.json](runs/derived-table-cache-resize-atlas/record.json) |
| Query-time reasoning latency gate baseline | `forge` (12 Rayon threads) | Sparkles `53220ef6` (engine `04d49b57`), 2026-11-01 | [record.json](runs/2026-11-01-reasoning-latency-forge-53220ef6/record.json), [metrics.jsonl](runs/2026-11-01-reasoning-latency-forge-53220ef6/metrics.jsonl), [output.log](runs/2026-11-01-reasoning-latency-forge-53220ef6/output.log), [run.sh.txt](runs/2026-11-01-reasoning-latency-forge-53220ef6/run.sh.txt) |
| Reuse of tables across commits | `atlas` (20 Rayon threads, quiet) | Reuse `84dc3c11`, 2026-11-14 | [env.txt](runs/2026-11-14-item-19-table-reuse-atlas/env.txt) |
