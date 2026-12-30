//! Ergonomic streaming adapters over the native DEFLATE codec.
//!
//! [`DecoderReader`] turns a `Read`-based compressed stream into a lazy,
//! bounded-memory `Read` adapter. It decodes directly into the caller's output
//! slice, retries interrupted inner reads, validates zlib/gzip headers and
//! trailers before reporting EOF, and leaves any read-ahead bytes available
//! through [`DecoderReader::unconsumed`] / [`DecoderReader::into_parts`].

use std::io::{self, Read};

use crate::deflate::{Decompressor, Error as DeflateError, Format, StreamStats};

const DEFAULT_INPUT_CAPACITY: usize = 16 * 1024;

/// A lazy `Read` adapter around [`Decompressor`].
///
/// The adapter owns a small input buffer (16 KiB by default). It never asks
/// the inner reader for more bytes after the stream has finished, and it never
/// decodes into more output than the caller's buffer can hold. Bytes that were
/// read from the inner reader but not consumed by the decoder remain in the
/// buffer and are returned by [`Self::unconsumed`] and [`Self::into_parts`].
///
/// Dropping the reader simply stops decoding; it performs no reads or writes.
/// To stop early and recover unconsumed buffered bytes, call
/// [`Self::into_parts`]. To require exact stream completion with no trailing
/// bytes, read to EOF and call [`Self::finish`].
pub struct DecoderReader<R: Read> {
    inner: R,
    decoder: Decompressor,
    inbuf: Vec<u8>,
    start: usize,
    end: usize,
    eof: bool,
    finished: bool,
    failed: bool,
    limit: Option<u64>,
}

impl<R: Read> DecoderReader<R> {
    /// Create a decoder reader for one raw, zlib, or gzip stream.
    pub fn new(inner: R, format: Format) -> Self {
        Self::with_capacity(inner, format, DEFAULT_INPUT_CAPACITY)
    }

    /// Create a decoder reader with an explicit input buffer capacity.
    ///
    /// Capacity bounds read-ahead; a small capacity (for example 1) lets a
    /// caller stop at an exact compressed byte boundary while still using the
    /// `Read` interface.
    pub fn with_capacity(inner: R, format: Format, capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            inner,
            decoder: Decompressor::new(format),
            inbuf: vec![0u8; capacity],
            start: 0,
            end: 0,
            eof: false,
            finished: false,
            failed: false,
            limit: None,
        }
    }

    /// Enforce an upper bound on decoded output bytes.
    pub fn with_limit(mut self, max_output: u64) -> Self {
        self.limit = Some(max_output);
        self
    }

    /// The stream format configured for this reader.
    pub fn format(&self) -> Format {
        self.decoder.format()
    }

    /// Compressed input bytes consumed by the decoder so far.
    pub fn total_in(&self) -> u64 {
        self.decoder.total_in()
    }

    /// Decoded output bytes returned so far.
    pub fn total_out(&self) -> u64 {
        self.decoder.total_out()
    }

    /// Cumulative stream statistics so far.
    pub fn stats(&self) -> StreamStats {
        StreamStats {
            input_bytes: self.decoder.total_in(),
            output_bytes: self.decoder.total_out(),
        }
    }

    /// True once the final block and zlib/gzip trailer have been validated.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Bytes read from the inner reader but not yet consumed by the decoder.
    ///
    /// This may include bytes after the end of the stream if the inner read
    /// returned them in the same buffer fill. They are never decoded.
    pub fn unconsumed(&self) -> &[u8] {
        &self.inbuf[self.start..self.end]
    }

    /// Stop decoding and recover the inner reader plus any buffered
    /// unconsumed input bytes, preserving both for a later parse/resume.
    pub fn into_parts(self) -> (R, Vec<u8>) {
        let leftover = self.inbuf[self.start..self.end].to_vec();
        (self.inner, leftover)
    }

    /// Require that the stream finished cleanly with no trailing bytes.
    ///
    /// Consumes the adapter and checks remaining buffered bytes and the inner
    /// reader for EOF. Trailing data is reported as `InvalidData`; truncation
    /// (reader never reached stream end) is reported as `UnexpectedEof`.
    pub fn finish(mut self) -> io::Result<StreamStats> {
        if !self.finished {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "decoder reader is not at the end of the compressed stream",
            ));
        }
        if self.start != self.end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "trailing data after compressed stream",
            ));
        }
        let mut probe = [0u8; 1];
        let n = loop {
            match self.inner.read(&mut probe) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => break result?,
            }
        };
        if n != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "trailing data after compressed stream",
            ));
        }
        Ok(self.stats())
    }

    fn fail(&mut self, error: io::Error) -> io::Error {
        self.failed = true;
        error
    }
}

impl<R: Read> Read for DecoderReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.failed {
            return Err(io::Error::other("decoder reader cannot resume after an error"));
        }
        if self.finished {
            return Ok(0);
        }
        let mut probe = [0u8; 1];
        loop {
            if self.start == self.end && !self.eof {
                let n = loop {
                    match self.inner.read(&mut self.inbuf) {
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        result => break result,
                    }
                };
                match n {
                    Ok(n) => {
                        self.start = 0;
                        self.end = n;
                        self.eof = n == 0;
                    }
                    Err(e) => return Err(self.fail(e)),
                }
            }

            let remaining = self
                .limit
                .map(|limit| limit.saturating_sub(self.decoder.total_out()));
            let (target, probing_limit): (&mut [u8], bool) = match remaining {
                Some(0) => (&mut probe[..], true),
                Some(remaining) => {
                    let n = out.len().min(remaining as usize);
                    (&mut out[..n], false)
                }
                None => (out, false),
            };

            let progress = match self.decoder.decode(&self.inbuf[self.start..self.end], target) {
                Ok(progress) => progress,
                Err(error) => return Err(self.fail(map_error(error))),
            };
            self.start += progress.consumed;

            if probing_limit && progress.produced != 0 {
                let limit = self.limit.unwrap_or(0);
                return Err(self.fail(io::Error::other(format!(
                    "decompressed output exceeds {limit} bytes"
                ))));
            }
            if progress.finished {
                self.finished = true;
                return Ok(progress.produced);
            }
            if progress.produced > 0 {
                return Ok(progress.produced);
            }
            if progress.consumed == 0 {
                if self.start == self.end {
                    if self.eof {
                        return Err(self.fail(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated compressed stream",
                        )));
                    }
                    continue;
                }
                return Err(self.fail(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "compressed stream decoder stalled",
                )));
            }
            // Progress was input-only (header/trailer or bits buffered into
            // the decoder). Loop for more input or output.
        }
    }
}

fn map_error(error: DeflateError) -> io::Error {
    match error {
        DeflateError::Io(e) => e,
        DeflateError::Truncated => io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated compressed stream",
        ),
        DeflateError::InvalidData(e) => io::Error::new(io::ErrorKind::InvalidData, e),
        DeflateError::OutputLimitExceeded { limit } => {
            io::Error::other(format!("decompressed output exceeds {limit} bytes"))
        }
        other => io::Error::other(other),
    }
}
