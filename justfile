set shell := ["sh", "-eu", "-c"]

default:
    @just --list

# Check quest links, formatting and workflows.
check:
    quest check
    quest test --tier gate --all --tag check

# Reprove and compare with the committed hashes on x86-64 or ARM64 Linux.
prove:
    snek toolchain
    snek prove --check

# Test every crate through the same tasks as CI.
test:
    quest test --tier gate --all --tag crate --no-cache

# Pass --include-tests for interpreter replay, or --native-only to skip the wasm32 target.
[positional-arguments]
test-crate crate test_base mode="":
    #!/usr/bin/env bash
    set -euo pipefail
    crate=$1
    base=$2
    out=".tmp/crates/$crate"
    case ${3:-} in
        ""|--include-tests|--native-only) ;;
        *) echo "Unknown test mode: $3" >&2; exit 1 ;;
    esac
    if [[ $crate == metrics_server ]]; then
        # It calls foreign code, so nothing makes Rust or wasm32 of it. Rattle's compiler makes the program, and the suites run that.
        if [[ ${3:-} == --include-tests ]]; then echo "metrics_server has no interpreter test mode" >&2; exit 1; fi
        # In the queue nothing else on the x86-64 runner gets the compiler.
        snek toolchain
        snek prove --o3 "$crate"
        mkdir -p "$out/rs"
        cp ".tmp/proofs/$crate" "$out/moq-metrics"
        rustc --edition=2024 --test "tests/$base.rs" -o "$out/rs/test"
        MOQ_METRICS_BIN="$out/moq-metrics" "$out/rs/test"
        bash tests/metrics_server/objects.sh
        MOQ_METRICS_BIN="$out/moq-metrics" node "tests/$base.mjs"
        exit 0
    fi
    mode=${3:-}
    case "$crate" in
        metrics_otlp|metrics_promql|metrics_compact|metrics_store|metrics_query|metrics_block|metrics_prom|metrics_wire)
            opt_level=1
            ;;
        *)
            opt_level=0
            ;;
    esac
    if [[ -n ${METRICS_TEST_OPT_LEVEL:-} ]]; then
        opt_level=$METRICS_TEST_OPT_LEVEL
    fi
    rustc_flags=(--edition=2024 -C "opt-level=$opt_level" -C debug-assertions=on -C overflow-checks=on)
    compile_cached_rlib() {
        local dependency=$1 source_dir=$2 destination=$3
        local cache_root=.tmp/rlibs
        local manifest="rattle/$dependency/mir/rpkg.sha256"
        local source_hash flags_text key cache_dir stage
        source_hash=$(find "$source_dir" -type f -printf '%P\n' | sort | while IFS= read -r relative; do
            sha256sum "$source_dir/$relative" | sed "s#  .*#  $relative#"
        done)
        flags_text=$(printf '%q ' "${rustc_flags[@]}" --crate-type=lib --crate-name "$dependency")
        key=$( {
            cat "$manifest" flake.lock
            rustc --version --verbose
            printf '%s\n%s\n' "$flags_text" "$source_hash"
        } | sha256sum | cut -d' ' -f1 )
        cache_dir="$cache_root/${dependency}-O${opt_level}-${key}"
        mkdir -p "$cache_root"
        exec 9>"$cache_root/$dependency.lock"
        flock 9
        find "$cache_root" -mindepth 1 -maxdepth 1 -type d -name ".$dependency-*" -exec rm -rf {} +
        if [[ ! -s "$cache_dir/lib$dependency.rlib" || ! -s "$cache_dir/key" || "$(<"$cache_dir/key")" != "$key" ]]; then
            stage=$(mktemp -d "$cache_root/.${dependency}-${key}.XXXXXX")
            rustc "${rustc_flags[@]}" --crate-type=lib --crate-name "$dependency" "$source_dir/lib.rs" --out-dir "$stage"
            printf '%s\n' "$key" > "$stage/key"
            rm -rf "$cache_dir"
            mv "$stage" "$cache_dir"
        fi
        cp "$cache_dir/lib$dependency.rlib" "$destination/lib$dependency.rlib"
        # Keep the current entry and one older source revision for this profile, so the cache is bounded by construction.
        entries=("$cache_root/$dependency-O${opt_level}"-*)
        kept=0
        for entry in "${entries[@]}"; do
            [[ -d "$entry" && "$entry" != "$cache_dir" ]] || continue
            if ((kept == 0)); then
                kept=1
            else
                rm -rf "$entry"
            fi
        done
        flock -u 9
        exec 9>&-
    }
    js_flags=()
    if [[ $crate == metrics_sdk ]]; then
        # Quest fetches MIR in setup. Keep even the Rust/WASM parity files private to this run.
        export SNEK_NO_DOWNLOAD=1
        js_flags+=(--offline)
        mode=${mode:---include-tests}
        mkdir -p "$out"
        out=$(mktemp -d "$out/run.XXXXXXXX")
        trap 'rm -rf "$out"' EXIT
        export TMPDIR="$PWD/$out"
    else
        snek fetch "$crate"
    fi
    # snek replaces its entire output directory. Keep rustc artifacts outside it.
    snek rs emit "$crate" --out "$out/rs/src"
    compile_cached_rlib "$crate" "$out/rs/src" "$out/rs"
    # Negative control for the translated-code flags. It must panic at runtime when overflow checks are enabled.
    overflow_probe="$out/rs/overflow-probe.rs"
    overflow_binary="$out/rs/overflow-probe"
    printf '%s\n' \
        'fn main() {' \
        '    let value = std::hint::black_box(255u8);' \
        '    let _ = value + 1;' \
        '}' > "$overflow_probe"
    rustc "${rustc_flags[@]}" "$overflow_probe" -o "$overflow_binary"
    if "$overflow_binary" >/dev/null 2>&1; then
        echo "overflow checks are disabled for translated test code" >&2
        exit 1
    fi
    # Crates whose own encoders or decoders the suite holds this one against. tests/crates.mjs reads each line.
    case "$crate" in
        metrics_ring) others=(metrics_otlp) ;;
        metrics_promql) others=(metrics_otlp metrics_ring) ;;
        metrics_server_core) others=(metrics_wire) ;;
        metrics_store) others=(metrics_wire metrics_block) ;;
        metrics_serve) others=(metrics_live) ;;
        *) others=() ;;
    esac
    extra_externs=()
    for dependency in "${others[@]}"; do
        dep_out="$out/deps/$dependency"
        snek fetch "$dependency"
        snek rs emit "$dependency" --out "$dep_out/rs/src"
        compile_cached_rlib "$dependency" "$dep_out/rs/src" "$dep_out/rs"
        extra_externs+=(--extern "$dependency=$dep_out/rs/lib$dependency.rlib")
    done
    rustc "${rustc_flags[@]}" --test "tests/$base.rs" --extern "$crate=$out/rs/lib$crate.rlib" "${extra_externs[@]}" -o "$out/rs/test"
    rm -f "$out/parity.bin"
    "$out/rs/test"
    if [[ ${3:-} == --native-only ]]; then exit 0; fi
    snek js "${js_flags[@]}" --size --out "$out/wasm32" ${mode:+"$mode"} "$crate"
    node "tests/$base.mjs" "${out#.tmp/crates/}"
    if [[ "$crate" == metrics_sdk ]]; then
        # The parity build includes the Rust case exports. The complete shipped-build freshness check is a separate gate.
        sdk="$out/js/metrics"
        mkdir -p "$sdk" "$sdk/generated" "$out/tests/fixtures"
        cp -R js/metrics/generated/. "$sdk/generated/"
        cp -R js/metrics/{package.json,tsconfig*.json,src,test} "$sdk/"
        cp tests/fixtures/{metrics_sdk_batch,metrics_serve_timed_group}.hex "$out/tests/fixtures/"
        ln -s "$METRICS_SDK_NODE_MODULES" "$sdk/node_modules"
        (
            cd "$sdk"
            node_modules/.bin/tsc -p tsconfig.build.json
            node_modules/.bin/tsc -p tsconfig.contract.json
            node test/metrics.mjs
        )
    fi

