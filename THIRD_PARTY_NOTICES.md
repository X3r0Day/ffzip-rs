# Third-Party Notices

`ffzip-rs` is distributed under the [Apache License 2.0](LICENSE). It depends on
the following third-party crates. Each is used under its own license, listed
below. Version numbers reflect the locked dependency set in `Cargo.lock`.

## Runtime dependencies

| Crate | Version | License | Source |
|---|---|---|---|
| `adler32furious` | 0.1.2 | MIT OR Apache-2.0 | <https://crates.io/crates/adler32furious> |
| `crc32fast` | 1.5.6 | MIT OR Apache-2.0 | <https://github.com/srijs/rust-crc32fast> |
| `tempfile` (optional, `zip` feature) | 3.27.0 | MIT OR Apache-2.0 | <https://github.com/Stebalien/tempfile> |

Transitive runtime dependencies:

| Crate | Version | License | Source |
|---|---|---|---|
| `bitflags` | 2.13.2 | MIT OR Apache-2.0 | <https://github.com/bitflags/bitflags> |
| `cfg-if` | 1.0.5 | MIT OR Apache-2.0 | <https://github.com/rust-lang/cfg-if> |
| `errno` | 0.3.15 | MIT OR Apache-2.0 | <https://github.com/lambda-fairy/rust-errno> |
| `fastrand` | 2.5.0 | Apache-2.0 OR MIT | <https://github.com/smol-rs/fastrand> |
| `getrandom` | 0.4.3 | MIT OR Apache-2.0 | <https://github.com/rust-random/getrandom> |
| `libc` | 0.2.191 | MIT OR Apache-2.0 | <https://github.com/rust-lang/libc> |
| `linux-raw-sys` | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | <https://github.com/sunfishcode/linux-raw-sys> |
| `once_cell` | 1.21.4 | MIT OR Apache-2.0 | <https://github.com/matklad/once_cell> |
| `r-efi` | 6.0.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later | <https://github.com/r-efi/r-efi> |
| `rustix` | 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | <https://github.com/bytecodealliance/rustix> |
| `windows-link` | 0.2.1 | MIT OR Apache-2.0 | <https://github.com/microsoft/windows-rs> |
| `windows-sys` | 0.61.2 | MIT OR Apache-2.0 | <https://github.com/microsoft/windows-rs> |

## Development dependencies

Development dependencies are not part of the published runtime dependency graph.

| Crate | Version | License | Source |
|---|---|---|---|
| `flate2` | 1.1.11 | MIT OR Apache-2.0 | <https://github.com/rust-lang/flate2-rs> |
| `tempfile` | 3.27.0 | MIT OR Apache-2.0 | <https://github.com/Stebalien/tempfile> |
| `zlib-rs` (via `flate2`'s `zlib-rs` feature) | 0.6.9 | Zlib | <https://github.com/trifectatechfoundation/zlib-rs> |

The full text of each license is available in the corresponding crate's
repository and in the crate package published on crates.io.
