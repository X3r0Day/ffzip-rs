<p align="center">
  <img src="https://raw.githubusercontent.com/X3r0Day/ffzip-rs/master/assets/ffzip-banner-fz.png" alt="ffzip-rs banner" width="100%">
</p>

<h1 align="center">ffzip-rs</h1>

<p align="center">
  <strong>Native DEFLATE compression, zlib/gzip streams, and parallel ZIP archives in Rust.</strong>
</p>

<p align="center">
  <a href="https://crates.io/crates/ffzip-rs">
    <img src="https://img.shields.io/crates/v/ffzip-rs.svg" alt="crates.io version" />
  </a>
  <a href="https://docs.rs/ffzip-rs">
    <img src="https://img.shields.io/docsrs/ffzip-rs.svg" alt="docs.rs documentation" />
  </a>
  <a href="https://github.com/X3r0Day/ffzip-rs/actions/workflows/ci.yml">
    <img src="https://github.com/X3r0Day/ffzip-rs/actions/workflows/ci.yml/badge.svg" alt="Tests" />
  </a>
  <a href="https://github.com/X3r0Day/ffzip-rs/actions/workflows/pages.yml">
    <img src="https://github.com/X3r0Day/ffzip-rs/actions/workflows/pages.yml/badge.svg" alt="Documentation" />
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License: Apache-2.0" />
  </a>
  <a href="https://www.rust-lang.org/">
    <img src="https://img.shields.io/badge/rust-stable%20%C2%B7%20edition%202024-orange.svg" alt="Rust: stable, edition 2024" />
  </a>
  <img src="https://img.shields.io/badge/interface-library-informational.svg" alt="Interface: library" />
</p>

`ffzip-rs` is a Rust library for DEFLATE compression and ZIP archives. Both
compression and decompression use the crate's own portable Rust code and emit or
read raw DEFLATE (RFC 1951), zlib (RFC 1950), and single-member gzip (RFC 1952)
streams. Applications do not carry a runtime `flate2` or `zlib-rs` dependency.

The default `zip` feature adds parallel archive creation and extraction with
Store, DEFLATE, and ZIP64 support; disabling default features leaves a standalone
DEFLATE API. Streaming readers, writers, and incremental decoders keep memory
bounded, and compressed output is independent of read and write sizes.

## Contents

