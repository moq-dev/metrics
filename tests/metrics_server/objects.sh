#!/usr/bin/env bash
# Compile the production disk, syscall and confinement modules with a test-only
# main. No test operation (especially prefix deletion) is a server command.
set -euo pipefail
work=$(mktemp -d "$PWD/.tmp/objects.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cp -R snek.toml rattle "$work/"
cp tests/metrics_server/objects.rt "$work/rattle/metrics_server/src/"
cat tests/metrics_server/pins.rt >>"$work/rattle/metrics_server/src/store.rt"
# The fixture can stop a dispatched ingest at a FIFO while the real socket
# worker fills the queue. Trace both sides without relying on TLS timings.
sed -i '/let result = crate::serve::ingest/i\                crate::tell::tell(&["dispatch ", emitter.as_deref().unwrap_or("")]);\n                if emitter.as_deref() == Some("hold") { shared.store.objects().read("hold/raw/writer.blk", metrics_store::ByteRange::Suffix(1)).ok(); }' "$work/rattle/metrics_server/src/jobs.rt"
sed -i '/if shared.writes.submit/s/return Ok(None);/crate::tell::tell(\&["enqueue ", request.emitter.unwrap_or("")]); return Ok(None);/' "$work/rattle/metrics_server/src/serve.rt"
# Keep every production module so the exact production syscall allowlist is checked.
sed -e '/^fn main() -> u8 {/a\    if given().is_none() { return objects::test(); }' \
    -e 's/let config = ServerConfig::read/let mut config = ServerConfig::read/' \
    -e '/^    let Ok(signals) = Signals::new/i\    if config.data_dir.as_str().ends_with("/tiny") { config.store.max_requests = 1; }' \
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

expiry() {
    local name=$1
    shift
    mkdir -p "$name/data/expiry" "$name/certs"
    (
        cd "$name"
        strace -y -o trace -e trace=openat,write,fsync,unlinkat "$@" ../.tmp/proofs/metrics_server >output
    )
}
expiry reference
grep -q 'refused all three expired tiers' reference/output
record=reference/data/expiry/blocks/soak0/expired
test "$(stat -c %s "$record")" = 8192
test "$(stat -c %b "$record")" -ge 16
for call in write fsync; do
    at=$(awk -v call="$call" '
        $0 ~ ("^" call "\\(") { count++ }
        /^write\(.*\/expired>/ { writing = 1 }
        writing && $0 ~ ("^" call "\\(") && /\/expired>/ { print count; exit }
    ' reference/trace)
    test -n "$at"
    expiry "failed-$call" -e "inject=$call:error=EIO:when=$at"
    grep -q 'errno 5 deleted nothing' "failed-$call/output"
done
# The next rollup cannot allocate. Its raw predecessor can still release
# space by overwriting the preallocated record before its first unlink.
at=$(awk '
    /^write\(/ { count++ }
    /before expiry/ { began = 1 }
    began && /^write\(.*\/1m\/.*\.tmp>/ { print count; exit }
' reference/trace)
test -n "$at"
expiry full -e "inject=write:error=ENOSPC:when=$at"
grep -q 'errno 28 freed space' full/output
awk '
    /^write\(.*\/expired>/ && / = 4096$/ { written = 1 }
    /^fsync\(.*\/expired>/ && / = 0$/ && written { durable = 1 }
    /^unlinkat\(.*\.blk"/ { if (!durable) exit 1; removed++ }
    END { if (!removed) exit 1 }
' full/trace
echo "confined expiry and full-disk tests passed"

mkdir -p pins/data/pins pins/certs
(cd pins && ../.tmp/proofs/metrics_server)
echo "independent detached reader pins passed"
