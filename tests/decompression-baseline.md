# Decompression baseline

Recorded before replacing the `zlib-rs`-backed inflater with a native decoder.

Generated: 2026-12-29 (UTC)

Environment: Linux x86-64, 12th Gen Intel(R) Core(TM) i5-12500H, 16 logical
CPUs, stable Rust 1.99.1, release profile (`opt-level = 3`, LTO, 1 codegen unit),
single-threaded decoding, 2 warm-up runs and 7 measured runs (median).

## Corpus and streams

Corpus: the same 24.0 MiB corpus as the fixture-tree benchmark — committed
`tests/benchmark-data` files plus two 4 MiB files each of text, mixed, and
deterministic pseudo-random data — concatenated into one 25,182,843-byte buffer
and compressed as a single raw DEFLATE stream at level 6.

| Stream | Compressor | Compressed bytes | Ratio |
|---|---|---:|---:|
| ffzip-stream | ffzip-rs 0.1.0 encoder (level 6) | 10,182,053 | 40.43% |
| zlib-rs-stream | flate2 1.1.11 with zlib-rs 0.6.9 backend (level 6) | 10,222,471 | 40.59% |

All decoders were verified to produce the exact 25,182,843-byte corpus.

## Results

MiB/s is decompressed output size divided by median wall time. Times are
end-to-end for one decode call (allocation included for one-shot APIs).

### ffzip-stream (10,182,053 bytes compressed → 25,182,843 bytes)

| Decoder | Median | Min | Max | MiB/s |
|---|---:|---:|---:|---:|
| ffzip-rs `decompress()` (`decompress_reader`, 128 KiB buffers) | 14.74 ms | 12.30 ms | 19.74 ms | 1629.0 |
| ffzip-rs `decompress_reader()` (128 KiB buffers) | 9.60 ms | 8.76 ms | 10.47 ms | 2502.2 |
| ffzip-rs `Decompressor::decode` loop | 7.20 ms | 6.73 ms | 8.41 ms | 3334.2 |
| zlib-rs `Inflate` one-shot (`Finish`) | 6.50 ms | 6.27 ms | 7.12 ms | 3694.0 |
| zlib-rs `Inflate` one-shot (`NoFlush`) | 7.45 ms | 6.62 ms | 8.41 ms | 3224.3 |
| **sirocco 0.4.3 `decompress()` one-shot** | **5.74 ms** | 5.22 ms | 6.10 ms | **4184.9** |
| sirocco 0.4.3 reused `Decoder` | 6.34 ms | 5.29 ms | 7.83 ms | 3787.0 |

### zlib-rs-stream (10,222,471 bytes compressed → 25,182,843 bytes)

| Decoder | Median | Min | Max | MiB/s |
|---|---:|---:|---:|---:|
| ffzip-rs `decompress()` (`decompress_reader`, 128 KiB buffers) | 13.41 ms | 11.91 ms | 13.63 ms | 1791.4 |
| ffzip-rs `decompress_reader()` (128 KiB buffers) | 8.18 ms | 7.79 ms | 8.37 ms | 2936.9 |
| ffzip-rs `Decompressor::decode` loop | 7.47 ms | 7.07 ms | 8.84 ms | 3214.2 |
| zlib-rs `Inflate` one-shot (`Finish`) | 7.85 ms | 6.82 ms | 8.12 ms | 3059.2 |
| zlib-rs `Inflate` one-shot (`NoFlush`) | 7.55 ms | 7.11 ms | 8.15 ms | 3181.3 |
| **sirocco 0.4.3 `decompress()` one-shot** | **5.34 ms** | 4.92 ms | 6.37 ms | **4495.2** |
| sirocco 0.4.3 reused `Decoder` | 6.12 ms | 5.30 ms | 7.11 ms | 3924.6 |

## Baseline takeaway

Current ffzip-rs decompression is a thin wrapper around `zlib-rs` inflate, so
its incremental core matches `zlib-rs` throughput (about 3.2–3.7 GiB/s on this
corpus). The public `decompress()` path is slower because of its 128 KiB
`decompress_reader` buffering loop. Sirocco 0.4.3 is the fastest measured
decoder at 4.18–4.50 GiB/s.

Target for the native decoder: beat sirocco on both streams and keep the
incremental, streaming, and bounded-memory APIs.

## Reproducing

The baseline harness is an external release-mode consumer built against this
checkout with:

- `ffzip-rs` path dependency
- `zlib-rs =0.6.9`
- `flate2 =1.1.11` (`zlib-rs` feature) for the reference compression stream
- `sirocco = 0.4.3`

Future benchmarks should keep this corpus and stream configuration so results
remain comparable.