- [Highlights](#highlights)
- [Quick start](#quick-start)
- [Compression and decompression](#compression-and-decompression)
- [Streaming](#streaming)
- [ZIP archives](#zip-archives)
- [Benchmarks](#benchmarks)
- [Compatibility and limitations](#compatibility-and-limitations)
- [Architecture](#architecture)
- [Error handling](#error-handling)
- [FAQ](#faq)
- [Development](#development)
- [Project links](#project-links)
- [License](#license)

## Highlights

- **Own DEFLATE encoder.** Raw DEFLATE, zlib, and single-member gzip framing with
  integrity trailers (Adler-32 for zlib, CRC-32 and input size for gzip), and
  compression levels `0` (stored) through `9` (default `6`).
- **Native decoder, no runtime `flate2` or `zlib-rs`.** Compression and
  decompression are implemented in this crate. The codec core is portable Rust
  with no architecture-specific intrinsics; Adler-32 and CRC-32 use
  runtime-selected implementations with portable fallbacks. `flate2` and
  `zlib-rs` appear only as development dependencies for compatibility tests and
  benchmarks.
- **Reusable, bounded-memory streaming.** `Compressor` retains its matching and
  token buffers across calls; `compress_reader`, `compress_to`, `EncoderWriter`,
  `Decompressor`, and `decompress_reader` operate in 1 MiB chunks and fixed
  decode buffers. `compress_chunk` exposes the same encoder for parallelizing
  independent chunks.
- **zlib-style streaming and flush modes.** `Inflate` / `InflateFlush` and
  `Deflate` / `DeflateFlush` provide pause, stop, resume, and `NoFlush` /
  `PartialFlush` / `SyncFlush` / `FullFlush` / `Block` / `Finish` / `Trees` /
  `SyncFlush` semantics with persistent 32 KiB history, plus `DecoderReader` and
  `DeflateWriter` I/O adapters.
- **Deterministic output.** Stream bytes do not depend on reader read sizes or
  writer write sizes; ZIP archive bytes do not depend on worker count.
- **Explicit bounds and validation on decode.** `decompress` and
  `decompress_reader` require a maximum output size and reject truncated streams
  and trailing data.
- **Parallel ZIP archives (default `zip` feature).** Create and extract archives
  with Store (method 0), DEFLATE (method 8), and ZIP64 support.
- **Indexed large-member extraction.** Members larger than 1 MiB are compressed
  as independent 1 MiB chunks; when the chunk table fits, extra field `0xCAFE`
  lets `ffzip-rs` inflate chunks in parallel while other ZIP readers ignore the
  field and read the standard DEFLATE stream.
- **Careful extraction.** Entry paths are validated under the canonical output
  directory, symlinks are rejected, and files are staged beside their
  destinations until member size and CRC-32 are verified.
- **Measured against zlib-rs.** At level 9, single worker, on the 12-file Silesia
  corpus (211,938,580 bytes), `ffzip-rs` measured 25.67 MiB/s with a
  67,263,881-byte DEFLATE payload versus 15.94 MiB/s and 67,751,674 bytes for
  zlib-rs 0.6.9. See [Benchmarks](#benchmarks) for scope and caveats.

## Quick start

Install from crates.io:

```sh
cargo add ffzip-rs
```

Or add it directly to `Cargo.toml`:

```toml
[dependencies]
ffzip-rs = "0.2.1"
```

The crate requires a stable Rust toolchain with edition 2024 support (Rust 1.85
or newer) and has no narrower `rust-version` declared. Enable release optimization
when benchmarking or distributing a consumer application.

For raw DEFLATE, zlib, and gzip without ZIP archive handling, disable default
features (`cargo add ffzip-rs --no-default-features` or
`ffzip-rs = { version = "0.2.1", default-features = false }`).

The API reference is published on [docs.rs](https://docs.rs/ffzip-rs), with the
module-level guides and examples in the crate documentation. You can also depend
on a Git checkout or a local copy:

```toml
[dependencies]
ffzip-rs = { git = "https://github.com/X3r0Day/ffzip-rs" }
```

```toml
[dependencies]
ffzip-rs = { path = "../ffzip-rs" }
```

Compress and decompress bytes in any of the three stream formats:

```rust
use ffzip_rs::deflate::{compress, decompress, CompressionLevel, Format};

fn main() -> Result<(), ffzip_rs::deflate::Error> {
    let input = b"Example input. Example input.";

    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let encoded = compress(input, CompressionLevel::DEFAULT, format)?;
        let decoded = decompress(&encoded, format, input.len() as u64)?;
        assert_eq!(decoded, input);
    }
    Ok(())
}
```

`Format` selects the framing around the same DEFLATE payload:

| Format | Specification | Integrity check |
|---|---|---|
| `Format::Raw` | RFC 1951 DEFLATE | None |
| `Format::Zlib` | RFC 1950 zlib | Adler-32 |
| `Format::Gzip` | RFC 1952, single member | CRC-32 and input size |

The third argument to `decompress` is a mandatory maximum output size in bytes.
`decompress` accepts exactly one complete stream: it rejects truncated streams,
trailing data, and output larger than the limit. The convenience API does not
accept preset dictionaries or concatenated gzip members.

## Compression and decompression

### Levels and compressor reuse

Levels range from 0 through 9:

| Constant | Value | Behavior |
|---|---:|---|
| `CompressionLevel::NONE` | 0 | Stored blocks, no matching |
| `CompressionLevel::FAST` | 1 | Fastest compression |
| `CompressionLevel::DEFAULT` | 6 | Default, general-purpose |
| `CompressionLevel::BEST` | 9 | Highest compression |

`CompressionLevel::new(n)` validates any level in `0..=9`;
`CompressionLevel::get()` returns the numeric value, `TryFrom<u32>` is
implemented, and `CompressionLevel::default()` is `DEFAULT` (6). Invalid levels
produce `Error::InvalidLevel(n)`.

A `Compressor` retains its matching and token allocations between calls. Its
methods take `&mut self`, so use one compressor per worker rather than sharing
one across simultaneous calls.

```rust
use ffzip_rs::deflate::{CompressionLevel, Compressor, Error, Format};

fn main() -> Result<(), Error> {
    let mut compressor = Compressor::new(CompressionLevel::DEFAULT);
    let first = compressor.compress(b"first input", Format::Raw)?;

    compressor.set_level(CompressionLevel::new(9)?);
    assert_eq!(compressor.level(), CompressionLevel::BEST);
    let second = compressor.compress(b"second input", Format::Gzip)?;

    assert!(!first.is_empty() && !second.is_empty());

    let parsed: CompressionLevel = 7u32.try_into()?;
    assert_eq!(parsed.get(), 7);
    assert!(matches!(
        CompressionLevel::new(10),
        Err(Error::InvalidLevel(10))
    ));
    Ok(())
}
```

### Low-level raw chunks

`Compressor::compress_chunk(input, last)` encodes at most `CHUNK_SIZE` (1 MiB)
as raw DEFLATE without a zlib/gzip header or trailer. Non-final fragments are
byte-aligned and can be concatenated in order; mark only the final fragment with
`last = true`. This makes independent parallel compression possible without
framing each chunk as a separate stream.

```rust
use ffzip_rs::deflate::{CHUNK_SIZE, CompressionLevel, Compressor, Error, Format};

fn main() -> Result<(), Error> {
    let data = vec![b'a'; CHUNK_SIZE + 10];
    let mut compressor = Compressor::new(CompressionLevel::DEFAULT);

    let mut raw = compressor.compress_chunk(&data[..CHUNK_SIZE], false)?;
    raw.extend_from_slice(&compressor.compress_chunk(&data[CHUNK_SIZE..], true)?);
    assert_eq!(raw, compressor.compress(&data, Format::Raw)?);

    assert!(matches!(
        compressor.compress_chunk(&data, true),
        Err(Error::ChunkTooLarge { .. })
    ));
    Ok(())
}
```

## Streaming

### zlib-style streaming, flush, stop, and resume

The low-level streaming API mirrors zlib's incremental contract without a
`zlib-rs` dependency:

- **`Inflate`** with `InflateFlush::{NoFlush, SyncFlush, Finish, Block, Trees}`
  and `Status::{Ok, BufError, StreamEnd}`. `decompress(input, output, flush)`
  consumes/produces arbitrary chunk sizes, pauses mid-symbol or mid-match, and
  resumes with exact `Progress` counts; `decompress_with_progress` and
  `last_progress` expose per-call `consumed`/`produced`.
- **`Deflate`** (alias `StreamEncoder`) with `DeflateFlush::{NoFlush,
  PartialFlush, SyncFlush, FullFlush, Finish, Block}`. It keeps a persistent
  32 KiB match window across calls and flush points, emits zlib-compatible
  flush markers, and returns `Status::BufError` when the output slice fills so
  the call can be retried with the unconsumed input and a fresh output slice.
- **`DecoderReader<R>`** is a lazy, bounded-memory `Read` adapter with
  `unconsumed()` / `into_parts()` for stopping and recovering read-ahead.
- **`DeflateWriter<W>`** is a stateful `Write` adapter with
  `flush_with(DeflateFlush)`; `Write::flush` maps to `SyncFlush`.

```rust
use ffzip_rs::deflate::{
    CompressionLevel, Deflate, DeflateFlush, Format, Inflate, InflateFlush, Status,
};

fn main() -> Result<(), ffzip_rs::deflate::Error> {
    let mut encoder = Deflate::new(Format::Gzip, CompressionLevel::DEFAULT);
    let mut wire = vec![0u8; 4096];

    let before = encoder.total_out();
    encoder.compress(b"first message", &mut wire, DeflateFlush::SyncFlush)?;
    let flushed = &wire[..(encoder.total_out() - before) as usize];

    // The flushed bytes are immediately decodable while the stream stays open.
    let mut decoder = Inflate::new(Format::Gzip);
    let mut part = vec![0u8; 1024];
    let (status, progress) =
        decoder.decompress_with_progress(flushed, &mut part, InflateFlush::SyncFlush)?;
    assert_eq!(status, Status::Ok);
    assert_eq!(&part[..progress.produced], b"first message");
    Ok(())
}
```

The `DeflateFlush` modes follow zlib's definitions: `SyncFlush` finishes the
current block, byte-aligns, and emits an empty stored block (`00 00 ff ff`) while
preserving match history; `FullFlush` also resets history; `PartialFlush` adds
an empty fixed-codes block without byte alignment; `Block` ends a block without
padding; `Finish` emits the final block and trailer and returns `StreamEnd`.
`InflateFlush::Block` / `Trees` stop at exact block or block-header boundaries.

### Reader and writer helpers

`Compressor::compress_reader` reads arbitrary-sized input into 1 MiB chunks,
using one byte of lookahead to determine whether the current chunk is final. Both
the reader and writer can be files, memory buffers, or any standard I/O
implementation.

```rust,no_run
use ffzip_rs::deflate::{CompressionLevel, Compressor, Format};
use std::fs::File;
use std::io::{BufWriter, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = File::open("input.txt")?;
    let mut output = BufWriter::new(File::create("input.txt.gz")?);
    let mut compressor = Compressor::new(CompressionLevel::BEST);

    let stats = compressor.compress_reader(input, &mut output, Format::Gzip)?;
    output.flush()?;
    println!("{} -> {} bytes", stats.input_bytes, stats.output_bytes);
    Ok(())
}
```

`Compressor::compress_to` compresses a slice into a writer without allocating the
entire output. The caller controls writer buffering and flushing. It returns
`StreamStats { input_bytes, output_bytes }`.

```rust
use ffzip_rs::deflate::{CHUNK_SIZE, CompressionLevel, Compressor, Format};

fn main() -> Result<(), ffzip_rs::deflate::Error> {
    let data = vec![b'a'; CHUNK_SIZE + 1];
    let mut compressor = Compressor::new(CompressionLevel::DEFAULT);
    let mut out = Vec::new();

    let stats = compressor.compress_to(&data, &mut out, Format::Zlib)?;
    assert_eq!(stats.input_bytes, data.len() as u64);
    assert_eq!(stats.output_bytes, out.len() as u64);
    Ok(())
}
```

`EncoderWriter<W>` implements `std::io::Write` over an existing writer. Its
methods return `std::io::Result`; call `finish()` to complete the stream and
recover the underlying writer.

```rust
use ffzip_rs::deflate::{CompressionLevel, EncoderWriter, Format};
use std::io::Write;

fn main() -> std::io::Result<()> {
    let mut writer =
        EncoderWriter::new(Vec::new(), CompressionLevel::DEFAULT, Format::Zlib)?;
    writer.write_all(b"first write")?;
    writer.write_all(b"second write")?;

    let encoded = writer.finish()?;
    assert!(!encoded.is_empty());
    Ok(())
}
```

`EncoderWriter::new` writes the format header immediately (for zlib and gzip).
`finish(self)` emits the final block and trailer, flushes the underlying writer,
and returns it. Dropping an unfinished writer does **not** finalize the stream. If
the underlying writer returns an error during a write or flush, the encoder
records the failure and refuses further writes, flushes, and `finish()` calls.

### Streaming and flush semantics

- Without explicit flushes, input is compressed as independent 1 MiB chunks and
  matching history resets at each chunk boundary. Writes of any size are
  assembled into full chunks, so output does not depend on write or read sizes.
- `Write::flush()` emits pending input as a non-final DEFLATE fragment, then
  flushes the underlying writer. The emitted bytes are immediately available to
  an incremental decoder, but the stream is not yet complete.
- An empty or repeated `flush()` adds no DEFLATE blocks.
- Each emitted fragment resets the matching history, so frequent flushes can
  reduce the compression ratio. This is bounded-memory streaming with independent
  chunks, not zlib's persistent state across flushes.
- Without an explicit flush, even a full 1 MiB chunk is held until another input
  byte or `finish()` establishes whether it is final.
- `finish()` writes the final block and format trailer, ending the stream.

```rust
use ffzip_rs::deflate::{
    decompress, decompress_reader, CompressionLevel, EncoderWriter, Error, Format,
};
use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;

/// Writer that exposes emitted bytes to the caller while encoding continues.
struct SharedSink(Rc<RefCell<Vec<u8>>>);

impl Write for SharedSink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = Rc::new(RefCell::new(Vec::new()));
    let mut writer = EncoderWriter::new(
        SharedSink(Rc::clone(&bytes)),
        CompressionLevel::DEFAULT,
        Format::Gzip,
    )?;

    writer.write_all(b"first message")?;
    writer.flush()?; // emits a non-final DEFLATE fragment

    // The flushed bytes are decodable now, but the stream is incomplete.
    let mut partial = Vec::new();
    let snapshot = bytes.borrow().clone();
    let err = decompress_reader(&snapshot[..], &mut partial, Format::Gzip, 1024).unwrap_err();
    assert!(matches!(err, Error::Truncated));
    assert_eq!(partial, b"first message");

    let emitted = bytes.borrow().len();
    writer.flush()?; // an empty or repeated flush emits no DEFLATE blocks
    assert_eq!(bytes.borrow().len(), emitted);

    writer.write_all(b"second message")?;
    writer.finish()?; // emits the final block and trailer, then flushes the sink

    let complete = bytes.borrow();
    let decoded = decompress(&complete[..], Format::Gzip, 1024)?;
    assert_eq!(decoded, b"first messagesecond message");
    drop(complete);

    // Dropping an unfinished writer does not finalize the stream.
    let dropped = Rc::new(RefCell::new(Vec::new()));
    {
        let mut writer = EncoderWriter::new(
            SharedSink(Rc::clone(&dropped)),
            CompressionLevel::DEFAULT,
            Format::Gzip,
        )?;
        writer.write_all(b"never finalized")?;
    }
    let unfinished = dropped.borrow();
    assert!(matches!(
        decompress(&unfinished[..], Format::Gzip, 1024),
        Err(Error::Truncated)
    ));
    Ok(())
}
```

### Incremental decompression

`decompress_reader(input, out, format, max_output)` decodes one stream from a
reader into a writer with bounded internal buffers and an explicit output limit.
It returns `StreamStats`, consumes the reader through EOF to reject trailing
data, and does not roll back output already written if an error occurs. Because it
reads to EOF, bound the reader with `Read::take` when a single framed message is
followed by more bytes on the same stream, or use `Decompressor::decode` and
retain unconsumed input.

```rust
use ffzip_rs::deflate::{
    compress, decompress_reader, CompressionLevel, Error, Format,
};
use std::io::Read;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let payload = b"alpha beta gamma";
    let encoded = compress(payload, CompressionLevel::DEFAULT, Format::Gzip)?;

    // Simulate a framed message followed by another frame.
    let mut wire = encoded.clone();
    wire.extend_from_slice(b"NEXT");

    let mut remaining: &[u8] = &wire;
    {
        // Bound input consumption so bytes after the frame stay unread.
        let frame = (&mut remaining).take(encoded.len() as u64);
        let mut out = Vec::new();
        let stats =
            decompress_reader(frame, &mut out, Format::Gzip, payload.len() as u64)?;
        assert_eq!(out, payload);
        assert_eq!(stats.input_bytes, encoded.len() as u64);
    }
    assert_eq!(remaining, b"NEXT");

    // Enforce an upper bound on decoded output.
    let mut too_small = Vec::new();
    let err = decompress_reader(
        &encoded[..],
        &mut too_small,
        Format::Gzip,
        (payload.len() - 1) as u64,
    )
    .unwrap_err();
    assert!(matches!(err, Error::OutputLimitExceeded { .. }));
    Ok(())
}
```

`Decompressor::decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error>`
reports `Progress::consumed`, `Progress::produced`, and `Progress::finished`.
Advance the input slice by `consumed` and the output by `produced` before the next
call. If no progress is possible, supply more input or a larger output buffer.
After completion, `decode` returns `Error::Finished` until `reset()` is called;
call `reset()` after errors as well before reusing the decoder. `total_in()` and
`total_out()` report cumulative totals since construction or the last reset.

```rust
use ffzip_rs::deflate::{compress, CompressionLevel, Decompressor, Error, Format};

fn decode_incrementally(encoded: &[u8], format: Format) -> Result<Vec<u8>, Error> {
    let mut decoder = Decompressor::new(format);
    let mut input = encoded;
    let mut output = Vec::new();
    let mut buf = [0u8; 64];

    loop {
        let progress = decoder.decode(input, &mut buf)?;
        input = &input[progress.consumed..];
        output.extend_from_slice(&buf[..progress.produced]);

        if progress.finished {
            if !input.is_empty() {
                return Err(Error::TrailingData);
            }
            return Ok(output);
        }

        if progress.consumed == 0 && progress.produced == 0 {
            // The entire slice was supplied and no progress is possible:
            // the stream is truncated (a reader-driven loop would read more).
            return Err(Error::Truncated);
        }
    }
}

fn main() -> Result<(), Error> {
    let data = vec![b'x'; 10_000];
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let encoded = compress(&data, CompressionLevel::DEFAULT, format)?;
        assert_eq!(decode_incrementally(&encoded, format)?, data);
    }

    // A finished decoder must be reset before reuse.
    let encoded = compress(b"reusable", CompressionLevel::DEFAULT, Format::Gzip)?;
    let mut decoder = Decompressor::new(Format::Gzip);
    for _ in 0..2 {
        let mut out = [0u8; 32];
        let progress = decoder.decode(&encoded, &mut out)?;
        assert!(progress.finished);
        assert_eq!(&out[..progress.produced], b"reusable");
        assert!(matches!(
            decoder.decode(&[], &mut out),
            Err(Error::Finished)
        ));
        decoder.reset();
    }
    Ok(())
}
```

Truncated streams end before `finished` is set; trailing bytes after `finished`
must be handled by the caller. With a reader, retain `&input[progress.consumed..]`
for the next message, or bound the reader with `Read::take`. Invalid headers or
trailers, corrupt checksums, and malformed DEFLATE data surface as
`Error::InvalidData`.

## ZIP archives

The default `zip` feature exposes path-based archive creation and extraction.
All functions operate on filesystem paths; there is no in-memory or streaming ZIP
reader/writer API.

```rust,no_run
fn main() -> Result<(), ffzip_rs::Error> {
    // archive path, input paths, worker count, compression level (0..=9)
    ffzip_rs::compress("backup.zip", &["notes.txt", "photos"], 4, 6)?;

    // archive path, output directory, worker count
    ffzip_rs::extract("backup.zip", "restored", 4)?;
    Ok(())
}
```

- `threads` may be `0`, which behaves like `1`. Worker count does not affect
  archive bytes, and entry order does not depend on worker completion order.
- `level` must be in `0..=9`. Level `0` stores entries; higher levels use
  DEFLATE. Invalid levels, an empty input list, non-UTF-8 paths, and passing the
  destination archive among the inputs return an error.
- Directory inputs are added recursively in sorted order, including empty
  directories. Symlinks, non-regular inputs, and unsafe archive names are
  rejected.
- Creation truncates an existing destination archive before processing members;
  a later I/O or compression failure can leave a partial archive.
- Extraction creates the output directory if needed, validates entry names under
  the canonical output directory, refuses symlinks, and stages each file in a
  temporary file beside its destination until its size and CRC-32 are verified.
  Files already moved into place are not rolled back if a later entry fails.
- Large members are compressed as independent 1 MiB chunks. When a compressed
  member's chunk table fits in the local extra field, field `0xCAFE` records
  compressed chunk lengths for parallel extraction. Other ZIP readers ignore this
  field and treat the member as ordinary DEFLATE. Stored members and entries
  without a valid chunk table do not use indexed per-chunk extraction. Small files
  are batched independently for compression.

### Feature flags

`zip` is a default Cargo feature. It enables `ffzip_rs::compress`,
`ffzip_rs::extract`, `ffzip_rs::Error`, and the internal archive handlers. To build
with only the DEFLATE API:

```toml
[dependencies]
ffzip-rs = { git = "https://github.com/X3r0Day/ffzip-rs", default-features = false }
```

In that configuration, code must import from `ffzip_rs::deflate`; the top-level
ZIP functions and `ffzip_rs::Error` are unavailable.

### ZIP format support and limits

| Capability | Support |
|---|---|
| Store (method 0) and DEFLATE (method 8) | Supported |
| ZIP64 | Supported |
| Encryption | Not supported; rejected |
| Multi-disk / split archives | Not supported; rejected |
| Streaming or in-memory archive API | Not provided; creation and extraction are path-based |
| Archive update / append mode | Not provided; creation truncates the destination |
| Symlink entries | Rejected on creation and extraction |
| Member integrity | Size and CRC-32 verified before extraction moves a file into place |

## Benchmarks

All figures below are copied from the repository's recorded measurements. They are
workload- and machine-specific and should not be read as universal performance
claims.

### Silesia corpus: ffzip-rs vs zlib-rs

Level 9, single worker, complete Silesia corpus (12 files, 211,938,580 bytes).
Both compressors used independent 1 MiB chunks. Throughput is derived from the sum
of the median end-to-end ZIP times per file across four paired runs.

| Encoder | Throughput | DEFLATE payload |
|---|---:|---:|
| ffzip-rs | 25.67 MiB/s | 67,263,881 B |
| zlib-rs 0.6.9 | 15.94 MiB/s | 67,751,674 B |

On this workload, ffzip-rs measured **61.1% higher throughput** and a **0.72%
smaller payload**. This is a ZIP compression result, not a measurement of streaming
flush latency or all possible inputs. The reference's I/O pipeline differs from
ffzip-rs's. The comparison harness is not included in this repository; these are
the recorded results. The `silesia.zip` archive used for validation had SHA-256
`0626e25f45c0ffb5dc801f13b7c82a3b75743ba07e3a71835a41e3d9f63c77af`.

### Library API validation

The library API was validated against the previously accepted tiled DEFLATE
reference implementation (not against zlib-rs). All 12 Silesia files produced
byte-identical ZIP archives and raw DEFLATE payloads totaling 67,263,881 bytes;
total archive bytes were 67,267,469 (31.74% payload/input ratio).

Separately linked release-mode consumers were timed on one CPU, at level 9, with
four rounds and rotated run order. Times are sums of per-file medians.

| Consumer | Wall time |
|---|---:|
| ZIP API before the library changes | 7.057 s |
| ZIP API after the library changes | 7.109 s |
| Raw DEFLATE reader, without the `zip` feature | 7.206 s |

The new ZIP API measured **0.74% lower aggregate throughput** (throughput ratio
0.9927; the validation report rounds this to 0.73%). Full-corpus rounds ranged from
2.5% slower to 4.6% faster; the geometric mean of paired per-file throughput
ratios was 0.83% higher. No clear systematic change was observed, but these
measurements do not establish exact performance parity. The raw DEFLATE consumer
uses a different I/O path and is not a like-for-like ZIP comparison. See
[tests/library-validation.md](tests/library-validation.md) for per-file results,
verification, and reproduction details.

### Fixture-tree benchmark

The legacy benchmark measures level 6 on a 24.0 MiB corpus (25,182,843 bytes,
15 files, 13 directories) staged from the committed fixture tree (9 files,
8 directories, 17,019 bytes) plus two 4 MiB files each for text, mixed and
deterministic pseudo-random data. Environment: Linux x86-64, 16 logical CPUs,
1 warm-up run and 5 measured runs (median); run on 2026-12-29 (UTC). Archive sizes
include ZIP headers and central-directory metadata.

| Compressor | Version | Workers | Archive bytes | Ratio | Median ms | Min–max ms | MiB/s | Size vs best | Time vs fastest |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ffzip-rs | 0.1.0 | 1 | 10,181,630 | 40.4% | 55.86 | 52.23–58.98 | 430.0 | +57,052 B | 1.66× |
| ffzip-rs | 0.1.0 | 16 | 10,181,630 | 40.4% | 33.57 | 31.92–38.38 | 715.4 | +57,052 B | fastest |
| 7z | 7-Zip 26.06 (x64), 2026-11-06 | auto | 10,124,578 | 40.2% | 461.33 | 430.25–495.75 | 52.1 | best | 13.74× |
| zip | Info-ZIP 3.0 (July 5th 2008) | 1 | 10,134,812 | 40.2% | 284.67 | 275.93–293.41 | 84.4 | +10,234 B | 8.48× |
| zlib-rs (flate2) | flate2 1.1.11 (zlib-rs 0.6.9) | 1 | 10,234,984 | 40.6% | 189.41 | 187.94–191.53 | 126.8 | +110,406 B | 5.64× |

The zlib-rs row writes an equivalent ZIP container in the test using `flate2` with
the `zlib-rs` backend; it is not a native zlib-rs ZIP writer. 7-Zip and Info-ZIP
commands are recorded in [tests/benchmark-report.md](tests/benchmark-report.md).

To reproduce:

```sh
cargo test --release --test benchmark -- --ignored --nocapture
```

Set `FFZIP_BENCH_THREADS` to override the requested parallel worker count. The
test writes its report to `tests/benchmark-report.md`; `7z` and `zip` are used when
available and skipped otherwise.

## Compatibility and limitations

| Area | Support |
|---|---|
| Stream formats | Raw DEFLATE (RFC 1951), zlib (RFC 1950), single-member gzip (RFC 1952) |
| Compression levels | `0`–`9`, default `6` |
| Chunk size | 1 MiB (`CHUNK_SIZE = 1 << 20`); `compress_chunk` rejects larger input |
| Output limit | Mandatory for `decompress` and `decompress_reader` |
| Preset dictionaries | Not supported |
| Concatenated gzip members | Not supported by the convenience decoding API |
| Incremental decoding | `Decompressor::decode`, `Inflate` with `InflateFlush`, including streams whose backreferences cross block boundaries |
| Streaming flush modes | `Deflate` / `DeflateWriter` support `NoFlush`, `PartialFlush`, `SyncFlush`, `FullFlush`, `Block`, `Finish`; `EncoderWriter` keeps legacy chunked flush behavior |
| ZIP formats | Store (method 0), DEFLATE (method 8), ZIP64 |
| ZIP encryption / multi-disk | Not supported |
| ZIP streaming API | Not provided; archive creation and extraction operate on filesystem paths |
| Extraction safety | Path validation, symlink rejection, staged writes verified against size and CRC-32 |
| CI targets | `ubuntu-latest`, `macos-26-intel`, `windows-latest` |

Additional notes:

- `decompress_reader` checks for EOF after the stream trailer. On a long-lived
  connection, bound the reader with `Read::take` or use `Decompressor::decode` and
  retain unused input.
- Legacy `EncoderWriter` flushes reset matching history and may reduce the
  compression ratio. For zlib-style persistent history across flushes use
  `Deflate` / `DeflateWriter`.
- `EncoderWriter::finish()` and `DeflateWriter::finish()` must be called to emit
  the final block and trailer; dropping an unfinished writer does not finalize
  the stream.
- `flate2` (and its `zlib-rs` backend) is a development dependency only, used
  in compatibility tests and the legacy benchmark; the runtime graph contains
  neither.

## Architecture

The raw DEFLATE API and ZIP writer share one encoder. Both split input into
independent chunks of up to 1 MiB, and matching history resets at each chunk or
explicit flush boundary. This makes chunk output independent of reader read sizes
and lets chunks be compressed in parallel without changing archive bytes. See
[src/how_it_works.rs](src/how_it_works.rs) for the full architecture notes.

- **Entry discovery.** Input paths become an ordered list of directory and file
  entries. Directory children are sorted by path text, names are normalized to
  forward slashes, leading `/` and `./` are removed, `..` components are refused,
  and symlinks and non-regular files are rejected.
- **Three ZIP member paths.** Level 0 and empty files use stored entries. Files up
  to 1 MiB use the small-file path; consecutive small files can share one encoder
  and input buffer, and up to 32 scoped threads compress small-file-only inputs
  when multiple workers are requested and the total is at most 32 MiB. Larger
  files are split into 1 MiB chunks queued to a bounded worker pool and written
  through a reorder buffer.
- **Incompressible members.** If compressed output is not smaller than the
  original, the writer rewinds, stores the raw bytes with method 0, truncates the
  member, and rewrites the local header.
- **Encoder.** A 32 KiB DEFLATE window with bounded hash-chain searches,
  generation-tagged lookup tables, specialized level-9 parsers selected from data
  samples, periodic and high-entropy strategies, and exact-cost block planning over
  fixed, dynamic and stored Huffman blocks.
- **ZIP chunk table (`0xCAFE`).** A DEFLATE member larger than 1 MiB has one local
  header followed by a normal DEFLATE stream built from independently compressed
  chunks. When the chunk table fits, the local header carries a private extra
  field (id `0xCAFE`, magic `0x5A465A31`) containing the chunk size, chunk count
  and one compressed length per chunk. Standard ZIP readers ignore the unknown
  field and inflate the concatenated stream. ffzip-rs can hand each compressed
  chunk to a worker in parallel and then verify every inflated chunk length plus
  the member's total size and CRC-32.
- **Buffers and extraction.** The worker pool uses bounded synchronous channels;
  workers return input buffers to a free list, keeping allocation bounded by the
  in-flight window (worker count plus two). A reorder buffer holds out-of-order
  results. Extraction validates the central directory, end-of-archive and ZIP64
  records, checks entry names under the canonical output directory, refuses
  symlinks, and validates local-header offsets and central-directory bounds before
  reading payload bytes. Output files are staged in their destination directory
  and renamed only after size and CRC checks pass.
- **Decoder.** The native portable decoder lives in `src/codec/inflate.rs`. It
  uses canonical Huffman tables with subtables, a 12-bit literal-pair step
  table, an 8-bit literal run accelerator, a branchless 64-bit bit buffer, and
  wide overlapping-match copies. `Decompressor::decode` wraps it with zlib/gzip
  framing and checksums (portable SWAR Adler-32, CRC-32) for incremental
  decoding; `decompress_reader` provides bounded buffers with an explicit output
  limit. No `zlib-rs` or `flate2` code is used at runtime.

## Error handling

The `ffzip_rs::deflate::Error` enum is `#[non_exhaustive]`, implements
`std::fmt::Display` and `std::error::Error`, and has these variants:

| Variant | Meaning |
|---|---|
| `InvalidLevel(u32)` | Level outside `0..=9` passed to `CompressionLevel::new` / `TryFrom` |
| `ChunkTooLarge { len }` | `compress_chunk` input exceeds `CHUNK_SIZE` (1 MiB) |
| `Io(io::Error)` | Reader or writer I/O failure; exposed through `Error::source()` |
| `InvalidData(InflateError)` | Corrupt or invalid DEFLATE data, stream header, or checksum (`InflateError::DataError`, `HeaderError`, `ChecksumMismatch`) |
| `Truncated` | End of input reached before the stream finished |
| `TrailingData` | Extra bytes after the stream trailer; concatenated gzip members are rejected |
| `OutputLimitExceeded { limit }` | Decoded output would exceed the caller's byte limit |
| `Finished` | `Decompressor::decode` called after completion without `reset()` |

`From<std::io::Error>` is implemented, so `?` converts I/O errors in functions
returning `Result<_, ffzip_rs::deflate::Error>`. `EncoderWriter` is the exception:
its `Write` methods, `flush`, and `finish` return `std::io::Result`, and it becomes
unusable after an underlying output error.

```rust
use ffzip_rs::deflate::{compress, decompress, CompressionLevel, Error, Format};

fn main() {
    let encoded = compress(b"payload", CompressionLevel::DEFAULT, Format::Gzip)
        .expect("compression cannot fail for a valid level");

    match decompress(&encoded, Format::Gzip, 16) {
        Ok(decoded) => println!("decoded {} bytes", decoded.len()),
        Err(Error::OutputLimitExceeded { limit }) => {
            eprintln!("output limit {limit} exceeded");
        }
        Err(Error::Truncated | Error::TrailingData) => {
            eprintln!("malformed stream framing");
        }
        Err(Error::InvalidData(err)) => {
            eprintln!("corrupt DEFLATE data: {}", err.as_str());
        }
        Err(Error::Io(err)) => eprintln!("I/O error: {err}"),
        Err(Error::InvalidLevel(level)) => eprintln!("bad level {level}"),
        Err(Error::ChunkTooLarge { len }) => eprintln!("chunk too large: {len}"),
        Err(Error::Finished) => eprintln!("decoder already finished"),
        Err(other) => eprintln!("decompression failed: {other}"),
    }
}
```

With the `zip` feature, `ffzip_rs::Error` is an opaque error type wrapping a
message string. It implements `Display` and `std::error::Error` and is returned by
`ffzip_rs::compress` and `ffzip_rs::extract` for invalid arguments, malformed or
unsupported archives, unsafe paths, size or CRC mismatch, and I/O or compression
failures. It has no public variants; match on the operation result or inspect its
`Display` output.

## FAQ

### Why does decompression require an output limit?

The output limit is mandatory for `decompress` and `decompress_reader`. It bounds
the number of decoded bytes, protecting callers from decompression-bomb style
expansion. `decompress` accepts exactly one stream and rejects truncation and
trailing data.

### Are concatenated gzip members supported?

No. The convenience decoding API supports a single gzip member and does not
support preset dictionaries. The incremental decoder still reads ordinary DEFLATE
streams whose backreferences cross block boundaries.

### What does `EncoderWriter::flush()` do?

`flush()` emits pending input as a non-final DEFLATE fragment and flushes the
underlying writer, making the bytes available to an incremental decoder. An empty
or repeated flush adds no DEFLATE blocks. Each emitted fragment resets matching
history, so frequent flushes can reduce the compression ratio. Without an explicit
flush, a full chunk is held until another input byte or `finish()` shows whether
it is final. `finish()` writes the final block and trailer.

### How do worker counts affect ZIP archives?

A worker count of zero behaves as one. Parallel work is bounded by the number of
available inputs or jobs and internal limits, so larger counts may not increase
parallelism. Worker count does not change archive bytes; archive order does not
depend on worker completion order.

### What happens if ZIP creation or extraction fails partway through?

Creation truncates an existing destination archive before processing members, and
a later I/O or compression failure can leave a partial archive. Extraction writes
each output to a temporary file beside its destination and moves it into place
only after size and CRC-32 checks pass. If extraction fails partway through, files
already moved into place are not rolled back.

## Development

```sh
cargo test --locked
cargo test --locked --no-default-features --lib --test deflate_api
cargo doc --locked --no-deps
```

Run the release benchmark when changing encoder or ZIP performance:

```sh
cargo test --release --test benchmark -- --ignored --nocapture
```

CI runs `cargo +stable test --locked` on Ubuntu, macOS, and Windows; GitHub Pages
builds the API reference from `master`. See [CONTRIBUTING.md](CONTRIBUTING.md) for
contribution guidelines and [AGENTS.md](AGENTS.md) for a repository guide.

## Project links

- **Repository:** <https://github.com/X3r0Day/ffzip-rs>
- **crates.io:** <https://crates.io/crates/ffzip-rs>
- **Documentation (docs.rs):** <https://docs.rs/ffzip-rs>
- **API reference:** <https://docs.rs/ffzip-rs/latest/ffzip_rs/>
- **GitHub Pages docs:** <https://x3r0day.github.io/ffzip-rs/>
- **Issues:** <https://github.com/X3r0Day/ffzip-rs/issues>
- **Command-line interface:** [ffzip-tools](https://github.com/X3r0Day/ffzip-tools)
- [Changelog](CHANGELOG.md)
- [Contributing](CONTRIBUTING.md)
- [Code of Conduct](CODE_OF_CONDUCT.md)
- [Security policy](SECURITY.md) and [private vulnerability reports](https://github.com/X3r0Day/ffzip-rs/security/advisories/new)
- [Third-party notices](THIRD_PARTY_NOTICES.md)

## License

Apache-2.0. See [LICENSE](LICENSE).
