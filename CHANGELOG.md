# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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

[Unreleased]: https://github.com/X3r0Day/ffzip-rs/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/X3r0Day/ffzip-rs/releases/tag/v0.1.0
