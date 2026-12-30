# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.5] - 2026-12-30

### Added

- Native zlib-style streaming API with pause, stop, resume, and flush control:
  - `Inflate`, `InflateFlush` (`NoFlush`, `SyncFlush`, `Finish`, `Block`,
    `Trees`), `Status`, and per-call progress for exact `consumed`/`produced`
    accounting across arbitrary input and output chunk sizes, including
    mid-symbol and mid-match pauses and zero-length calls.
  - `Deflate` / `StreamEncoder`, `DeflateFlush` (`NoFlush`, `PartialFlush`,
    `SyncFlush`, `FullFlush`, `Finish`, `Block`) with a persistent 32 KiB match
    window and zlib-compatible flush markers (`00 00 ff ff` sync trailer,
    empty fixed-codes partial block, byte-aligned and block-only modes).
  - `DecoderReader` lazy bounded-memory `Read` adapter with `unconsumed()` /
    `into_parts()` stop and read-ahead recovery.
  - `DeflateWriter` stateful `Write` adapter with `flush_with(DeflateFlush)`;
    `Write::flush` maps to `SyncFlush`.
- Faster zlib framing via `adler32furious` (runtime-selected implementations
  with a portable scalar fallback).
- Faster one-shot `decompress()` path that decodes directly into the output
  buffer and avoids reader chunk copies.

### Changed

- `Decompressor` is now a thin wrapper over `Inflate` with unchanged behavior;
  `decompress()` and `decompress_reader()` remain available and compatible.
- README documents the streaming API, flush modes, and resume/stop semantics.

### Fixed

- Zero-output-capacity decode calls no longer let raw lookahead swallow
  zlib/gzip trailer bytes before stream completion.
- `decompress()` output-limit probing now distinguishes an exact-limit completed
  stream from a truncated stream at the limit boundary.

## [0.2.1] - 2026-12-30

### Changed

- Tuned the native DEFLATE decoder for higher throughput:
  - 8-bit literal blocks skip the 12-bit step table and use direct 9-bit
    literal tables.
  - 512-entry literal pair tables decode up to seven literals per bit refill.
  - Dedicated exact copy path for non-overlapping 258-byte matches.
  - Cached fixed-Huffman and distance-code tables across blocks.
  - Incremental 128 KiB decoding continues directly in caller output once the
    32 KiB history is filled.
- Documented crates.io installation and docs.rs links; added crate metadata
  (`keywords`, `categories`, `documentation`).

### Removed

- Unused prototype decoder helpers; the crate builds without dead-code
  suppression.

## [0.2.0] - 2026-12-30

### Added

- Native, portable raw DEFLATE decoder with a literal-pair step table, an
  8-bit literal accelerator, fast incremental decoding, and a 32 KiB history
  window.
- Portable SWAR Adler-32 implementation for zlib framing.
- `InflateError` type for malformed compressed data and stream framing errors.

### Changed

- Decompression no longer uses `zlib-rs`; both compression and decompression
  are implemented in this crate. `zlib-rs` is removed from the runtime
  dependency graph (it remains a transitive dev dependency of `flate2`).
- `decompress()` and `decompress_reader()` are substantially faster and
  allocation overhead is reduced.
- ZIP extraction now rejects entries with the encrypted flag set and Unix
  symlink mode entries.

### Removed

- Runtime dependency on `zlib-rs`.

## [0.1.0] - 2026-12-30

### Added

- Native DEFLATE compressor written in Rust, independent of flate2 at runtime.
- Raw DEFLATE (RFC 1951), zlib (RFC 1950), and single-member gzip (RFC 1952)
  framing with integrity checks.
- Compression levels 0 (stored) through 9, with a reusable `Compressor` that
  retains scratch allocations between calls.
- Bounded-memory streaming APIs: `EncoderWriter`, `Compressor::compress_reader`,
  `Compressor::compress_to`, `Decompressor`, and `decompress_reader`.
- Explicit flush support in `EncoderWriter` for incremental output without
  ending the stream.
- Incremental DEFLATE decoding backed directly by zlib-rs.
- Parallel ZIP archive creation and extraction (default `zip` feature), with
  Store (method 0), DEFLATE (method 8), and ZIP64 support.
- Independent 1 MiB chunk compression for large ZIP members, with an optional
  `0xCAFE` chunk table for parallel extraction.
- ZIP extraction validation for unsafe paths and symlinks, with staged writes
  checked against member size and CRC-32.
- Documentation, architecture notes, and a test suite covering DEFLATE output,
  compatibility with flate2 and Python's zlib, and the library API.

[Unreleased]: https://github.com/X3r0Day/ffzip-rs/compare/v0.2.5...HEAD
[0.2.5]: https://github.com/X3r0Day/ffzip-rs/compare/v0.2.1...v0.2.5
[0.2.1]: https://github.com/X3r0Day/ffzip-rs/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/X3r0Day/ffzip-rs/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/X3r0Day/ffzip-rs/releases/tag/v0.1.0
