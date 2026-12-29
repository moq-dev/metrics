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

# Pass --include-tests for interpreter replay, or --native-only to skip both web targets.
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
    rustc --edition=2024 --test "tests/$base.rs" --extern "$crate=$out/rs/lib$crate.rlib" -o "$out/rs/test"
    "$out/rs/test"
    if [[ ${3:-} == --native-only ]]; then exit 0; fi
    snek js --out "$out/js" ${3:+"$3"} "$crate"
    node tests/crates.mjs "$crate"
    mir2llvm-web "$out/wasm32" "$out/web/rattle/$crate"
    node "tests/$base.mjs"

# Run checks affected by the diff. Pass --all for every gate check on this host or --no-cache to rerun cached tasks.
[positional-arguments]
ci *args:
    quest check
    quest test --tier gate "$@"