# Replace the committed browser build of metrics_sdk, which check-sdk-generated compares with a new one.
generate-sdk:
    snek fetch metrics_sdk
    snek js --size --out js/metrics/generated metrics_sdk

# Verify the committed browser build without rebuilding it as part of the parity SDK suite.
check-sdk-generated:
    #!/usr/bin/env bash
    set -euo pipefail
    snek fetch metrics_sdk
    mkdir -p .tmp
    out=$(mktemp -d .tmp/sdk-generated.XXXXXXXX)
    trap 'rm -rf "$out"' EXIT
    snek js --size --out "$out" metrics_sdk
    diff -r js/metrics/generated "$out"

# Try only proof obligations matching PREFIX. This is diagnostic and proves nothing.
[positional-arguments]
check-proof crate prefix:
    snek check "$1" --only "$2"

# Find pinned Rattle lemmas, specs and contracts by name.
[positional-arguments]
lookup *words:
    snek lookup "$@"

# Explain why the last proof run was reused or rerun.
[positional-arguments]
explain *crates:
    snek explain "$@"

# Run checks affected by the diff. Pass --all for every gate check on this host or --no-cache to rerun cached tasks.
[positional-arguments]
ci *args:
    quest check
    quest test --tier gate "$@"

# Hold the native server at 100,000 samples a second, with queries, compaction and a kill, and say what it took.
[positional-arguments]
soak seconds="300":
    #!/usr/bin/env bash
    set -euo pipefail
    snek prove --o3 metrics_server
    mkdir -p .tmp/crates/metrics_server
    cp .tmp/proofs/metrics_server .tmp/crates/metrics_server/moq-metrics
    node tests/metrics_server/soak.mjs "$1"

