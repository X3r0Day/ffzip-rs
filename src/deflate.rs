//! Direct DEFLATE API. Compression uses the same 1 MiB chunk encoder as ZIP.
//!
//! Raw DEFLATE, zlib and gzip framing are supported. Use [`Compressor`] for
//! reusable encoding, [`EncoderWriter`] for a `Write` interface, and
//! [`Decompressor`] for incremental decoding.

use std::fmt;

pub use crate::stream::{DecoderReader, DeflateWriter};
use std::io::{self, Read, Write};

use crate::codec::inflate::{self, IncrementalDecoder};
use crate::codec::{
    Bits, Encoder, StoredRange, emit_stored_stream, emit_stream_blocks, stored_blocks,
};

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

/// Malformed compressed data or invalid stream framing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum InflateError {
    /// Corrupt or invalid DEFLATE data.
    DataError,
    /// Invalid zlib or gzip header or trailer.
    HeaderError,
    /// zlib Adler-32 or gzip CRC-32/size mismatch.
    ChecksumMismatch,
}

impl InflateError {
    /// Short description of the failure.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DataError => "invalid deflate data",
            Self::HeaderError => "invalid stream header",
            Self::ChecksumMismatch => "checksum mismatch",
        }
    }
}

impl fmt::Display for InflateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for InflateError {}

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

