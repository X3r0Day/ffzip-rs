//! Direct DEFLATE API. Compression uses the same 1 MiB chunk encoder as ZIP.
//!
//! Raw DEFLATE, zlib and gzip framing are supported. Use [`Compressor`] for
//! reusable encoding, [`EncoderWriter`] for a `Write` interface, and
//! [`Decompressor`] for incremental decoding.

use std::fmt;
use std::io::{self, Read, Write};

use crate::codec::{Encoder, stored_blocks};
use zlib_rs::{Inflate, InflateError, InflateFlush, Status};

/// Maximum input size for one independently encoded DEFLATE chunk.
pub const CHUNK_SIZE: usize = 1 << 20;
const DECODE_BUFFER: usize = 1 << 17;

/// A validated compression level, in the range 0 through 9.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompressionLevel(u32);

impl CompressionLevel {
    /// Store blocks without matching.
    pub const NONE: Self = Self(0);
    /// Fastest compression.
    pub const FAST: Self = Self(1);
    /// General-purpose compression.
    pub const DEFAULT: Self = Self(6);
    /// Highest compression level.
    pub const BEST: Self = Self(9);

    /// Validate a numeric compression level.
    pub const fn new(level: u32) -> Result<Self, Error> {
        if level <= 9 {
            Ok(Self(level))
        } else {
            Err(Error::InvalidLevel(level))
        }
    }