# Measure bytes per sample and scan speed of blocks, compressed with zstd.
bench-block:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/crates/metrics_block/bench
    snek fetch metrics_block
    snek rs emit metrics_block --out "$out/src"
    rustc --edition=2024 -C opt-level=3 -C codegen-units=1 --crate-type=lib --crate-name metrics_block "$out/src/lib.rs" --out-dir "$out"
    rustc --edition=2024 -C opt-level=3 tests/bench/block.rs --extern "metrics_block=$out/libmetrics_block.rlib" -o "$out/bench"
    "$out/bench"

# Run under quest gate. Pass core, sketch, wire or ring to isolate a workload.
bench-ring *args:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/bench-ring
    libs=()
    for crate in metrics_core metrics_sketch metrics_wire metrics_ring; do
        snek fetch "$crate"
        snek rs emit "$crate" --out "$out/$crate"
        rustc --edition=2024 -C opt-level=3 -C codegen-units=1 --crate-type=lib --crate-name "$crate" "$out/$crate/lib.rs" --out-dir "$out"
        libs+=(--extern "$crate=$out/lib$crate.rlib")
    done
    rustc --edition=2024 -C opt-level=3 tests/bench/ring.rs "${libs[@]}" -o "$out/bench"
    "$out/bench" {{args}}

# Measure what a sample and a tick cost with 10,000 series and 20 live views.
bench-live:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/crates/metrics_live/bench
    snek fetch metrics_live
    snek rs emit metrics_live --out "$out/src"
    rustc --edition=2024 -C opt-level=3 -C codegen-units=1 --crate-type=lib --crate-name metrics_live "$out/src/lib.rs" --out-dir "$out"
    rustc --edition=2024 -C opt-level=3 tests/bench/live.rs --extern "metrics_live=$out/libmetrics_live.rlib" -o "$out/bench"
    "$out/bench"

# Measure the edge decoders from request bytes to authorized batches, including drop.
bench-ingest:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/bench-ingest
    for crate in metrics_prom metrics_otlp; do
        snek fetch "$crate"
        snek rs emit "$crate" --out "$out/$crate"
        rustc --edition=2024 -C opt-level=3 -C codegen-units=1 --crate-type=lib --crate-name "$crate" "$out/$crate/lib.rs" --out-dir "$out"
    done
    rustc --edition=2024 -C opt-level=3 tests/bench/ingest.rs --extern "metrics_prom=$out/libmetrics_prom.rlib" --extern "metrics_otlp=$out/libmetrics_otlp.rlib" -o "$out/bench"
    "$out/bench"

# Measure range evaluation and peak evaluator heap, excluding input preparation.
bench-promql:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/crates/metrics_promql/bench
    snek fetch metrics_promql
    snek rs emit metrics_promql --out "$out/src"
    rustc --edition=2024 -C opt-level=3 -C codegen-units=1 --crate-type=lib --crate-name metrics_promql "$out/src/lib.rs" --out-dir "$out"
    rustc --edition=2024 -C opt-level=3 tests/bench/promql.rs --extern "metrics_promql=$out/libmetrics_promql.rlib" -o "$out/bench"
    "$out/bench"

# Frozen native query, from the simulator's flushed blocks through the complete HTTP response.
bench-range:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/bench-range
    for crate in metrics_wire metrics_server_core; do
        snek fetch "$crate"
        snek rs emit "$crate" --out "$out/$crate"
        if [[ $crate == metrics_server_core ]]; then
            # Time the proven answer function separately from the store and HTTP wrapper.
            # Instrument only the disposable Rust benchmark build.
            dir=$out/$crate
            line=$(awk '$2 == "metrics_server_core::answer::answer" {print $1}' "$dir/mir.map")
            [[ $line =~ ^[0-9]+$ ]]
            awk -v line="$line" '
                { print }
                NR == line {
                    if ($0 !~ /[{]$/) exit 1
                    print "struct Timer(std::time::Instant);"
                    print "impl Drop for Timer { fn drop(&mut self) { eprintln!(\"answer + JSON {:?}\", self.0.elapsed()); } }"
                    print "let _timer = Timer(std::time::Instant::now());"
                }
            ' "$dir/mir.rs" > "$dir/timed.rs"
            mv "$dir/timed.rs" "$dir/mir.rs"
        fi
        rustc --edition=2024 -C opt-level=3 --crate-type=lib --crate-name "$crate" "$out/$crate/lib.rs" --out-dir "$out"
    done
    rustc --edition=2024 -C opt-level=3 tests/bench/range.rs --extern "metrics_wire=$out/libmetrics_wire.rlib" --extern "metrics_server_core=$out/libmetrics_server_core.rlib" -o "$out/bench"
    "$out/bench"
