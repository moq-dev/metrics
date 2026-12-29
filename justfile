set shell := ["sh", "-eu", "-c"]

default:
    @just --list

# Check quest links, formatting and workflows.
check:
    quest check
    quest test --tier gate --all --tag check

# Reprove and compare with the committed hashes on x86-64 or ARM64 Linux.
prove:
    snek prove --check

# Test the generated Rust and both web packages against the same contract.
test:
    snek fetch metrics_smoke
    snek rs emit metrics_smoke
    rustc --edition=2024 --crate-type=lib --crate-name metrics_smoke .tmp/generated/metrics_smoke/lib.rs --out-dir .tmp
    rustc --edition=2024 --test tests/smoke.rs --extern metrics_smoke=.tmp/libmetrics_smoke.rlib -o .tmp/smoke
    .tmp/smoke
    snek js metrics_smoke
    # mir2llvm checks every .rt hash, including the printers bundled into snek.
    mkdir -p .tmp/web/rattle
    ln -sfn "$PWD/rattle/metrics_smoke" "$RATTLE2/rattle/interpret" "$RATTLE2/rattle/mirtext" .tmp/web/rattle/
    mir2llvm-web .tmp/wasm32 .tmp/web/rattle/metrics_smoke
    node tests/smoke.mjs
    snek fetch metrics_core
    snek rs emit metrics_core
    rustc --edition=2024 --crate-type=lib --crate-name metrics_core .tmp/generated/metrics_core/lib.rs --out-dir .tmp
    rustc --edition=2024 --test tests/core.rs --extern metrics_core=.tmp/libmetrics_core.rlib -o .tmp/core
    .tmp/core
    snek js metrics_core
    ln -sfn "$PWD/rattle/metrics_core" .tmp/web/rattle/
    mir2llvm-web .tmp/wasm32 .tmp/web/rattle/metrics_core
    node tests/core.mjs
    snek fetch metrics_sketch
    snek rs emit metrics_sketch
    rustc --edition=2024 --crate-type=lib --crate-name metrics_sketch .tmp/generated/metrics_sketch/lib.rs --out-dir .tmp
    rustc --edition=2024 --test tests/sketch.rs --extern metrics_sketch=.tmp/libmetrics_sketch.rlib -o .tmp/sketch
    .tmp/sketch
    snek js metrics_sketch
    ln -sfn "$PWD/rattle/metrics_sketch" "$RATTLE2/rattle/interpret" "$RATTLE2/rattle/mirtext" .tmp/web/rattle/
    mir2llvm-web .tmp/wasm32 .tmp/web/rattle/metrics_sketch
    node tests/sketch.mjs
    snek fetch metrics_wire
    snek rs emit metrics_wire
    rustc --edition=2024 --crate-type=lib --crate-name metrics_wire .tmp/generated/metrics_wire/lib.rs --out-dir .tmp
    rustc --edition=2024 --test tests/metrics_wire.rs --extern metrics_wire=.tmp/libmetrics_wire.rlib -o .tmp/metrics_wire
    .tmp/metrics_wire
    snek js --include-tests metrics_wire
    ln -sfn "$PWD/rattle/metrics_wire" .tmp/web/rattle/metrics_wire
    mir2llvm-web .tmp/wasm32 .tmp/web/rattle/metrics_wire
    node tests/metrics_wire.mjs
    snek fetch metrics_ring
    snek rs emit metrics_ring
    rustc --edition=2024 --crate-type=lib --crate-name metrics_ring .tmp/generated/metrics_ring/lib.rs --out-dir .tmp
    rustc --edition=2024 --test tests/ring.rs --extern metrics_ring=.tmp/libmetrics_ring.rlib -o .tmp/ring
    .tmp/ring
    snek js --include-tests metrics_ring
    ln -sfn "$PWD/rattle/metrics_ring" "$PWD/rattle/metrics_wire" "$PWD/rattle/metrics_sketch" .tmp/web/rattle/
    mir2llvm-web .tmp/wasm32 .tmp/web/rattle/metrics_ring
    node tests/ring.mjs
    snek fetch metrics_query
    snek rs emit metrics_query
    rustc --edition=2024 --crate-type=lib --crate-name metrics_query .tmp/generated/metrics_query/lib.rs --out-dir .tmp
    rustc --edition=2024 --test tests/metrics_query.rs --extern metrics_query=.tmp/libmetrics_query.rlib -o .tmp/metrics_query
    .tmp/metrics_query
    snek js --include-tests metrics_query
    mkdir -p .tmp/web/rattle
    ln -sfn "$PWD/rattle/metrics_query" "$RATTLE2/rattle/interpret" "$RATTLE2/rattle/mirtext" .tmp/web/rattle/
    mir2llvm-web .tmp/wasm32 .tmp/web/rattle/metrics_query
    node tests/metrics_query.mjs

# Run checks affected by the diff. Pass --all for every gate check on this host or --no-cache to rerun cached tasks.
[positional-arguments]
ci *args:
    quest check
    quest test --tier gate "$@"
