//! Native DEFLATE compression and parallel ZIP archives.
//!
//! The [deflate] module provides reusable compressors, bounded reader/writer
//! interfaces, and incremental decompression. It emits raw DEFLATE, zlib, and
//! gzip streams. Both compression and decompression use FFZIP's own native,
//! portable Rust code; no flate2 or zlib-rs runtime dependency is required by
//! downstream crates.
//!
//! The default ZIP feature provides archive creation and extraction. Large
//! members use independent 1 MiB chunks; small files are compressed in batches.
//! Worker count does not affect archive bytes.
//!
//! # Raw DEFLATE
//!
//! ```
//! use ffzip_rs::deflate::{compress, decompress, CompressionLevel, Format};
//!
//! let input = b"example input";
//! let encoded = compress(input, CompressionLevel::BEST, Format::Raw)?;
//! assert_eq!(decompress(&encoded, Format::Raw, input.len() as u64)?, input);
//! # Ok::<(), ffzip_rs::deflate::Error>(())
//! ```
//!
//! # ZIP archives (default feature)
//!
//! ```no_run
//! # #[cfg(feature = "zip")]
//! # fn main() -> Result<(), ffzip_rs::Error> {
//! ffzip_rs::compress("backup.zip", &["notes.txt", "data"], 4, 6)?;
//! ffzip_rs::extract("backup.zip", "restored", 4)?;
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "zip"))] fn main() {}
//! ```
//!
//! Levels range from 0 (stored) to 9. A worker count of zero is treated as one.
//! ZIP extraction supports Store and DEFLATE, ZIP64, and rejects encrypted
//! or multi-disk archives. Output is validated against member CRC and size.
//! See [how_it_works] for the architecture and chunk index.
//!
pub mod deflate;
pub mod how_it_works;
pub mod stream;

mod codec;
#[cfg(feature = "zip")]
mod handlers;

#[cfg(feature = "zip")]
use std::fmt;
#[cfg(feature = "zip")]
use std::path::Path;

#[cfg(feature = "zip")]
use handlers::handler::{handle_compress, handle_extract};

/// An archive, path, or I/O error.
#[cfg(feature = "zip")]
#[derive(Debug)]
pub struct Error(String);

#[cfg(feature = "zip")]
impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

#[cfg(feature = "zip")]
impl std::error::Error for Error {}

/// Create a ZIP archive from files and directories.
///
/// Paths must be valid UTF-8. Directories are added recursively in sorted order,
/// including empty ones, and entries are written in that discovery order. Symlinks,
/// non-regular inputs, and unsafe archive names are rejected. Passing the
/// destination archive among the inputs returns an error.
///
/// `threads` may be 0, which behaves like 1. `level` must be in `0..=9`; level 0
/// stores entries without compression. An existing archive at `archive` is
/// truncated before member processing; an I/O or compression error can leave
/// a partial archive.
///
/// # Errors
///
/// Returns an error for an invalid level, empty input list, non-UTF-8 path,
/// unsafe entry name, or an I/O or compression failure.
#[cfg(feature = "zip")]
pub fn compress(
	archive: impl AsRef<Path>,
	files: &[impl AsRef<Path>],
	threads: usize,
	level: u32,
) -> Result<(), Error> {
	if level > 9 {
		return Err(Error("compression level must be 0..=9".into()));
	}
	if files.is_empty() {
		return Err(Error("no input files".into()));
	}
	let files = files.iter()
		.map(|file| path_str(file.as_ref()).map(str::to_owned))
		.collect::<Result<Vec<_>, _>>()?;
	handle_compress(path_str(archive.as_ref())?, &files, threads.max(1), level).map_err(Error)
}

/// Extract a ZIP archive into a directory, creating the output directory if needed.
///
/// Entry names are validated under the canonical output directory. Output files
/// are written to temporary files beside their destinations and moved into place
/// after size and CRC checks; symlinks are refused. Separate small DEFLATE
/// entries and large members carrying ffzip's chunk table are inflated in
/// parallel. If extraction fails partway through, files already moved into place
/// are not rolled back.
///
/// `threads` may be 0, which behaves like 1.
///
/// # Errors
///
/// Returns an error for a malformed or unsupported archive, an unsafe entry
/// path, a size or CRC mismatch, or an I/O failure.
#[cfg(feature = "zip")]
pub fn extract(
	archive: impl AsRef<Path>,
	outdir: impl AsRef<Path>,
	threads: usize,
) -> Result<(), Error> {
	handle_extract(path_str(archive.as_ref())?, path_str(outdir.as_ref())?, threads.max(1))
		.map_err(Error)
}

#[cfg(feature = "zip")]
fn path_str(path: &Path) -> Result<&str, Error> {
	path.to_str().ok_or_else(|| Error(format!("path is not UTF-8: {}", path.display())))
}