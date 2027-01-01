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

# Run the deterministic crash and HA simulator. METRICS_SIM_SEEDS defaults to
# 64 and can be set to 1000 (or more) for a deep sweep.
[positional-arguments]
sim seeds="":
    #!/usr/bin/env bash
    set -euo pipefail
    out=".tmp/crates/sim"
    rm -rf "$out"
    mkdir -p "$out/rs" "$out/deps"
    build_crate() {
        local crate=$1
        local destination="$out/deps/$crate"
        mkdir -p "$destination/rs"
        snek fetch "$crate"
        snek rs emit "$crate" --out "$destination/rs/src"
        rustc --edition=2024 --crate-type=lib --crate-name "$crate" "$destination/rs/src/lib.rs" --out-dir "$destination/rs" "${@:2}"
    }
    build_crate metrics_core
    build_crate metrics_alert --extern "metrics_core=$out/deps/metrics_core/rs/libmetrics_core.rlib"
    build_crate metrics_wire
    build_crate metrics_block
    snek fetch metrics_store
    snek rs emit metrics_store --out "$out/rs/src"
    rustc --edition=2024 --crate-type=lib --crate-name metrics_store "$out/rs/src/lib.rs" --out-dir "$out/rs" \
      --extern "metrics_wire=$out/deps/metrics_wire/rs/libmetrics_wire.rlib" \
      --extern "metrics_block=$out/deps/metrics_block/rs/libmetrics_block.rlib"
    rustc --edition=2024 --test tests/sim.rs -o "$out/test" \
      --extern "metrics_store=$out/rs/libmetrics_store.rlib" \
      --extern "metrics_alert=$out/deps/metrics_alert/rs/libmetrics_alert.rlib" \
      --extern "metrics_core=$out/deps/metrics_core/rs/libmetrics_core.rlib" \
      --extern "metrics_wire=$out/deps/metrics_wire/rs/libmetrics_wire.rlib" \
      --extern "metrics_block=$out/deps/metrics_block/rs/libmetrics_block.rlib" \
      -L dependency="$out/rs" -L dependency="$out/deps/metrics_alert/rs" \
      -L dependency="$out/deps/metrics_core/rs" -L dependency="$out/deps/metrics_wire/rs" \
      -L dependency="$out/deps/metrics_block/rs"
    METRICS_SIM_SEEDS="${1:-${METRICS_SIM_SEEDS:-64}}" "$out/test" --exact deterministic_crash_and_ha_sweep --nocapture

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
        if [[ -n ${3:-} ]]; then echo "metrics_server takes no test mode" >&2; exit 1; fi
        snek prove --o3 "$crate"
        mkdir -p "$out/rs"
        cp ".tmp/proofs/$crate" "$out/moq-metrics"
        rustc --edition=2024 --test "tests/$base.rs" -o "$out/rs/test"
        MOQ_METRICS_BIN="$out/moq-metrics" "$out/rs/test"
        MOQ_METRICS_BIN="$out/moq-metrics" node "tests/$base.mjs"
        exit 0
    fi
    snek fetch "$crate"
    # snek replaces its entire output directory. Keep rustc artifacts outside it.
    snek rs emit "$crate" --out "$out/rs/src"
    rustc --edition=2024 --crate-type=lib --crate-name "$crate" "$out/rs/src/lib.rs" --out-dir "$out/rs"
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
        rustc --edition=2024 --crate-type=lib --crate-name "$dependency" "$dep_out/rs/src/lib.rs" --out-dir "$dep_out/rs"
        extra_externs+=(--extern "$dependency=$dep_out/rs/lib$dependency.rlib")
    done
    rustc --edition=2024 --test "tests/$base.rs" --extern "$crate=$out/rs/lib$crate.rlib" "${extra_externs[@]}" -o "$out/rs/test"
    rm -f "$out/parity.bin"
    "$out/rs/test"
    if [[ ${3:-} == --native-only ]]; then exit 0; fi
    snek js --size --out "$out/wasm32" ${3:+"$3"} "$crate"
    node "tests/$base.mjs"
    if [[ "$crate" == metrics_sdk ]]; then
        # What ships has no cases to replay, so a suite that replays some tests another build.
        package="$out/wasm32"
        if [[ ${3:-} == --include-tests ]]; then
            package="$out/package"
            snek js --size --out "$package" "$crate"
        fi
        if ! diff -r js/metrics/generated "$package"; then
            echo "js/metrics/generated is stale. Run just generate-sdk and commit it" >&2
            exit 1
        fi
        npm ci --ignore-scripts --prefix js/metrics
        rm -rf js/metrics/dist
        tsc -p js/metrics/tsconfig.build.json
        tsc -p js/metrics/tsconfig.contract.json
        node js/metrics/test/metrics.mjs
    fi

# Replace the committed browser build of metrics_sdk, which test-crate compares with a new one.
generate-sdk:
    snek fetch metrics_sdk
    snek js --size --out js/metrics/generated metrics_sdk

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
    rustc --edition=2024 -C opt-level=3 rattle/metrics_block/bench/block.rs --extern "metrics_block=$out/libmetrics_block.rlib" -o "$out/bench"
    "$out/bench"

# Measure what a sample and a tick cost with 10,000 series and 20 live views.
bench-live:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/crates/metrics_live/bench
    snek fetch metrics_live
    snek rs emit metrics_live --out "$out/src"
    rustc --edition=2024 -C opt-level=3 -C codegen-units=1 --crate-type=lib --crate-name metrics_live "$out/src/lib.rs" --out-dir "$out"
    rustc --edition=2024 -C opt-level=3 rattle/metrics_live/bench/live.rs --extern "metrics_live=$out/libmetrics_live.rlib" -o "$out/bench"
    "$out/bench"
