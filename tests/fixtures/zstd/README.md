# Zstandard interoperability vectors

Each hex file holds a complete frame. The batch is [metrics_sdk_batch.hex](../metrics_sdk_batch.hex) with byte 21 incremented by one, giving the second request in the HTTPS deduplication test.

- Zstandard CLI 1.6.0 wrote `batch`, `medium` and `multi-block` from files containing 1, 2 and 1,024 copies of the batch using `zstd -3qc --no-check`. These model the old page writer, with one-, two- and four-byte content sizes.
- `wide-size` uses the compressed block from `batch` with a 128 KiB window, a four-byte dictionary ID of zero and an eight-byte content size. The reference CLI decoded it to the same batch.
- The same CLI wrote `stream` and `bomb` using `zstd -3qc` on stdin, respectively the batch and 1 MiB plus one byte of zeros. They carry checksums and omit the content size.
- `oversize` is a file of 64 MiB plus one byte of zeros compressed with `zstd -1qc --no-check`.
- The Rattle level 3 writer produced `encoded` from 1,024 copies of the batch. The Rust and wasm32 suites check these exact bytes. To refresh this vector after a codec change, first decode the binary frame through EOF with `nix shell nixpkgs#zstd --command zstd -dc frame.zst` and compare the output byte for byte to the input.
