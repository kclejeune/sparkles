# Counting datatype components above the eager cap on stanley

The Sparkles build used Rust 1.99.1 on Linux x86-64 and the workspace release profile
with thin LTO, one codegen unit for `sparkles-owl` and level-one debug information.
Each input ran once per thread setting in a fresh process with the default counting
work bound of 262,144.
The one-thread run used cautious expansion and the four-thread run used eager expansion.
HermiT 1.4.5.519 used OpenJDK 17.0.20.1 and a 4 GiB maximum heap.

The build used base `17a8a6c9d0e3672b88973631921ce62178163510` with the recorded
changes to the OWL crate. The manifest identifies each changed Rust file by its
SHA-256. The measured executable had SHA-256
`5abba18530e537f02947891d0115cb13a3b697866632cee1c80c9f8f8345041c`.
[Build source checksums](sources.sha256)

## Inputs

The ORE 2015 Reasoner Competition sample archive is Zenodo record 18578. Set
`ORE_SAMPLE` to the local archive. The two generated functional-style inputs use the
same 370 canonical integer values. [Fixture generator](fixtures.py)

```sh
out=.artifacts/above-cap
record=docs/benchmarks/el-classification/runs/2026-12-08-above-cap-stanley
python3 "$record/fixtures.py" "$out"
printf '%s\n' ore_ont_6446.owl | python3 scripts/elk-compare/ore-dl.py extract "$ORE_SAMPLE" /dev/stdin "$out"
(cd "$out" && sha256sum -c -) < "$record/inputs.sha256"
```

## Classification and comparison

Run these commands from the repository root. The reference classifier writes the
direct hierarchy in OWL functional syntax. The comparison checks entailment in
both directions.

```sh
mbx build --release -p sparkles-owl --example el_classify
hermit=$(scripts/elk-compare/elk.sh path hermit)
for input in ore_ont_6446.owl general.ofn scalar.ofn; do
    name=${input%.*}
    JAVA_OPTS=-Xmx4g "$hermit" --threads 1 --taxonomy "$out/$name.hermit.tax" \
        "$out/$input" > "$out/$name.hermit.json"
    for threads in 1 4; do
        expansion=cautious
        if [ "$threads" = 4 ]; then expansion=eager; fi
        run="$out/$name.$threads"
        SPARKLES_TIERD_DATA_DIAG=1 mbx run --quiet --release -p sparkles-owl \
            --example el_classify -- --threads "$threads" --expansion "$expansion" \
            --taxonomy "$run.tax" "$out/$input" > "$run.json" 2> "$run.log"
        python3 scripts/elk-compare/ours-compare.py --name "$name" --status "$?" \
            --report "$run.json" --stderr "$run.log" --taxonomy "$run.tax" \
            --hermit "$out/$name.hermit.tax"
    done
done
```

All six runs took every axiom. Sparkles agreed with HermiT on consistency, the class
signature including the two built-ins, and every ordered subsumption pair. The run
table records the work, stored clauses, pair differences and hashes of both taxonomy
files. [Comparison results](results.tsv)
