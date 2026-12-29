# Library API validation

Date: 2026-12-29. Candidate: library API commit `cb07081` (tested at `8a3f542`).
Reference: previously accepted tiled DEFLATE implementation, integrated in
`ce69793`. These tests compare the API integration against that implementation,
not against the older original repository or zlib-rs.

## Compression output

The complete Silesia compression corpus was used: 12 files, 211,938,580 input
bytes. The SHA-256 of the source `silesia.zip` was verified:

```text
0626e25f45c0ffb5dc801f13b7c82a3b75743ba07e3a71835a41e3d9f63c77af
```

Both versions ran at level 9 with one requested ZIP worker. The raw API used
`CompressionLevel::BEST`, `Format::Raw` and the default 1 MiB chunk size.

| Metric | Reference ZIP | Candidate ZIP |
| --- | ---: | ---: |
| DEFLATE payload bytes | 67,263,881 | 67,263,881 |
| Total ZIP archive bytes | 67,267,469 | 67,267,469 |
| Payload/input ratio | 31.74% | 31.74% |

- All 12 ZIP archives were byte-for-byte identical, including their metadata.
- Each of the 12 raw API outputs was byte-for-byte identical to the corresponding
  ZIP method-8 payload. Total payload and archive size change: 0 bytes.
- For the 24 reference and candidate archives, Python's independent ZIP and zlib
  readers validated CRCs, full decompression and the original input bytes.
- All 414 independently inflated chunk segments (207 per implementation) matched
  their corresponding input slices. Stream boundaries, end-of-stream flags and
  absence of unconsumed or trailing bytes were checked.
- The candidate's native ZIP extraction, requesting four workers, restored all
  12 files exactly. All 96 timed pilot archives and 144 timed isolated-consumer
  outputs also matched the expected SHA-256.

## Benchmark environment

Linux x86-64 cloud host (AMD EPYC 9V74), Rust 1.101.0. Both harnesses ran
sequentially, pinned to logical CPU 2. Release profiles: optimization level 3,
LTO enabled, one codegen unit. Four timed trials per file and implementation
were performed after the output validation pass. Rust's `Instant` measured
the compression call, including input/output work; CPU time is the child
process user plus system time, including process overhead. SHA-256 checks were
outside the measured interval.

Times below are milliseconds. Each file row is the median of four observations;
the total sums the unrounded per-file medians. Throughput ratios are reference
time divided by candidate time for the same input: above 1 is faster.

### Pilot: both libraries linked into one executable

The original and new library were linked together under different Cargo package
names. The 96 timed archives cover both implementations, with identical inputs
and output SHA-256.

| File | Reference wall | Candidate wall | Reference CPU | Candidate CPU |
| --- | ---: | ---: | ---: | ---: |
| dickens | 486.21 | 511.65 | 488.02 | 487.80 |
| mozilla | 1901.67 | 2159.47 | 1871.53 | 2139.70 |
| mr | 417.19 | 500.84 | 419.84 | 468.46 |
| nci | 724.85 | 729.36 | 726.09 | 712.58 |
| ooffice | 280.35 | 251.09 | 282.25 | 252.70 |
| osdb | 255.36 | 297.70 | 257.01 | 290.64 |
| reymont | 313.31 | 363.36 | 315.10 | 364.82 |
| samba | 562.90 | 579.35 | 541.99 | 581.74 |
| sao | 360.72 | 406.50 | 361.77 | 405.13 |
| webster | 1355.19 | 1579.91 | 1353.63 | 1547.53 |
| x-ray | 336.32 | 398.65 | 338.13 | 393.19 |
| xml | 116.03 | 118.86 | 118.44 | 120.58 |
| **Total** | 7110.11 | 7896.73 | 7073.81 | 7764.88 |

| Corpus round | Reference (s) | Candidate (s) | ZIP throughput ratio |
| --- | ---: | ---: | ---: |
| 1 | 7.335 | 8.827 | 0.8309 |
| 2 | 6.835 | 7.440 | 0.9186 |
| 3 | 7.082 | 7.257 | 0.9759 |
| 4 | 8.259 | 8.558 | 0.9650 |

Aggregate throughput ratio: **0.9004**, or 9.96% lower. CPU-time ratio:
0.9110. Paired geometric mean of all 48 file/round wall-time ratios: 0.9370
(15/48 pairs faster); CPU-time ratios: 0.9489 (14/48 faster).

The pilot is affected by a run-order confounder: reversing file traversal and
flipping implementation order both change parity. With 12 files, these changes
cancel and every file retains the same first implementation across rounds.
The two differently named crates also share a link unit. This result shows a
deficit in that build configuration but cannot isolate the overhead of the
library API itself.

### Isolated consumers: separate executable per implementation

The two ZIP consumers contain identical main functions that call the same ZIP
API, link a crate named `ffzip-rs`, and differ only in the library dependency.
The third consumer links the candidate with default features disabled and
calls the native raw `Compressor::compress_reader` API with a 128 KiB buffered
output writer. It writes the DEFLATE payload rather than a ZIP archive.
All 144 outputs were checked against the expected SHA-256.

