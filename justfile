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
    snek fetch "$crate"
    snek rs emit "$crate" --out "$out/rs"
    rustc --edition=2024 --crate-type=lib --crate-name "$crate" "$out/rs/lib.rs" --out-dir "$out/rs"
    extra_externs=()
    if [[ "$crate" == metrics_ring ]]; then
        dep_out="$out/deps/metrics_otlp"
        snek fetch metrics_otlp
        snek rs emit metrics_otlp --out "$dep_out/rs"
        rustc --edition=2024 --crate-type=lib --crate-name metrics_otlp "$dep_out/rs/lib.rs" --out-dir "$dep_out/rs"
        extra_externs+=(--extern "metrics_otlp=$dep_out/rs/libmetrics_otlp.rlib")
    fi
    if [[ "$crate" == metrics_promql ]]; then
        for dependency in metrics_otlp metrics_ring; do
            dep_out="$out/deps/$dependency"
            snek fetch "$dependency"
            snek rs emit "$dependency" --out "$dep_out/rs"
            rustc --edition=2024 --crate-type=lib --crate-name "$dependency" "$dep_out/rs/lib.rs" --out-dir "$dep_out/rs"
            extra_externs+=(--extern "$dependency=$dep_out/rs/lib$dependency.rlib")
        done
    fi
    rustc --edition=2024 --test "tests/$base.rs" --extern "$crate=$out/rs/lib$crate.rlib" "${extra_externs[@]}" -o "$out/rs/test"
    rm -f "$out/parity.bin"
    "$out/rs/test"
    if [[ ${3:-} == --native-only ]]; then exit 0; fi
    snek js --out "$out/wasm32" ${3:+"$3"} "$crate"
    node "tests/$base.mjs"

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

# Measure bytes per sample and scan speed of blocks, compressed with zstd.
bench-block:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/crates/metrics_block/bench
    snek fetch metrics_block
    snek rs emit metrics_block --out "$out"
    rustc --edition=2024 -C opt-level=3 -C codegen-units=1 --crate-type=lib --crate-name metrics_block "$out/lib.rs" --out-dir "$out"
    rustc --edition=2024 -C opt-level=3 rattle/metrics_block/bench/block.rs --extern "metrics_block=$out/libmetrics_block.rlib" -o "$out/bench"
    "$out/bench"

# Measure what a sample and a tick cost with 10,000 series and 20 live views.
bench-live:
    #!/usr/bin/env bash
    set -euo pipefail
    out=.tmp/crates/metrics_live/bench
    snek fetch metrics_live
    snek rs emit metrics_live --out "$out"
    rustc --edition=2024 -C opt-level=3 -C codegen-units=1 --crate-type=lib --crate-name metrics_live "$out/lib.rs" --out-dir "$out"
    rustc --edition=2024 -C opt-level=3 rattle/metrics_live/bench/live.rs --extern "metrics_live=$out/libmetrics_live.rlib" -o "$out/bench"
    "$out/bench"
