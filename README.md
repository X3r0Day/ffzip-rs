# ffzip-rs

A Rust library for DEFLATE compression, zlib and gzip streams, and ZIP archives.

The compressor uses FFZIP's own encoder. Decompression uses zlib-rs directly.
Applications can use the crate without a flate2 wrapper.

## Installation

Add the local checkout to Cargo.toml:

```toml
[dependencies]
ffzip-rs = { path = "../ffzip-rs" }
```

The default features include the ZIP archive API. For raw DEFLATE, zlib and
gzip without ZIP file handling:

```toml
[dependencies]
ffzip-rs = { path = "../ffzip-rs", default-features = false }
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

The output limit in `decompress` is mandatory. It bounds the decoded size and
prevents unbounded output allocation. The function accepts exactly one stream
and rejects truncation and trailing data.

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
byte of lookahead to identify the last chunk. It writes compressed fragments
as soon as they are complete. Both the reader and writer can be files, memory
buffers or other implementations of the standard I/O traits.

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

FFZIP resets the compression dictionary at each 1 MiB boundary. It therefore
provides bounded-memory bulk streaming and independent chunk compression, not
an arbitrary-incremental zlib-compatible compression state machine.
`EncoderWriter::flush()` flushes the underlying writer; it does not emit a
partial pending chunk. `finish()` writes the remaining chunk and the trailer.

The decoder is incremental and can read ordinary DEFLATE streams whose
backreferences cross block boundaries. Preset dictionaries and concatenated gzip
members are not supported by the convenience decoding API.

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

Large archive members are split into independent 1 MiB chunks. A local-header
extra field (`0xCAFE`) stores their compressed lengths for parallel extraction.
Other ZIP readers ignore the extra field and read the member as a standard
DEFLATE stream. Small files are batched independently, and archive order does
not depend on worker completion order.

Store (method 0), DEFLATE (method 8) and ZIP64 are supported. Encrypted and
multi-disk archives are not supported. Extraction validates paths, rejects
symlinks, and stages each file until its size and CRC-32 have been checked.

## Benchmark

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

## License

Apache-2.0. See [LICENSE](LICENSE).
