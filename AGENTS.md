# Repository Guide

Instructions for contributors and coding agents working on `ffzip-rs`.

## Project

`ffzip-rs` is a Rust library providing:

- A native DEFLATE compressor with raw, zlib, and gzip framing.
- Bounded-memory streaming compression and incremental decompression.
- Parallel ZIP archive creation and extraction behind the default `zip` feature.

Compression and decompression use the crate's own portable Rust code. Do not
introduce a runtime dependency on `flate2` or `zlib-rs`; `flate2` is a
development dependency only.

## Layout

- `src/deflate.rs` — public DEFLATE, zlib, and gzip API, framing, checksums,
  and streaming types (`Inflate`, `Deflate`, flush/status enums).
- `src/stream.rs` — `DecoderReader` and `DeflateWriter` streaming adapters.
- `src/codec/inflate.rs` — native portable raw DEFLATE decoder (one-shot and
  incremental).
- `src/codec/adler32.rs` — Adler-32 for zlib framing.
- `src/codec/` — internal encoder, matcher, Huffman, and strategy code.
- `src/handlers/` — ZIP archive worker, format, and I/O handling.
- `src/how_it_works.rs` — architecture documentation and chunk index.
- `tests/` — integration tests, compatibility tests, and benchmarks.
- `.github/workflows/` — CI tests and GitHub Pages documentation deployment.

## Commands

```sh
cargo test --locked
cargo test --locked --no-default-features --lib --test deflate_api
cargo doc --locked --no-deps
```

Run the release benchmark when changing encoder or ZIP performance:

```sh
cargo test --release --test benchmark -- --ignored --nocapture
```

## Rules

- Use stable Rust (edition 2024).
- Keep changes focused and add regression tests for bug fixes.
- Update Rustdoc and README examples when the public API changes.
- Preserve deterministic output: worker count must not affect archive bytes,
  and compressed output must not depend on reader read sizes.
- Large members are compressed as independent 1 MiB chunks; keep matching
  history reset at chunk boundaries unless a documented API changes that.
- ZIP extraction must validate paths, reject symlinks, and verify member size
  and CRC before moving staged files into place.
- For performance changes, report baseline, input size, thread count, timing,
  and archive size.
- Use [SECURITY.md](SECURITY.md) for private vulnerability reports.
