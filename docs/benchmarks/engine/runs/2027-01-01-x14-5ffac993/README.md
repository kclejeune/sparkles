# Intel measurements of four executor paths

The [raw record](raw.tar.gz) contains every sample, the queries and their generators, both plans for each comparison, the measurement hooks and the answer checks. The [summary](summary.json) reports execution and whole-call times, paired ratios, answer digests and memory. The [checksums](SHA256SUMS) cover both files.

## Filter-only joins

The standard `minus` count used a merge in both arms and returned 180,020. The standard `exists-join` count used the separate count key set in both arms and returned 20,588. Neither default plan exercised `keyset_filter`. The rows marked `hash` disable `anti_join` and `keyset_half_count` in both arms. Only B constructed `KeyMembers`, with 400,110 and 69,119 input keys respectively. The compact set cut execution time to 0.5122 and 0.6710 times the indexed join. Only `minus` reduced the query's peak charge.

## FILTER comparisons

Of the seven standard FILTER queries, only `subquery-agg` used the ID decision. It selected nine of 20,000 groups. The synthetic equality with a constant string took 0.3951 times the baseline. Inequality with a string kept the datatype check.

Mixed conjunctions returned 1,746 and 214,323 rows before counting. The selective case took 0.1341 times the baseline. The unselective case added 441 µs and raised median peak RSS by 12,168 KiB. A separate repeat measured ratios of 0.1338 and 1.0417. IRI equality alone added 9.47 µs in the first run and 12.05 µs in the repeat. These costs remain unresolved under item 855.

## Inner joins with limited demand

The `limit` rows request ten keys, `offset` requests sixteen after skipping 4,080, and `full` requests 4,096. Every A plan used HashJoin and built one full input. Every B plan used RippleJoin. On early matches B read 64 rows per side for ASK and LIMIT 10 and 5,440 for demand 4,096. Late and missing matches consumed both inputs. ASK still ran faster in those cases, but peak charges rose from 26.49 to 87.24 MB. Late and missing LIMIT queries took 1.24 to 3.37 times the baseline.

The `p16`, `p8` and `p4` rows start matching at one sixteenth, one eighth and one quarter of each input. At demand 4,096 the ratios were 0.2310, 0.4074 and 1.0521. A factor of four admits an estimated prefix of at most one eighth of each equal input. The measured positions support that conservative cutoff on these inputs. All three plans estimated the same 275,251 output rows, so the estimate alone cannot distinguish them. This experiment leaves the planner unchanged.

## Eager grouping

The last number in each row names the Rayon thread count. Both one-thread arms ran sequentially. The small differences between them show the variation of a comparison without parallel work. At four and twelve threads the low-cardinality and skewed cases used range splitting and the high-cardinality case used key hashing. All six paired intervals lie below one. Parallel execution raised median peak RSS in all six cases and increased peak ledger charges for high cardinality.

## Method

The base is Sparkles `5ffac9936509959b6f06120a98c5c6c50d592664`. Both arms ran the same stripped release binary on one Intel Core i5-13500 host with 16 GiB RAM. Boxington 1.29.1 built the example with Rust 1.99.1 and LLVM 23.1.1 on a separate machine. The build used the workspace release profile, thin LTO and one code generation unit for the engine. The example used the server allocator, no result cache, a 3 GiB query budget and no spill. The two stores were built once on the build host and copied with the binary. Every process opened the same store for its workload. The timing process held both benchmark locks. One thread used CPU 2, four used 2, 4, 6 and 8, and twelve used 0 through 11, including the sibling threads of the six performance cores.

A disables the path and B enables it. Eight rounds alternate ABBA and BAAB. Each slot starts a fresh process with two warmups and five timed queries, or three timed queries for the 65,536-group result. The timer covers the engine's execution phase. A second timer covers the complete in-process query call. Both exclude answer decoding and verification. The process median contributes half the arm's time for that round. Times in milliseconds are medians across rounds. The ratio is the median of the eight paired B/A ratios. Its 95% percentile interval enumerates all resamples of the eight rounds with replacement. These operator measurements do not substitute for the separate HTTP latency screen.

The ledger reports the median of process maxima in bytes. RSS reports the median Linux process high-water mark in KiB sampled after each query. RSS includes the store, allocator and previous answer checks. The raw records also give the first high-water mark before decoding and the absolute maximum for each arm. Separate untimed invocations capture plans and branch diagnostics. The probe sorts decoded rows, retaining multiplicity, and compares every repetition byte for byte with the first answer. The driver checks each process against the same reference and both trace answers against a separate calculation from the generated data. The digest includes the boolean result and the complete sorted row sequence.

