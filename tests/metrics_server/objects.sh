#!/usr/bin/env bash
# Compile the production disk, syscall and confinement modules with a test-only
# main. No test operation (especially prefix deletion) is a server command.
set -euo pipefail
work=$(mktemp -d "$PWD/.tmp/objects.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cp -R snek.toml rattle "$work/"
cp tests/metrics_server/objects.rt "$work/rattle/metrics_server/src/"
# Keep every production module so the exact production syscall allowlist is checked.
sed -e '/^fn main() -> u8 {/a\    if given().is_none() { return objects::test(); }' \
    -e '/^    let ready = upkeep::now()/i\    objects::populate(&store, &data).map_err(|e| refused("cannot load test samples: ", e))?;' \
    rattle/metrics_server/src/main.rt >"$work/rattle/metrics_server/src/main.rt"
echo 'mod objects;' >>"$work/rattle/metrics_server/src/main.rt"
fixture="$PWD/.tmp/crates/metrics_server/fixture"
cd "$work"
# snek enumerates the foreign image inputs with git ls-files.
git init -q
git add snek.toml rattle
snek prove --o3 metrics_server
cp .tmp/proofs/metrics_server "$fixture"
mkdir -p data/log data/blocks/a/raw data/blocks/ab/raw certs
printf stale >data/log/checkpoint.tmp
printf partial >data/blocks/a/raw/00000000000000000000.tmp
printf ignored >data/blocks/a/raw/other.tmp
printf intact >data/blocks/ab/raw/keep.blk
ln -s ../../ab/raw/keep.blk data/blocks/a/raw/link.blk
ln -s ab data/blocks/alias
.tmp/proofs/metrics_server
test -L data/blocks/a/raw/link.blk
test -L data/blocks/alias
test "$(cat data/blocks/ab/raw/keep.blk)" = intact
test "$(cat data/blocks/a/raw/other.tmp)" = ignored
test ! -e data/blocks/a/raw/00000000000000000000.tmp
echo "confined log and object tests passed"

# Count from the actual single-threaded trace, so an extra startup call cannot
# redirect a fault from the log to an unrelated directory or descriptor.
append() {
    local name=$1
    shift
    mkdir -p "$name/data/append" "$name/certs"
    (
        cd "$name"
        strace -y -o trace -e trace=openat,fsync,write,fdatasync "$@" ../.tmp/proofs/metrics_server >output
    )
}
append control
for call in openat fsync write fdatasync; do
    at=$(awk -v call="$call" '
		$0 ~ ("^" call "\\(") { count++ }
		/^openat\(.*\.log".*O_APPEND/ { in_append = 1 }
		in_append && $0 ~ ("^" call "\\(") { print count; exit }
	' control/trace)
    test -n "$at"
    append "$call" -e "inject=$call:error=EIO:when=$at"
    grep -q "^$call(.*EIO.*INJECTED" "$call/trace"
    grep -q 'aborted and retried' "$call/output"
    test -s "$call/data/append/log/00000000000000000001.log"
done
echo "confined append fault tests passed"