    /// Return the numeric compression level.
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for CompressionLevel {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u32> for CompressionLevel {
    type Error = Error;
    fn try_from(level: u32) -> Result<Self, Error> {
        Self::new(level)
    }
}

/// Stream framing. The DEFLATE payload is identical for all three formats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    /// RFC 1951 DEFLATE, without a header or checksum.
    #[default]
    Raw,
    /// RFC 1950 zlib stream with Adler-32 integrity checking.
    Zlib,
    /// RFC 1952 single-member gzip stream with CRC-32 and input size.
    Gzip,
}

/// Errors returned by the direct compression and decompression API.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    InvalidLevel(u32),
    ChunkTooLarge { len: usize },
    Io(io::Error),
    InvalidData(InflateError),
    Truncated,
    TrailingData,
    OutputLimitExceeded { limit: u64 },
    Finished,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLevel(level) => {
                write!(f, "invalid compression level {level}: expected 0..=9")
            }
            Self::ChunkTooLarge { len } => {
                write!(f, "chunk contains {len} bytes; maximum is {CHUNK_SIZE}")
            }
            Self::Io(e) => e.fmt(f),
            Self::InvalidData(e) => write!(f, "inflate failed: {}", e.as_str()),
            Self::Truncated => f.write_str("truncated DEFLATE stream"),
            Self::TrailingData => f.write_str("trailing data after stream"),
            Self::OutputLimitExceeded { limit } => {
                write!(f, "decompressed output exceeds {limit} bytes")
            }
            Self::Finished => f.write_str("decoder has finished; reset before reuse"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Byte counts from a successful stream operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamStats {
    pub input_bytes: u64,
    pub output_bytes: u64,
}

/// Reusable compressor. Match history is reset between chunks, while scratch
/// allocations are retained. A compressor requires exclusive access; create
/// one per worker when processing independent chunks in parallel.
pub struct Compressor {
    encoder: Encoder,
    level: CompressionLevel,
}
impl Compressor {
    /// Create a compressor at the specified level.
    pub fn new(level: CompressionLevel) -> Self {
        Self {
            encoder: Encoder::new(),
            level,
        }
    }

    /// Return the current compression level.
    pub fn level(&self) -> CompressionLevel {
        self.level
    }

    /// Change the compression level without discarding allocated scratch space.
    pub fn set_level(&mut self, level: CompressionLevel) {
        self.level = level;
    }

    #[inline]
    fn encode(&mut self, input: &[u8], last: bool) -> Vec<u8> {
        if self.level == CompressionLevel::NONE {
            stored_blocks(input, last)
        } else {
            self.encoder.encode(input, last, self.level.get())
        }
    }

    /// Encode at most [`CHUNK_SIZE`] bytes as raw DEFLATE.
    ///
    /// Non-final fragments end at a byte boundary and may be concatenated in
    /// input order. Mark exactly the last fragment final. This method does not
    /// include a zlib/gzip header or checksum.
    pub fn compress_chunk(&mut self, input: &[u8], last: bool) -> Result<Vec<u8>, Error> {
        if input.len() > CHUNK_SIZE {
            return Err(Error::ChunkTooLarge { len: input.len() });
        }
        Ok(self.encode(input, last))
    }

    /// Compress a slice, including empty input, as one complete stream.
    pub fn compress(&mut self, input: &[u8], format: Format) -> Result<Vec<u8>, Error> {
        if format == Format::Raw {
            if input.len() <= CHUNK_SIZE {
                return Ok(self.encode(input, true));
            }
            // Reuse the first fragment's allocation; a raw stream needs no framing.
            let mut chunks = input.chunks(CHUNK_SIZE);
            let first = chunks.next().expect("nonempty input");
            let mut out = self.encode(first, false);
            let rem = chunks.len();
            for (i, chunk) in chunks.enumerate() {
                out.extend_from_slice(&self.encode(chunk, i + 1 == rem));
            }
            return Ok(out);
        }
        let mut out = Vec::new();
        self.compress_to(input, &mut out, format)?;
        Ok(out)
    }

    /// Compress a slice into a writer without allocating the entire output.
    /// The caller controls writer buffering and flushing.
    pub fn compress_to<W: Write>(
        &mut self,
        input: &[u8],
        mut out: W,
        format: Format,
    ) -> Result<StreamStats, Error> {
        let mut frame = Frame::new(format);
        let mut output_bytes = frame.write_header(&mut out, self.level)?;
        if input.is_empty() {
            output_bytes += write_fragment(&mut out, &self.encode(input, true))?;
        } else {
            let chunks = input.chunks(CHUNK_SIZE);
            let n = chunks.len();
            for (i, chunk) in chunks.enumerate() {
                frame.update(chunk);
                output_bytes += write_fragment(&mut out, &self.encode(chunk, i + 1 == n))?;
            }
        }
        output_bytes += frame.write_trailer(&mut out)?;
        Ok(StreamStats {
            input_bytes: input.len() as u64,
            output_bytes,
        })
    }

    /// Compress a reader to a writer with a reusable 1 MiB input buffer and
    /// one byte of lookahead. Short reads are assembled into full chunks, so
    /// output is independent of the reader's read sizes.
    pub fn compress_reader<R: Read, W: Write>(
        &mut self,
        mut input: R,
        mut out: W,
        format: Format,
    ) -> Result<StreamStats, Error> {
        let mut frame = Frame::new(format);
        let mut stats = StreamStats {
            input_bytes: 0,
            output_bytes: frame.write_header(&mut out, self.level)?,
        };
        let mut buf = vec![0; CHUNK_SIZE + 1];
        let mut filled = 0;
        loop {
            while filled < buf.len() {
                match input.read(&mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            let last = filled <= CHUNK_SIZE;
            let len = filled.min(CHUNK_SIZE);
            let chunk = &buf[..len];
            stats.input_bytes += len as u64;
            frame.update(chunk);
            stats.output_bytes += write_fragment(&mut out, &self.encode(chunk, last))?;
            if last {
                break;
            }
            buf[0] = buf[CHUNK_SIZE];
            filled = 1;
        }
        stats.output_bytes += frame.write_trailer(&mut out)?;
        Ok(stats)
    }
}

/// Compress a complete input using a fresh compressor.
pub fn compress(input: &[u8], level: CompressionLevel, format: Format) -> Result<Vec<u8>, Error> {
    Compressor::new(level).compress(input, format)
}

fn write_fragment(out: &mut impl Write, bytes: &[u8]) -> io::Result<u64> {
    out.write_all(bytes)?;
    Ok(bytes.len() as u64)
}

fn flush_sink(out: &mut impl Write) -> io::Result<()> {
    loop {
        match out.flush() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

enum Frame {
    Raw,
    Zlib(u32),
    Gzip { crc: crc32fast::Hasher, size: u32 },
}
impl Frame {
    fn new(format: Format) -> Self {
        match format {
            Format::Raw => Self::Raw,
            Format::Zlib => Self::Zlib(1),
            Format::Gzip => Self::Gzip {
                crc: crc32fast::Hasher::new(),
                size: 0,
            },
        }
    }
    fn write_header(&self, out: &mut impl Write, level: CompressionLevel) -> io::Result<u64> {
        match self {
            Self::Raw => Ok(0),
            Self::Zlib(_) => {
                let flg = match level.get() {
                    0..=1 => 0u8,
                    2..=5 => 1 << 6,
                    6 => 2 << 6,
                    _ => 3 << 6,
                };
                let fcheck = ((31 - ((0x7800u16 | u16::from(flg)) % 31)) % 31) as u8;
                write_fragment(out, &[0x78, flg | fcheck])
            }
            Self::Gzip { .. } => {
                let xfl = match level.get() {
                    1 => 4,
                    9 => 2,
                    _ => 0,
                };
                write_fragment(out, &[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, xfl, 255])
            }
        }
    }
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Raw => {}
            Self::Zlib(adler) => *adler = zlib_rs::adler32::adler32(*adler, data),
            Self::Gzip { crc, size } => {
                crc.update(data);
                *size = size.wrapping_add(data.len() as u32);
            }
        }
    }
    fn write_trailer(self, out: &mut impl Write) -> io::Result<u64> {
        match self {
            Self::Raw => Ok(0),
            Self::Zlib(adler) => write_fragment(out, &adler.to_be_bytes()),
            Self::Gzip { crc, size } => {
                let mut tail = [0; 8];
                tail[..4].copy_from_slice(&crc.finalize().to_le_bytes());
                tail[4..].copy_from_slice(&size.to_le_bytes());
                write_fragment(out, &tail)
            }
        }
    }
}

/// A buffered compressor implementing `std::io::Write`.
///
/// Writes of any size are assembled into 1 MiB chunks. [`Write::flush`] makes
/// all input written so far available to a decoder, without ending the stream.
/// Flushing a partial chunk starts a new chunk on the next write and can reduce
/// compression. With no explicit flushes, output matches [`Compressor::compress`].
/// Call [`EncoderWriter::finish`] to emit the final block and trailer. Dropping
/// an unfinished writer does not finalize the stream.
pub struct EncoderWriter<W: Write> {
    inner: W,
    compressor: Compressor,
    frame: Frame,
    pending: Vec<u8>,
    failed: bool,
}
impl<W: Write> EncoderWriter<W> {
    /// Create a writer and emit the format header.
    pub fn new(mut inner: W, level: CompressionLevel, format: Format) -> io::Result<Self> {
        let frame = Frame::new(format);
        frame.write_header(&mut inner, level)?;
        Ok(Self {
            inner,
            compressor: Compressor::new(level),
            frame,
            pending: Vec::with_capacity(CHUNK_SIZE),
            failed: false,
        })
    }

    fn check(&self) -> io::Result<()> {
        if self.failed {
            Err(io::Error::other(
                "encoder writer cannot resume after an output error",
            ))
        } else {
            Ok(())
        }
    }

    fn emit(&mut self, last: bool) -> io::Result<()> {
        self.check()?;
        let encoded = self.compressor.encode(&self.pending, last);
        if let Err(e) = self.inner.write_all(&encoded) {
            self.failed = true;
            return Err(e);
        }
        self.frame.update(&self.pending);
        self.pending.clear();
        Ok(())
    }

    /// Finish the complete stream, flush the underlying writer, and return it.
    pub fn finish(mut self) -> io::Result<W> {
        self.emit(true)?;
        self.frame.write_trailer(&mut self.inner)?;
        flush_sink(&mut self.inner)?;
        Ok(self.inner)
    }
}
impl<W: Write> Write for EncoderWriter<W> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        self.check()?;
        if input.is_empty() {
            return Ok(0);
        }
        // Delay a full chunk until another input byte establishes it is non-final.
        if self.pending.len() == CHUNK_SIZE {
            self.emit(false)?;
        }
        let count = input.len().min(CHUNK_SIZE - self.pending.len());
        self.pending.extend_from_slice(&input[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check()?;
        if !self.pending.is_empty() {
            self.emit(false)?;
        }
        flush_sink(&mut self.inner)
    }
}

/// Progress from one incremental decode call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Input bytes consumed during this call.
    pub consumed: usize,
    /// Output bytes initialized during this call.
    pub produced: usize,
    /// True once the final block and any format trailer have been consumed.
    pub finished: bool,
}

/// Stateful DEFLATE decoder using zlib-rs directly. Accepts ordinary DEFLATE
/// streams, including streams with match history across arbitrary block boundaries.
pub struct Decompressor {
    inner: Inflate,
    format: Format,
    finished: bool,
}
impl Decompressor {
    /// Initialize the decoder for a single raw, zlib or gzip stream.
    pub fn new(format: Format) -> Self {
        let inner = match format {
            Format::Raw => Inflate::new(false, 15),
            Format::Zlib => Inflate::new(true, 15),
            Format::Gzip => Inflate::new(true, 31),
        };
        Self {
            inner,
            format,
            finished: false,
        }
    }

    /// Reset state for another stream in the same format.
    pub fn reset(&mut self) {
        self.finished = false;
        match self.format {
            Format::Raw => self.inner.reset(false),
            Format::Zlib => self.inner.reset(true),
            Format::Gzip => self.inner = Inflate::new(true, 31),
        }
    }

    /// Decode into caller-owned buffers. Inspect both counts and advance the
    /// corresponding slices before calling again. If no progress is possible,
    /// supply more input or output capacity. Reset after completion or errors.
    pub fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error> {
        if self.finished {
            return Err(Error::Finished);
        }
        let before_in = self.inner.total_in();
        let before_out = self.inner.total_out();
        let status = self
            .inner
            .decompress(input, output, InflateFlush::NoFlush)
            .map_err(Error::InvalidData)?;
        self.finished = status == Status::StreamEnd;
        Ok(Progress {
            consumed: (self.inner.total_in() - before_in) as usize,
            produced: (self.inner.total_out() - before_out) as usize,
            finished: self.finished,
        })
    }

    /// Total input bytes consumed since construction or reset.
    pub fn total_in(&self) -> u64 {
        self.inner.total_in()
    }
    /// Total output bytes produced since construction or reset.
    pub fn total_out(&self) -> u64 {
        self.inner.total_out()
    }
}

/// Decompress exactly one stream to a vector, enforcing the caller's output
/// limit. Rejects truncated streams and trailing data; concatenated gzip
/// members are not accepted by this convenience function.
pub fn decompress(input: &[u8], format: Format, max_output: u64) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    decompress_reader(input, &mut out, format, max_output)?;
    Ok(out)
}

/// Decode exactly one stream from a reader to a writer with bounded buffers
/// and an explicit maximum output size. The reader is consumed through EOF
/// to reject trailing data. Output already written is not rolled back on errors.
pub fn decompress_reader<R: Read, W: Write>(
    mut input: R,
    mut out: W,
    format: Format,
    max_output: u64,
) -> Result<StreamStats, Error> {
    let mut decoder = Decompressor::new(format);
    let mut inbuf = vec![0; DECODE_BUFFER];
    let mut outbuf = vec![0; DECODE_BUFFER];
    let mut at = 0;
    let mut len = 0;
    let mut eof = false;
    loop {
        if at == len && !eof {
            len = read_retry(&mut input, &mut inbuf)?;
            at = 0;
            eof = len == 0;
        }
        // A one-byte probe at the limit lets a stream consume a checksum
        // trailer without allocating or writing beyond the caller's limit.
        let remaining = max_output.saturating_sub(decoder.total_out());
        let capacity = remaining.min(DECODE_BUFFER as u64).max(1) as usize;
        let p = decoder.decode(&inbuf[at..len], &mut outbuf[..capacity])?;
        at += p.consumed;
        if decoder.total_out() > max_output {
            return Err(Error::OutputLimitExceeded { limit: max_output });
        }
        out.write_all(&outbuf[..p.produced])?;
        if p.finished {
            if at < len || !eof && read_retry(&mut input, &mut inbuf[..1])? != 0 {
                return Err(Error::TrailingData);
            }
            return Ok(StreamStats {
                input_bytes: decoder.total_in(),
                output_bytes: decoder.total_out(),
            });
        }
        if p.consumed == 0 && p.produced == 0 {
            if eof {
                return Err(Error::Truncated);
            }
            // Supplying the complete available buffer with spare output should
            // either make progress or request additional input at its end.
            if at == len {
                continue;
            }
            return Err(Error::InvalidData(InflateError::DataError));
        }
    }
}

fn read_retry(input: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match input.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

// Used by the archive worker to retain the original allocation-free inflate
// behavior, directly through zlib-rs rather than through flate2.
#[cfg(feature = "zip")]
pub(crate) fn inflate_vec(
    inflate: &mut Inflate,
    input: &[u8],
    output: &mut Vec<u8>,
) -> Result<Status, InflateError> {
    let before = inflate.total_out();
    let status =
        inflate.decompress_uninit(input, output.spare_capacity_mut(), InflateFlush::NoFlush)?;
    let produced = (inflate.total_out() - before) as usize;
    let old_len = output.len();
    assert!(produced <= output.capacity() - old_len);
    // SAFETY: zlib-rs reports bytes written into the exclusive spare-capacity
    // slice via total_out. The preceding assertion establishes its bounds.
    unsafe {
        output.set_len(old_len + produced);
    }
    Ok(status)
}

#[cfg(test)]
mod exact_tests {
    use super::*;

    #[test]
    fn public_api_is_exactly_the_archive_encoder() {
        let mut codec = Encoder::new();
        let mut api = Compressor::new(CompressionLevel::BEST);
        let mut data = Vec::with_capacity(CHUNK_SIZE);
        let mut state = 0x12345678u32;
        for i in 0..CHUNK_SIZE {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            data.push(if i % 121 < 19 {
                state as u8
            } else {
                b"abcdef012345"[i % 12]
            });
        }
        for level in 1..=9 {
            api.set_level(CompressionLevel::new(level).unwrap());
            for size in [0, 1, 16384, 128 * 1024, CHUNK_SIZE] {
                for last in [false, true] {
                    assert_eq!(
                        api.compress_chunk(&data[..size], last).unwrap(),
                        codec.encode(&data[..size], last, level)
                    );
                }
            }
        }
    }
}