The standard queries use one million people from the repository generator. The other queries use 393,216 input rows per pattern or join side. Mixed filters compare two IRI columns followed by a substring check. The equality passes 3,933 rows and inequality passes the other 389,283. Each join side concatenates two equal halves to avoid a merge join. Early and late cases match exactly the first or last 4,096 keys. Missing cases have no shared key. The three additional LIMIT 10 queries move the first matching block to 1/16, 1/8 and 1/4 of each input. The grouping queries count rows by 16 uniform keys, 65,536 uniform keys or 16 keys with 90% of rows in one group.

All 6,688 timed calls in the 43 selected comparisons matched the expected answers. Each of the 65,536 high-cardinality groups has six rows. The skewed distribution places 353,894 rows in the most frequent group. The generated people file contained 10,527,323 triples and loaded 10,527,319 unique triples. The custom file loaded 4,718,592 triples.

The run used the reference Intel host under Linux 7.3.3 with the powersave governor. The probe used the core example's development dependencies, including failpoints. The timing invocations left diagnostics off. The switches bypassed only the ID decision, the ripple rewrite or parallel group dispatch. The join-set comparison used the existing optimization switch.

A process appeared briefly in the host sample after the first isolated MINUS measurement. The table uses a complete repeat of all four key-set comparisons. A separate run added the three intermediate OFFSET cases and repeated three FILTER and three one-thread control comparisons. The repeated measurements stay separate. To reproduce the summary, extract the archive into an empty directory and run `bash select.sh` there. The script checks the selected plans and answers and summarizes the rounds. The archive retains the initial samples, the repeats, host observations and SHA-256 hashes of all 159 original sample and plan files.

## Measurements

Each pair lists A first and B second. The B/A column gives the paired median with its interval in the following column. The last two columns give peak query charges and peak process RSS.

