# Roadmap

## Streaming parity with zlib-rs

Goal: make ffzip-rs a drop-in replacement for `zlib-rs`-style streaming so there
is no reason to keep using zlib-rs for DEFLATE/zlib/gzip work.

- Proper resumable streaming decoder: stop at any byte boundary, return to the
  caller with exact `consumed`/`produced`/`available` state, and resume without
  a copy or history reset.
- Explicit `stop`/pause semantics for incremental decode and encode, with
  bounded memory and no hidden prefetch beyond the reported consumed position.
- Full `flush` parity: zlib-compatible sync/full flush behavior for the encoder
  and decoder, including flushes across chunk boundaries without losing ratio
  unnecessarily.
- Streaming ZIP support: incremental ZIP writer and reader over `Read`/`Write`,
  including resumable extraction (skip/verify existing entries) and archive
  append/update mode.
- Keep the decoder portable (no architecture-specific intrinsics or CPU
  dispatch) and document the streaming state machine and resume contract.