impl From<inflate::Error> for Error {
    fn from(value: inflate::Error) -> Self {
        match value {
            inflate::Error::BadData => Self::InvalidData(InflateError::DataError),
            inflate::Error::Truncated => Self::Truncated,
            inflate::Error::TrailingData => Self::TrailingData,
            inflate::Error::Finished => Self::Finished,
            inflate::Error::OutputTooSmall => Self::InvalidData(InflateError::DataError),
        }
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
            Self::Zlib(adler) => *adler = crate::codec::adler32::adler32(*adler, data),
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

const WINDOW: usize = 32 * 1024;

/// Stateful streaming DEFLATE encoder with a persistent 32 KiB match window.
///
/// Unlike [`Compressor`], which encodes independent 1 MiB chunks, `Deflate`
/// retains match history across calls and flush modes until [`DeflateFlush::FullFlush`]
/// or [`Deflate::reset`]. Input is buffered until a full internal block is
/// available or a flush mode requests completion, so a single `Finish` call
/// with at most [`CHUNK_SIZE`] bytes produces the same bytes as [`compress`].
///
/// Each `compress` call reports exactly how many input bytes it consumed and
/// output bytes it produced through the slice lengths the caller advances.
/// When `output` fills before the request completes, the method returns
/// [`Status::BufError`] with all progress already made retained; call it again
/// with the unconsumed input, a fresh output slice, and the same flush mode.
/// After [`DeflateFlush::Finish`] returns [`Status::StreamEnd`], only
/// [`Deflate::reset`] can make the encoder reusable.
pub struct Deflate {
    format: Format,
    level: CompressionLevel,
    frame: Frame,
    header_done: bool,
    bits: Bits,
    out_buf: Vec<u8>,
    out_pos: usize,
    in_buf: Vec<u8>,
    history: Vec<u8>,
    encoder: Encoder,
    tokens: Vec<u32>,
    ranges: Vec<StoredRange>,
    scratch: Vec<u8>,
    total_in: u64,
    total_out: u64,
    finished: bool,
    final_emitted: bool,
    marker_emitted: bool,
}

/// Alias for [`Deflate`] for callers that prefer an explicit streaming name.
pub type StreamEncoder = Deflate;

impl Deflate {
    /// Create a new streaming encoder for `format` and `level`.
    pub fn new(format: Format, level: CompressionLevel) -> Self {
        Self {
            format,
            level,
            frame: Frame::new(format),
            header_done: false,
            bits: Bits::new(0),
            out_buf: Vec::new(),
            out_pos: 0,
            in_buf: Vec::with_capacity(64 * 1024),
            history: Vec::with_capacity(WINDOW),
            encoder: Encoder::new(),
            tokens: Vec::new(),
            ranges: Vec::new(),
            scratch: Vec::new(),
            total_in: 0,
            total_out: 0,
            finished: false,
            final_emitted: false,
            marker_emitted: false,
        }
    }

    /// Return the configured stream format.
    pub fn format(&self) -> Format {
        self.format
    }

    /// Return the configured compression level.
    pub fn level(&self) -> CompressionLevel {
        self.level
    }

    /// Reset for a new stream with the same format and level, retaining
    /// allocated scratch memory.
    pub fn reset(&mut self) {
        self.frame = Frame::new(self.format);
        self.header_done = false;
        self.bits = Bits::new(0);
        self.out_buf.clear();
        self.out_pos = 0;
        self.in_buf.clear();
        self.history.clear();
        self.tokens.clear();
        self.ranges.clear();
        self.scratch.clear();
        self.total_in = 0;
        self.total_out = 0;
        self.finished = false;
        self.final_emitted = false;
        self.marker_emitted = false;
    }

    /// Total input bytes consumed since construction or reset.
    pub fn total_in(&self) -> u64 {
        self.total_in
    }

    /// Total output bytes produced to callers since construction or reset.
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    fn drain_output(&mut self, output: &mut [u8]) -> usize {
        let avail = self.out_buf.len() - self.out_pos;
        let n = avail.min(output.len());
        if n != 0 {
            output[..n].copy_from_slice(&self.out_buf[self.out_pos..self.out_pos + n]);
            self.out_pos += n;
            self.total_out += n as u64;
            if self.out_pos == self.out_buf.len() {
                self.out_buf.clear();
                self.out_pos = 0;
            }
        }
        n
    }

    fn update_history(&mut self) {
        let input_len = self.in_buf.len();
        if input_len >= WINDOW {
            self.history.clear();
            self.history
                .extend_from_slice(&self.in_buf[input_len - WINDOW..]);
        } else {
            let excess = (self.history.len() + input_len).saturating_sub(WINDOW);
            if excess != 0 {
                self.history.drain(..excess);
            }
            self.history.extend_from_slice(&self.in_buf);
        }
    }

    fn emit_pending(&mut self, last: bool) {
        let level = self.level.get();
        let input_len = self.in_buf.len();
        if last
            && self.history.is_empty()
            && self.bits.offset() == 0
            && input_len <= CHUNK_SIZE
        {
            let encoded = if level == 0 {
                stored_blocks(&self.in_buf, true)
            } else {
                self.encoder.encode(&self.in_buf, true, level)
            };
            self.bits.drain_bytes(&mut self.out_buf);
            self.out_buf.extend_from_slice(&encoded);
        } else if level == 0 || input_len == 0 {
            emit_stored_stream(&self.in_buf, last, &mut self.bits);
            self.bits.drain_bytes(&mut self.out_buf);
        } else {
            let all_stored = self.encoder.tokenize_stream(
                &self.history,
                &self.in_buf,
                level,
                &mut self.scratch,
                &mut self.tokens,
                &mut self.ranges,
            );
            if all_stored {
                emit_stored_stream(&self.in_buf, last, &mut self.bits);
            } else {
                emit_stream_blocks(
                    &self.in_buf,
                    &self.tokens,
                    &self.ranges,
                    last,
                    &mut self.bits,
                );
            }
            self.bits.drain_bytes(&mut self.out_buf);
        }
        self.update_history();
        self.in_buf.clear();
    }

    /// Compress `input` into `output` using the requested flush mode.
    ///
    /// The return value is [`Status::Ok`] when all input was consumed and the
    /// flush completed, [`Status::BufError`] when the output slice filled (or no
    /// progress was possible) before the request completed, and
    /// [`Status::StreamEnd`] once a finished stream and its trailer have been
    /// delivered. On `BufError`, advance the caller's input and output slices by
    /// the consumed/produced amounts inferred from the remaining slice lengths
    /// and retry with the same flush mode.
    ///
    /// Calling `compress` after `StreamEnd` returns [`Error::Finished`].
    pub fn compress(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        flush: DeflateFlush,
    ) -> Result<Status, Error> {
        if self.finished {
            return Err(Error::Finished);
        }
        if self.final_emitted && !input.is_empty() {
            return Err(Error::Finished);
        }
        if !self.header_done {
            self.frame.write_header(&mut self.out_buf, self.level)?;
            self.header_done = true;
        }
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        loop {
            if self.out_pos < self.out_buf.len() {
                let n = self.drain_output(&mut output[out_pos..]);
                out_pos += n;
                if self.out_pos < self.out_buf.len() {
                    return Ok(Status::BufError);
                }
            }
            if self.final_emitted {
                self.finished = true;
                self.marker_emitted = false;
                return Ok(Status::StreamEnd);
            }
            if in_pos < input.len() {
                let max_pending = CHUNK_SIZE.saturating_sub(self.history.len());
                if self.in_buf.len() >= max_pending {
                    self.emit_pending(false);
                    continue;
                }
                let room = max_pending - self.in_buf.len();
                let take = room.min(input.len() - in_pos);
                let chunk = &input[in_pos..in_pos + take];
                self.frame.update(chunk);
                self.in_buf.extend_from_slice(chunk);
                in_pos += take;
                self.total_in += take as u64;
                self.marker_emitted = false;
                continue;
            }
            match flush {
                DeflateFlush::NoFlush => {
                    self.marker_emitted = false;
                    return Ok(Status::Ok);
                }
                DeflateFlush::Finish => {
                    if !self.final_emitted {
                        self.emit_pending(true);
                        self.bits.finish_into(&mut self.out_buf);
                        let frame = std::mem::replace(&mut self.frame, Frame::new(self.format));
                        frame.write_trailer(&mut self.out_buf)?;
                        self.final_emitted = true;
                        self.marker_emitted = false;
                        continue;
                    }
                }
                DeflateFlush::PartialFlush
                | DeflateFlush::SyncFlush
                | DeflateFlush::FullFlush
                | DeflateFlush::Block => {
                    if !self.marker_emitted {
                        if !self.in_buf.is_empty() {
                            self.emit_pending(false);
                        }
                        match flush {
                            DeflateFlush::PartialFlush => {
                                self.bits.put(2, 3);
                                self.bits.put(0, 7);
                                self.bits.drain_bytes(&mut self.out_buf);
                            }
                            DeflateFlush::SyncFlush => {
                                self.bits.put(0, 3);
                                self.bits.align();
                                self.bits.put_raw(&[0, 0, 0xff, 0xff]);
                                self.bits.drain_bytes(&mut self.out_buf);
                            }
                            DeflateFlush::FullFlush => {
                                self.bits.put(0, 3);
                                self.bits.align();
                                self.bits.put_raw(&[0, 0, 0xff, 0xff]);
                                self.bits.drain_bytes(&mut self.out_buf);
                                self.history.clear();
                            }
                            DeflateFlush::Block => {}
                            _ => unreachable!(),
                        }
                        self.marker_emitted = true;
                        continue;
                    } else {
                        self.marker_emitted = false;
                        return Ok(Status::Ok);
                    }
                }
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

/// Flush mode for the stateful streaming encoder.
///
/// The modes follow zlib's `deflate` conventions while keeping FFZIP's
/// portable bit writer and persistent 32 KiB match window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DeflateFlush {
    /// Buffer input and emit complete blocks when the internal block fills.
    #[default]
    NoFlush,
    /// Complete the current block and append an empty fixed-codes block (10 bits).
    PartialFlush,
    /// Complete the current block, byte-align, and append an empty stored block.
    SyncFlush,
    /// Like [`DeflateFlush::SyncFlush`], then reset match history and state.
    FullFlush,
    /// Finish the stream with a final block and format trailer.
    Finish,
    /// Complete the current block at a non-byte boundary without padding.
    Block,
}

/// Result status of a streaming inflate call, matching zlib's `inflate`
/// contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Progress was made, or the requested [flush](InflateFlush) stop point was
    /// reached before the end of the stream. More input or output may be
    /// needed.
    Ok,
    /// No forward progress is possible with the supplied input and output
    /// buffers, or [`InflateFlush::Finish`] was requested before the stream
    /// ended. This is not fatal: supply more input/output (or continue with
    /// another flush) and call again.
    BufError,
    /// The final block and any zlib/gzip trailer were consumed and verified.
    /// Later calls keep returning `StreamEnd` until [`Inflate::reset`].
    StreamEnd,
}

/// Flush and stop-point request for [`Inflate::decompress`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InflateFlush {
    /// Decode as much input as fits in the output buffer. Stop at input or
    /// output exhaustion, or at stream end.
    #[default]
    NoFlush,
    /// Like [`NoFlush`](Self::NoFlush), but a call with no forward progress
    /// reports [`Status::BufError`] instead of [`Status::Ok`]. A complete
    /// byte-aligned sync-flush point is consumed and reported as `Ok`.
    SyncFlush,
    /// Assert that no more input will be supplied. Returns
    /// [`Status::StreamEnd`] only if the stream and trailer are complete;
    /// otherwise returns [`Status::BufError`] even if progress was made.
    Finish,
    /// Stop after completing the current deflate block and before reading the
    /// next block header. A call that starts exactly on a block boundary
    /// advances past that boundary and stops at the following block end.
    Block,
    /// Like [`Block`](Self::Block), but also stop immediately after each
    /// deflate block header (including dynamic code tables) and before
    /// decoding that block's payload.
    Trees,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DecStage {
    Header,
    Body,
    Trailer,
    Done,
}

/// Stateful streaming decoder backed by the native portable decoder.
///
/// Accepts raw DEFLATE, zlib and gzip streams, including match history across
/// arbitrary block boundaries. The call contract mirrors zlib's `inflate`:
/// each [`decompress`](Inflate::decompress) call consumes a prefix of `input`
/// and fills a prefix of `output`; advance both slices by the per-call
/// [`Progress`] counts before calling again. Empty input or output slices are
/// valid and allow arbitrary chunk boundaries, including mid-match pauses.
/// Malformed data and checksum failures return [`Error`] and leave the decoder
/// in a failed state until [`reset`](Inflate::reset).
pub struct Inflate {
    format: Format,
    raw: IncrementalDecoder,
    stage: DecStage,
    header: Vec<u8>,
    adler: u32,
    crc: crc32fast::Hasher,
    size: u32,
    trailer: [u8; 8],
    trailer_len: usize,
    total_in: u64,
    total_out: u64,
    last_consumed: usize,
    last_produced: usize,
    finished: bool,
    failed: Option<InflateError>,
}
impl Inflate {
    /// Initialize a decoder for one raw, zlib or gzip stream.
    pub fn new(format: Format) -> Self {
        Self {
            format,
            raw: IncrementalDecoder::new(),
            stage: if format == Format::Raw {
                DecStage::Body
            } else {
                DecStage::Header
            },
            header: Vec::with_capacity(16),
            adler: 1,
            crc: crc32fast::Hasher::new(),
            size: 0,
            trailer: [0; 8],
            trailer_len: 0,
            total_in: 0,
            total_out: 0,
            last_consumed: 0,
            last_produced: 0,
            finished: false,
            failed: None,
        }
    }

    /// Reset state for another stream in the same format.
    pub fn reset(&mut self) {
        self.raw.reset();
        self.stage = if self.format == Format::Raw {
            DecStage::Body
        } else {
            DecStage::Header
        };
        self.header.clear();
        self.adler = 1;
        self.crc = crc32fast::Hasher::new();
        self.size = 0;
        self.trailer = [0; 8];
        self.trailer_len = 0;
        self.total_in = 0;
        self.total_out = 0;
        self.last_consumed = 0;
        self.last_produced = 0;
        self.finished = false;
        self.failed = None;
    }

    /// Return the framing format configured for this decoder.
    pub fn format(&self) -> Format {
        self.format
    }

    /// True once the final block and any trailer have been consumed.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    fn update_checksum(&mut self, data: &[u8]) {
        match self.format {
            Format::Raw => {}
            Format::Zlib => self.adler = crate::codec::adler32::adler32(self.adler, data),
            Format::Gzip => {
                self.crc.update(data);
                self.size = self.size.wrapping_add(data.len() as u32);
            }
        }
    }

    fn validate_trailer(&self) -> Result<(), Error> {
        match self.format {
            Format::Raw => Ok(()),
            Format::Zlib => {
                let want = u32::from_be_bytes(self.trailer[..4].try_into().unwrap());
                if want == self.adler {
                    Ok(())
                } else {
                    Err(Error::InvalidData(InflateError::ChecksumMismatch))
                }
            }
            Format::Gzip => {
                let want_crc = u32::from_le_bytes(self.trailer[..4].try_into().unwrap());
                let want_size = u32::from_le_bytes(self.trailer[4..8].try_into().unwrap());
                if want_crc == self.crc.clone().finalize() && want_size == self.size {
                    Ok(())
                } else {
                    Err(Error::InvalidData(InflateError::ChecksumMismatch))
                }
            }
        }
    }

    fn parse_header(&self) -> Result<Option<usize>, Error> {
        let buf = &self.header;
        match self.format {
            Format::Raw => Ok(Some(0)),
            Format::Zlib => {
                if buf.len() < 2 {
                    return Ok(None);
                }
                let cmf = buf[0];
                let flg = buf[1];
                if (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0
                    || cmf & 0x0F != 8
                    || cmf >> 4 > 7
                    || flg & 0x20 != 0
                {
                    return Err(Error::InvalidData(InflateError::HeaderError));
                }
                Ok(Some(2))
            }
            Format::Gzip => {
                if buf.len() < 10 {
                    return Ok(None);
                }
                if buf[0] != 0x1F || buf[1] != 0x8B || buf[2] != 8 || buf[3] & 0xE0 != 0 {
                    return Err(Error::InvalidData(InflateError::HeaderError));
                }
                let flags = buf[3];
                let mut idx = 10usize;
                if flags & 0x04 != 0 {
                    if buf.len() < idx + 2 {
                        return Ok(None);
                    }
                    let xlen = u16::from_le_bytes([buf[idx], buf[idx + 1]]) as usize;
                    idx += 2;
                    if buf.len() < idx + xlen {
                        return Ok(None);
                    }
                    idx += xlen;
                }
                if flags & 0x08 != 0 {
                    match buf[idx..].iter().position(|&b| b == 0) {
                        Some(pos) => idx += pos + 1,
                        None => return Ok(None),
                    }
                }
                if flags & 0x10 != 0 {
                    match buf[idx..].iter().position(|&b| b == 0) {
                        Some(pos) => idx += pos + 1,
                        None => return Ok(None),
                    }
                }
                if flags & 0x02 != 0 {
                    if buf.len() < idx + 2 {
                        return Ok(None);
                    }
                    let want = u16::from_le_bytes([buf[idx], buf[idx + 1]]);
                    let got = (crc32fast::hash(&buf[..idx]) & 0xFFFF) as u16;
                    if want != got {
                        return Err(Error::InvalidData(InflateError::HeaderError));
                    }
                    idx += 2;
                }
                if idx != buf.len() {
                    return Err(Error::InvalidData(InflateError::HeaderError));
                }
                Ok(Some(idx))
            }
        }
    }

    fn fail(
        &mut self,
        in_pos: usize,
        out_pos: usize,
        error: Error,
    ) -> Result<(Status, Progress), Error> {
        self.total_in += in_pos as u64;
        self.total_out += out_pos as u64;
        self.last_consumed = in_pos;
        self.last_produced = out_pos;
        if let Error::InvalidData(e) = &error {
            self.failed = Some(*e);
        }
        Err(error)
    }

    /// Decode into caller-owned buffers using zlib-like flush and status
    /// semantics. Advance `input` by [`Progress::consumed`] and `output` by
    /// [`Progress::produced`] before calling again; use
    /// [`decompress_with_progress`](Self::decompress_with_progress) to obtain
    /// those counts directly.
    ///
    /// [`Status::StreamEnd`] is returned once the final block and any framing
    /// trailer are consumed and verified; trailing input is left unconsumed.
    /// Later calls return `StreamEnd` without consuming input until `reset`.
    pub fn decompress(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        flush: InflateFlush,
    ) -> Result<Status, Error> {
        self.decompress_with_progress(input, output, flush)
            .map(|(status, _)| status)
    }

    /// Same as [`decompress`](Self::decompress), also returning the per-call
    /// [`Progress`].
    pub fn decompress_with_progress(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        flush: InflateFlush,
    ) -> Result<(Status, Progress), Error> {
        if self.finished {
            self.last_consumed = 0;
            self.last_produced = 0;
            return Ok((
                Status::StreamEnd,
                Progress {
                    consumed: 0,
                    produced: 0,
                    finished: true,
                },
            ));
        }
        if let Some(e) = self.failed {
            self.last_consumed = 0;
            self.last_produced = 0;
            return Err(Error::InvalidData(e));
        }
        let stop = match flush {
            InflateFlush::Block => inflate::StopMode::Block,
            InflateFlush::Trees => inflate::StopMode::Trees,
            InflateFlush::NoFlush | InflateFlush::SyncFlush | InflateFlush::Finish => {
                inflate::StopMode::None
            }
        };
        let stage_at_entry = self.stage;
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        let mut reached_end = false;
        loop {
            match self.stage {
                DecStage::Done => {
                    self.finished = true;
                    reached_end = true;
                    break;
                }
                DecStage::Header => {
                    let mut header_done = false;
                    while in_pos < input.len() {
                        self.header.push(input[in_pos]);
                        in_pos += 1;
                        match self.parse_header() {
                            Ok(Some(_)) => {
                                self.stage = DecStage::Body;
                                header_done = true;
                                break;
                            }
                            Ok(None) => {
                                if self.header.len() > (1 << 20) {
                                    return self.fail(
                                        in_pos,
                                        out_pos,
                                        Error::InvalidData(InflateError::HeaderError),
                                    );
                                }
                            }
                            Err(error) => return self.fail(in_pos, out_pos, error),
                        }
                    }
                    if !header_done {
                        break;
                    }
                }
                DecStage::Body => {
                    // Never let the raw decoder prefetch input (possibly a
                    // zlib/gzip trailer) into its bit buffer when the caller
                    // supplied no output capacity. Header/trailer stages may
                    // still consume framing bytes.
                    if output.is_empty() && self.format != Format::Raw {
                        break;
                    }
                    // zlib skips the Z_BLOCK/Z_TREES stop check when a call
                    // begins at a block boundary, but not when a zlib/gzip
                    // header in this same call just transitioned into the body.
                    let skip_start_boundary = stage_at_entry == DecStage::Body;
                    let p = match self.raw.decode_with_stop(
                        &input[in_pos..],
                        &mut output[out_pos..],
                        stop,
                        skip_start_boundary,
                    ) {
                        Ok(p) => p,
                        Err(e) => return self.fail(in_pos, out_pos, Error::from(e)),
                    };
                    in_pos += p.consumed;
                    out_pos += p.produced;
                    if p.produced > 0 {
                        let start = out_pos - p.produced;
                        self.update_checksum(&output[start..out_pos]);
                    }
                    if p.boundary != inflate::Boundary::None {
                        break;
                    }
                    if p.finished {
                        self.stage = if self.format == Format::Raw {
                            DecStage::Done
                        } else {
                            DecStage::Trailer
                        };
                    } else {
                        break;
                    }
                }
                DecStage::Trailer => {
                    let need = match self.format {
                        Format::Zlib => 4,
                        Format::Gzip => 8,
                        Format::Raw => 0,
                    };
                    while self.trailer_len < need && in_pos < input.len() {
                        self.trailer[self.trailer_len] = input[in_pos];
                        self.trailer_len += 1;
                        in_pos += 1;
                    }
                    if self.trailer_len < need {
                        break;
                    }
                    if let Err(error) = self.validate_trailer() {
                        return self.fail(in_pos, out_pos, error);
                    }
                    self.stage = DecStage::Done;
                    self.finished = true;
                    reached_end = true;
                    break;
                }
            }
        }
        self.total_in += in_pos as u64;
        self.total_out += out_pos as u64;
        self.last_consumed = in_pos;
        self.last_produced = out_pos;
        let status = if reached_end {
            Status::StreamEnd
        } else if flush == InflateFlush::Finish || (in_pos == 0 && out_pos == 0) {
            Status::BufError
        } else {
            Status::Ok
        };
        Ok((
            status,
            Progress {
                consumed: in_pos,
                produced: out_pos,
                finished: reached_end,
            },
        ))
    }

    /// Progress from the most recent call.
    pub fn last_progress(&self) -> Progress {
        Progress {
            consumed: self.last_consumed,
            produced: self.last_produced,
            finished: self.finished,
        }
    }

    /// Total input bytes consumed since construction or reset.
    pub fn total_in(&self) -> u64 {
        self.total_in
    }
    /// Total output bytes produced since construction or reset.
    pub fn total_out(&self) -> u64 {
        self.total_out
    }
}

/// Stateful DEFLATE decoder backed by the native decoder. This is the
/// original simple sink-oriented wrapper around [`Inflate`]; callers that
/// need zlib-style flush/status control should use [`Inflate`] directly.
pub struct Decompressor {
    inner: Inflate,
    finished: bool,
}
impl Decompressor {
    /// Initialize the decoder for a single raw, zlib or gzip stream.
    pub fn new(format: Format) -> Self {
        Self {
            inner: Inflate::new(format),
            finished: false,
        }
    }

    /// Return the configured stream format.
    pub fn format(&self) -> Format {
        self.inner.format()
    }

    /// Reset state for another stream in the same format.
    pub fn reset(&mut self) {
        self.inner.reset();
        self.finished = false;
    }

    /// Decode into caller-owned buffers. Inspect both counts and advance the
    /// corresponding slices before calling again. If no progress is possible,
    /// supply more input or output capacity. Reset after completion or errors.
    pub fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error> {
        if self.finished {
            return Err(Error::Finished);
        }
        let (status, progress) =
            self.inner
                .decompress_with_progress(input, output, InflateFlush::NoFlush)?;
        if status == Status::StreamEnd {
            self.finished = true;
        }
        Ok(Progress {
            consumed: progress.consumed,
            produced: progress.produced,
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
    let limit = max_output.min(usize::MAX as u64) as usize;
    let heuristic = input.len().saturating_mul(4).max(64 * 1024);
    let mut cap = limit.min(heuristic).min(64 << 20).max(1);
    let mut out = vec![0u8; cap];
    let mut decoder = Inflate::new(format);
    let mut in_pos = 0usize;
    let mut produced = 0usize;
    loop {
        if produced == cap {
            if produced as u64 >= max_output {
                // Output is full at the caller's limit. Probe with a one-byte
                // scratch buffer so the decoder can consume a final EOB and
                // trailer without exceeding the limit; any extra decoded byte
                // is an actual limit violation.
                let mut scratch = [0u8; 1];
                loop {
                    let (_, p) = decoder.decompress_with_progress(
                        &input[in_pos..],
                        &mut scratch,
                        InflateFlush::NoFlush,
                    )?;
                    in_pos += p.consumed;
                    if p.produced > 0 {
                        return Err(Error::OutputLimitExceeded { limit: max_output });
                    }
                    if p.finished {
                        if in_pos != input.len() {
                            return Err(Error::TrailingData);
                        }
                        out.truncate(produced);
                        return Ok(out);
                    }
                    if p.consumed == 0 && p.produced == 0 {
                        if in_pos == input.len() {
                            return Err(Error::Truncated);
                        }
                        return Err(Error::InvalidData(InflateError::DataError));
                    }
                }
            }
            let next = cap.saturating_mul(2).max(cap + 1);
            let next = next.min(limit.max(1));
            if next <= cap {
                return Err(Error::OutputLimitExceeded { limit: max_output });
            }
            out.resize(next, 0);
            cap = next;
        }
        let (_, p) = decoder.decompress_with_progress(
            &input[in_pos..],
            &mut out[produced..cap],
            InflateFlush::NoFlush,
        )?;
        in_pos += p.consumed;
        produced += p.produced;
        if produced as u64 > max_output {
            return Err(Error::OutputLimitExceeded { limit: max_output });
        }
        if p.finished {
            if in_pos != input.len() {
                return Err(Error::TrailingData);
            }
            out.truncate(produced);
            return Ok(out);
        }
        if p.consumed == 0 && p.produced == 0 {
            if produced == cap && (produced as u64) < max_output {
                continue;
            }
            if in_pos == input.len() {
                return Err(Error::Truncated);
            }
            return Err(Error::InvalidData(InflateError::DataError));
        }
    }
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