| Query and threads | A ms | B ms | B/A | 95% interval | Ledger bytes A / B | RSS KiB A / B |
|---|---:|---:|---:|---:|---:|---:|
| minus-1 | 1.540250 | 1.539645 | 1.0022 | 0.9915–1.0127 | 8802157 / 8802157 | 99720 / 99698 |
| minus-hash-1 | 15.469518 | 7.935612 | 0.5122 | 0.5108–0.5173 | 26973845 / 16739037 | 151762 / 127016 |
| exists-join-1 | 5.845478 | 5.823949 | 0.9980 | 0.9855–1.0017 | 14409549 / 14409549 | 158526 / 158796 |
| exists-join-hash-1 | 8.569714 | 5.753006 | 0.6710 | 0.6653–0.6787 | 14409549 / 14409549 | 150598 / 150706 |
| filter-iri-1 | 1.315773 | 1.322672 | 1.0072 | 1.0003–1.0139 | 6291685 / 7078109 | 66588 / 66554 |
| filter-string-1 | 2.348238 | 0.927212 | 0.3951 | 0.3927–0.3971 | 11010269 / 7078109 | 67540 / 67390 |
| filter-selective-1 | 12.481393 | 1.676206 | 0.1341 | 0.1338–0.1356 | 11409861 / 7082429 | 73476 / 66874 |
| filter-unselective-1 | 12.555080 | 12.994542 | 1.0352 | 1.0305–1.0457 | 11409861 / 11358956 | 73536 / 85704 |
| filter-string-ne-1 | 2.379794 | 2.379714 | 0.9999 | 0.9952–1.0047 | 11010269 / 11010269 | 67760 / 67798 |
| filter-bench-range-topk-1 | 5.343821 | 5.339197 | 0.9987 | 0.9973–0.9999 | 2221942 / 2221942 | 101420 / 101354 |
| filter-bench-contains-1 | 6.592780 | 6.603579 | 1.0029 | 0.9928–1.0050 | 694709 / 694709 | 97478 / 97558 |
| filter-bench-lang-filter-1 | 12.744116 | 12.713359 | 0.9986 | 0.9952–0.9997 | 678317 / 678317 | 89784 / 89788 |
| filter-bench-regex-iri-1 | 24.473119 | 24.488624 | 1.0005 | 0.9994–1.0017 | 892495 / 892495 | 98554 / 98358 |
| filter-bench-subquery-agg-1 | 1.202028 | 1.183789 | 0.9806 | 0.9678–0.9908 | 844534 / 844534 | 88868 / 89014 |
| filter-bench-not-exists-1 | 1.545516 | 1.537012 | 0.9908 | 0.9833–1.0047 | 8802317 / 8802317 | 99800 / 99982 |
| filter-bench-exists-join-1 | 5.828137 | 5.823915 | 0.9983 | 0.9948–1.0050 | 14409549 / 14409549 | 159128 / 158720 |
| early-ask-1 | 8.212668 | 0.016261 | 0.0020 | 0.0020–0.0020 | 26489777 / 82016 | 92234 / 42348 |
| early-limit-1 | 8.233549 | 0.016660 | 0.0020 | 0.0020–0.0021 | 26489824 / 82016 | 92734 / 42086 |
| early-offset-1 | 8.345318 | 0.272807 | 0.0327 | 0.0324–0.0331 | 26555200 / 1797492 | 92566 / 50300 |
| early-full-1 | 8.491671 | 0.279864 | 0.0329 | 0.0324–0.0332 | 26555200 / 1797492 | 104620 / 52280 |
| late-ask-1 | 200.318592 | 39.297279 | 0.1962 | 0.1955–0.1969 | 26489775 / 87242355 | 109030 / 158980 |
| late-limit-1 | 31.743856 | 39.365065 | 1.2401 | 1.2378–1.2416 | 26489822 / 87243698 | 110362 / 159068 |
| late-offset-1 | 12.334443 | 38.418488 | 3.1171 | 3.0973–3.1232 | 26555198 / 87897458 | 115064 / 154860 |
| late-full-1 | 12.093971 | 38.616899 | 3.1899 | 3.1755–3.2054 | 26555198 / 87897458 | 110720 / 156946 |
| missing-ask-1 | 201.512596 | 39.300326 | 0.1954 | 0.1946–0.1959 | 26489781 / 87242361 | 108768 / 159000 |
| missing-limit-1 | 30.793035 | 39.275345 | 1.2757 | 1.2679–1.2774 | 26489828 / 87243704 | 111012 / 158904 |
| missing-offset-1 | 11.343237 | 38.244944 | 3.3714 | 3.3599–3.3798 | 26555204 / 87897464 | 114936 / 154748 |
| missing-full-1 | 11.377922 | 38.264081 | 3.3624 | 3.3508–3.3756 | 26555204 / 87897464 | 114950 / 154388 |
| p16-limit-1 | 9.823688 | 1.448657 | 0.1476 | 0.1473–0.1478 | 26489820 / 6730672 | 92698 / 68690 |
| p16-offset-1 | 8.709179 | 2.014356 | 0.2310 | 0.2306–0.2321 | 26555196 / 9741680 | 92514 / 70696 |
| p8-limit-1 | 11.386840 | 3.291406 | 0.2890 | 0.2882–0.2908 | 26489818 / 13382574 | 96982 / 74798 |
| p8-offset-1 | 9.000767 | 3.665367 | 0.4074 | 0.4070–0.4113 | 26555194 / 14230894 | 96708 / 72840 |
| p4-limit-1 | 13.719644 | 9.375592 | 0.6828 | 0.6809–0.6857 | 26489818 / 26686382 | 104720 / 91156 |
| p4-offset-1 | 8.749970 | 9.200978 | 1.0521 | 1.0461–1.0571 | 26555194 / 27534702 | 92492 / 97610 |
| group-low-1 | 1.733958 | 1.740536 | 1.0026 | 0.9925–1.0139 | 12583354 / 12583354 | 64706 / 64774 |
| group-low-4 | 1.734263 | 1.313577 | 0.7545 | 0.7242–0.8432 | 12583354 / 12583354 | 64700 / 77270 |
| group-low-12 | 1.760134 | 1.411064 | 0.8098 | 0.7807–0.9108 | 12583354 / 12583354 | 64576 / 101190 |
| group-high-1 | 5.157478 | 5.200644 | 1.0067 | 1.0032–1.0127 | 12583354 / 12583354 | 113862 / 113896 |
| group-high-4 | 5.177246 | 4.396847 | 0.8498 | 0.8436–0.8631 | 12583354 / 16668658 | 113434 / 151474 |
| group-high-12 | 5.209549 | 4.266877 | 0.8182 | 0.8014–0.8288 | 12583354 / 18821426 | 113806 / 155216 |
| group-skew-1 | 2.103435 | 2.125289 | 1.0108 | 1.0029–1.0228 | 12583354 / 12583354 | 64758 / 64958 |
| group-skew-4 | 2.124923 | 1.406387 | 0.6585 | 0.6269–0.7159 | 12583354 / 12583354 | 64586 / 77386 |
| group-skew-12 | 2.121815 | 1.419382 | 0.6685 | 0.6223–0.7652 | 12583354 / 12583354 | 64728 / 101964 |
