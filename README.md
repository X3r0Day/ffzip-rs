# ffzip-rs

[![Tests](https://github.com/X3r0Day/ffzip-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/X3r0Day/ffzip-rs/actions/workflows/ci.yml)
[![Documentation](https://github.com/X3r0Day/ffzip-rs/actions/workflows/pages.yml/badge.svg)](https://github.com/X3r0Day/ffzip-rs/actions/workflows/pages.yml)
[![License: Apache 2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

A Rust library for DEFLATE compression, zlib and gzip streams, and ZIP archives.

The compressor uses FFZIP's own encoder. Decompression uses zlib-rs directly.
Applications can use the crate without a flate2 wrapper.

## Installation

Add the crate from Git:

```toml
[dependencies]
ffzip-rs = { git = "https://github.com/X3r0Day/ffzip-rs" }
```

Or reference a local checkout:

```toml
[dependencies]
ffzip-rs = { path = "../ffzip-rs" }
```

The default features include the ZIP archive API. For raw DEFLATE, zlib and
gzip without ZIP file handling:

```toml
[dependencies]
ffzip-rs = { git = "https://github.com/X3r0Day/ffzip-rs", default-features = false }
```

The crate uses Rust edition 2024. Enable release optimization when benchmarking
or distributing a consumer application.

## Compress and decompress bytes

```rust
use ffzip_rs::deflate::{compress, decompress, CompressionLevel, Format};

fn main() -> Result<(), ffzip_rs::deflate::Error> {
    let input = b"Example input. Example input.";
    let encoded = compress(input, CompressionLevel::BEST, Format::Raw)?;
    let decoded = decompress(&encoded, Format::Raw, input.len() as u64)?;

    assert_eq!(decoded, input);
    Ok(())
}
```

`Format` selects the stream wrapper.

| Format | Specification | Integrity |
|---|---|---|
| `Raw` | RFC 1951 DEFLATE | None |
| `Zlib` | RFC 1950 | Adler-32 |
| `Gzip` | RFC 1952, one member | CRC-32 and input size |

Levels range from 0 (stored blocks) to 9. `CompressionLevel::new(n)` validates
a numeric level. The default level is 6.

The output limit in `decompress` is mandatory. It bounds the number of decoded
bytes. The function accepts exactly one stream and rejects truncation and
trailing data.

## Reuse the compressor

Repeated calls to a `Compressor` reuse its matching and token buffers.

```rust
use ffzip_rs::deflate::{Compressor, CompressionLevel, Format};

fn main() -> Result<(), ffzip_rs::deflate::Error> {
    let mut encoder = Compressor::new(CompressionLevel::BEST);
    let first = encoder.compress(b"first input", Format::Raw)?;
    let second = encoder.compress(b"second input", Format::Raw)?;
    assert!(!first.is_empty() && !second.is_empty());
    Ok(())
}
```

A compressor is mutable. Use one instance per worker rather than sharing it
between simultaneous calls.

## Reader and writer APIs

`compress_reader` reads arbitrary-sized input into 1 MiB chunks, using one
byte of lookahead to identify the last chunk before writing each fragment.
Both the reader and writer can be files, memory buffers or other
implementations of the standard I/O traits.

```rust,no_run
use std::fs::File;
use std::io::{BufWriter, Write};
use ffzip_rs::deflate::{Compressor, CompressionLevel, Format};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = File::open("input.txt")?;
    let mut output = BufWriter::new(File::create("input.txt.gz")?);
    let mut encoder = Compressor::new(CompressionLevel::BEST);

    let stats = encoder.compress_reader(input, &mut output, Format::Gzip)?;
    output.flush()?;
    println!("{} -> {} bytes", stats.input_bytes, stats.output_bytes);
    Ok(())
}
```

Use `EncoderWriter` when integrating a compressor into an existing writer-based
pipeline. Call `finish` explicitly.

```rust
use std::io::Write;
use ffzip_rs::deflate::{EncoderWriter, CompressionLevel, Format};

fn main() -> std::io::Result<()> {
    let mut writer = EncoderWriter::new(Vec::new(), CompressionLevel::DEFAULT, Format::Zlib)?;
    writer.write_all(b"first write")?;
    writer.write_all(b"second write")?;
    let encoded = writer.finish()?;
    assert!(!encoded.is_empty());
    Ok(())
}
```

The low-level `Compressor::compress_chunk(input, last)` method accepts at most
1 MiB and produces raw DEFLATE. Non-final fragments are byte-aligned; concatenate
them in order and mark only the final fragment with `last = true`. This API makes
it possible to parallelize compression without adding a second compressor or
framing each chunk separately.

For incremental decoding, `Decompressor::decode` reports consumed input,
produced output and stream completion. The high-level `decompress_reader`
function provides bounded buffers and an explicit output limit.

### Streaming semantics

Without explicit flushes, FFZIP compresses independent 1 MiB chunks and
resets the matching history at each boundary. Both `compress_reader` and
ordinary `EncoderWriter` writes followed by `finish()` preserve these
boundaries regardless of input read or write sizes.

`EncoderWriter::flush()` emits pending input as a non-final DEFLATE fragment,
then flushes the underlying writer. The pending bytes are available to an
incremental decoder without waiting for more input. An empty or repeated
flush adds no DEFLATE blocks. Each emitted fragment resets matching history,
so frequent flushes may reduce the compression ratio. Without an explicit
flush, even a full chunk is held until another input byte or `finish()`
establishes whether it is final. `finish()` writes the final block and trailer.

This is bounded-memory streaming with independent matching windows, not
zlib's persistent compression state across flushes.

The decoder is incremental and can read ordinary DEFLATE streams whose
backreferences cross block boundaries. Preset dictionaries and concatenated gzip
members are not supported by the convenience decoding API.
`decompress_reader` checks for EOF after the stream trailer. For a framed
message on a long-lived connection, bound the reader with `Read::take` or use
`Decompressor::decode` and retain unused input.

## ZIP archives

The existing archive functions remain available with the default feature.

```rust,no_run
fn main() -> Result<(), ffzip_rs::Error> {
    ffzip_rs::compress("backup.zip", &["notes.txt", "photos"], 4, 6)?;
    ffzip_rs::extract("backup.zip", "restored", 4)?;
    Ok(())
}
```

The arguments are archive path, input paths, worker count and compression
level for creation; archive path, output directory and worker count for
extraction. A worker count of zero behaves as one. Level 0 stores files.
Creation truncates an existing destination archive; a later failure can leave
a partial archive.

Large archive members are split into independent 1 MiB chunks. For compressed
members whose chunk table fits the local extra field, field `0xCAFE` stores
their compressed lengths for parallel extraction. Other ZIP readers ignore
this field and read the member as a standard DEFLATE stream. Stored members
and entries without a valid chunk table do not use indexed per-chunk
extraction. Small files are batched independently, and archive order does not
depend on worker completion order.

Store (method 0), DEFLATE (method 8) and ZIP64 are supported. Encrypted and
multi-disk archives are not supported. Extraction validates paths, rejects
symlinks, and stages each file until its size and CRC-32 have been checked.

## Benchmark

### Compression vs. zlib-rs

Level 9, single worker, Silesia corpus (12 files, 211,938,580 bytes).
Both compressors used independent 1 MiB chunks. Throughput is derived from
the sum of the median end-to-end ZIP times per file across four paired runs.

| Encoder | Throughput | DEFLATE payload |
|---|---:|---:|
| FFZIP | 25.67 MiB/s | 67,263,881 B |
| zlib-rs 0.6.9 | 15.94 MiB/s | 67,751,674 B |

On this workload, FFZIP measured 61.1% higher throughput and a 0.72% smaller
payload. The result is for ZIP compression, not streaming flush latency or
all possible inputs. The reference's I/O pipeline differs from FFZIP's.

### Library API validation

The library API was tested against the optimized ZIP implementation above.
All 12 Silesia files produced byte-identical ZIP archives and raw DEFLATE
payloads totaling 67,263,881 bytes. This validates compression size without
explicit flushes.

Separately linked release-mode consumers were timed on one CPU, at level 9,
with four rounds and rotated run order. Times are sums of per-file medians.

| Consumer | Wall time |
|---|---:|
| ZIP API before the library changes | 7.057 s |
| ZIP API after the library changes | 7.109 s |
| Raw DEFLATE reader, without the `zip` feature | 7.206 s |

The new ZIP API measured 0.74% lower aggregate throughput. Full-corpus rounds
ranged from 2.5% slower to 4.6% faster; the geometric mean of paired per-file
throughput ratios was 0.83% higher. No clear systematic change was observed,
but these measurements do not establish exact performance parity. Raw DEFLATE
uses a different I/O path and is not a like-for-like ZIP comparison.

An earlier test with both library versions linked into one executable showed
roughly 10% lower throughput. That test could not isolate run-order and linked
code-layout effects; the separate consumer test controls those differences
more directly.

See [library validation](tests/library-validation.md) for per-file results,
verification and reproduction instructions.

The earlier fixture-tree benchmark remains in
[tests/benchmark-report.md](tests/benchmark-report.md). To run it:

```sh
cargo test --release --test benchmark -- --ignored --nocapture
```

## Development

```sh
cargo test --locked
cargo test --locked --no-default-features --lib --test deflate_api
cargo doc --locked --no-deps
```

See the [API reference](https://x3r0day.github.io/ffzip-rs/ffzip_rs/),
[architecture documentation](src/how_it_works.rs), and
[ffzip-tools](https://github.com/X3r0Day/ffzip-tools) for a command-line
interface. Flate2 is used only as a development dependency in compatibility tests
and the legacy benchmark; it is not part of the runtime dependency graph.

## Project links

- [Changelog](CHANGELOG.md)
- [Contributing](CONTRIBUTING.md)
- [Code of Conduct](CODE_OF_CONDUCT.md)
- [Security policy](SECURITY.md)
- [Third-party notices](THIRD_PARTY_NOTICES.md)

## License

Apache-2.0. See [LICENSE](LICENSE).
