#!/bin/sh
# Links the foreign half of the server. snek starts it with a clean environment, so flake.nix puts the compiler on PATH
# under a name of its own, which brings static musl, OpenSSL and zstd along.
set -eu
exec metrics-image-cc -std=gnu17 -O2 -Wall -Wextra -Werror -pthread -o "$1" \
    tests/image/rattle/metrics_server/native_ffi/seam.c \
    tests/image/.tmp/proofs/metrics_server.foreign/imports.o