| File | Reference ZIP wall | Candidate ZIP wall | Candidate raw wall | Reference ZIP CPU | Candidate ZIP CPU | Candidate raw CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| dickens | 437.85 | 430.96 | 415.91 | 436.79 | 432.68 | 419.66 |
| mozilla | 1694.80 | 1526.88 | 1721.28 | 1668.90 | 1519.23 | 1698.90 |
| mr | 396.35 | 352.63 | 374.89 | 393.99 | 354.06 | 377.55 |
| nci | 633.42 | 802.92 | 647.36 | 635.26 | 789.93 | 649.76 |
| ooffice | 338.93 | 348.31 | 329.13 | 333.91 | 350.20 | 332.69 |
| osdb | 317.69 | 268.77 | 255.69 | 315.84 | 270.40 | 258.31 |
| reymont | 390.45 | 393.51 | 360.98 | 392.59 | 396.43 | 362.84 |
| samba | 528.67 | 649.89 | 616.74 | 532.81 | 630.66 | 610.64 |
| sao | 405.71 | 457.40 | 461.63 | 407.44 | 453.64 | 455.64 |
| webster | 1386.00 | 1386.56 | 1532.74 | 1372.95 | 1362.63 | 1514.76 |
| x-ray | 425.28 | 380.87 | 381.09 | 403.44 | 383.05 | 383.87 |
| xml | 102.07 | 110.75 | 108.06 | 104.00 | 112.83 | 111.03 |
| **Total** | 7057.22 | 7109.45 | 7205.52 | 6997.92 | 7055.74 | 7175.65 |

| Corpus round | Reference ZIP (s) | Candidate ZIP (s) | Candidate raw (s) | ZIP throughput ratio |
| --- | ---: | ---: | ---: | ---: |
| 1 | 6.885 | 6.882 | 7.319 | 1.0004 |
| 2 | 7.621 | 7.284 | 7.658 | 1.0464 |
| 3 | 7.094 | 7.272 | 6.564 | 0.9754 |
| 4 | 7.289 | 7.262 | 7.172 | 1.0037 |

Aggregate ZIP throughput ratio: **0.9927**, or 0.73% lower. CPU-time ratio:
0.9918, or 0.82% lower. Paired geometric mean across the 48 matched file/round
wall-time ratios: 1.0083 (26/48 pairs faster); CPU-time ratios: 1.0033
(24/48 faster).

The isolated ZIP results are closer to the expected downstream integration
configuration. Per-round throughput varies from 2.46% below to 4.64% above
the reference. Differences of this magnitude cannot establish equivalence or
an improvement without further controlled testing. The earlier pilot deficit
should not be dismissed as a verified compiler or code-layout effect.

The raw consumer's times are reported separately because it does not perform
the same ZIP framing, checksum and archive handling work. They are not a
like-for-like measurement of the old and new raw encoders.

## Scope and limitations

The output tests establish exact compression equivalence for the complete
Silesia corpus at level 9 and the normal, no-explicit-flush compression paths.
The speed measurements are consistent with near-parity in separate consumer
builds, but do not establish a strict no-regression guarantee. The cloud CPU,
only four repetitions and incomplete per-file order counterbalancing limit
the conclusion. Further testing should use balanced run orders, more
repetitions and a predefined practical performance tolerance on the target
hardware.

These measurements do not compare this candidate's throughput to zlib-rs or
Sirocco and do not benchmark zlib/gzip framing, all levels, explicit-flush
latency or parallel scaling. The final explicit-flush Writer API correction is outside the measured
compression paths. Its eight release integration tests passed both with and
without the ZIP feature; the tests include prefix decoding after flush, empty
and repeated flushes, and exact no-flush output.

## Reproduction and evidence

The external validation harnesses and their artifacts use the following layout
relative to the validation workspace:

- `round2/tiled-integrated-validation/tiled/`: accepted reference source and manifest.
- `baseline-production/`: identical reference Rust source with the original
  production package identity and dependencies.
- `compare/`, `consumer-old/`, `consumer-new/`, `consumer-raw/`: Cargo harnesses
  with release profiles and lockfiles; candidate dependency points to `repo/`.
- `validation/results/proof.json`: per-file byte counts, SHA-256 values, chunk
  counts and verification outcomes.
- `validation/results/timing.csv` and `validation/results/summary.json`:
  pilot samples and aggregate results.
- `validation/separate-results/timing.csv` and
  `validation/separate-results/summary.json`: isolated consumer samples and
  aggregate results.

With the verified Silesia archive extracted into `corpus/files/`, and the
reference/candidate source and validation harnesses in that layout:

```sh
cargo build --release --locked --manifest-path compare/Cargo.toml
python3 validation/verify_and_benchmark.py \
  --binary compare/target/release/ffzip-api-validation \
  --corpus corpus/files --out validation/results --rounds 4

for h in consumer-old consumer-new consumer-raw; do
  cargo build --release --locked --manifest-path "$h/Cargo.toml"
done
python3 validation/separate_consumers.py \
  --old consumer-old/target/release/ffzip-consumer \
  --new consumer-new/target/release/ffzip-consumer \
  --raw consumer-raw/target/release/ffzip-raw-consumer \
  --corpus corpus/files --proof validation/results/proof.json \
  --out validation/separate-results --rounds 4
```

The scripts require Python 3 and its standard library, a Linux CPU affinity
interface and the supplied Rust executable harnesses.
