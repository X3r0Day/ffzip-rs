use ffzip_rs::deflate::{
    CHUNK_SIZE, CompressionLevel as Level, Compressor, Decompressor, EncoderWriter, Error, Format,
    compress, decompress, decompress_reader,
};
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use std::io::{self, Read, Write};

fn input(len: usize) -> Vec<u8> {
    let pattern = b"alpha=0123456789; beta=abcdefghijklmnopqrstuvwxyz\n";
    (0..len)
        .map(|i| {
            if i % 8191 < 23 {
                (i.wrapping_mul(137) >> 3) as u8
            } else {
                pattern[i % pattern.len()]
            }
        })
        .collect()
}

fn independent_decode(code: &[u8], format: Format) -> Vec<u8> {
    let mut out = Vec::new();
    match format {
        Format::Raw => DeflateDecoder::new(code).read_to_end(&mut out).unwrap(),
        Format::Zlib => ZlibDecoder::new(code).read_to_end(&mut out).unwrap(),
        Format::Gzip => GzDecoder::new(code).read_to_end(&mut out).unwrap(),
    };
    out
}

struct ShortReader<'a> {
    data: &'a [u8],
    max: usize,
    calls: usize,
}
impl Read for ShortReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        if self.calls % 17 == 0 {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        let n = self.data.len().min(out.len()).min(self.max);
        out[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}
fn short(data: &[u8]) -> ShortReader<'_> {
    ShortReader {
        data,
        max: 997,
        calls: 0,
    }
}

#[test]
fn formats_and_levels_roundtrip() {
    for size in [
        0,
        1,
        3,
        64,
        65535,
        CHUNK_SIZE - 1,
        CHUNK_SIZE,
        CHUNK_SIZE + 1,
        2 * CHUNK_SIZE,
    ] {
        let data = input(size);
        for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
            for format in [Format::Raw, Format::Zlib, Format::Gzip] {
                let encoded = compress(&data, level, format).unwrap();
                assert_eq!(
                    independent_decode(&encoded, format),
                    data,
                    "{size} {level:?} {format:?}"
                );
                assert_eq!(decompress(&encoded, format, size as u64).unwrap(), data);
            }
        }
    }
}

#[test]
fn streaming_reader_and_writer_keep_exact_chunk_boundaries() {
    for size in [
        0,
        1,
        CHUNK_SIZE - 1,
        CHUNK_SIZE,
        CHUNK_SIZE + 1,
        2 * CHUNK_SIZE,
    ] {
        let data = input(size);
        for format in [Format::Raw, Format::Zlib, Format::Gzip] {
            let mut compressor = Compressor::new(Level::BEST);
            let expected = compressor.compress(&data, format).unwrap();
            let mut stream = Vec::new();
            let stats = compressor
                .compress_reader(short(&data), &mut stream, format)
                .unwrap();
            assert_eq!(stats.input_bytes, size as u64);
            assert_eq!(stats.output_bytes, stream.len() as u64);
            assert_eq!(stream, expected, "reader: {size} {format:?}");

            let mut writer = EncoderWriter::new(Vec::new(), Level::BEST, format).unwrap();
            for chunk in data.chunks(2791) {
                writer.write_all(chunk).unwrap();
                writer.flush().unwrap();
            }
            assert_eq!(
                writer.finish().unwrap(),
                expected,
                "writer: {size} {format:?}"
            );

            let mut out = Vec::new();
            let stats = decompress_reader(short(&expected), &mut out, format, size as u64).unwrap();
            assert_eq!(stats.input_bytes, expected.len() as u64);
            assert_eq!(stats.output_bytes, size as u64);
            assert_eq!(out, data);
        }
    }
}

#[test]
fn raw_fragments_match_complete_stream() {
    let data = input(CHUNK_SIZE + 53);
    let mut compressor = Compressor::new(Level::BEST);
    let full = compressor.compress(&data, Format::Raw).unwrap();
    let mut chunks = compressor
        .compress_chunk(&data[..CHUNK_SIZE], false)
        .unwrap();
    chunks.extend_from_slice(
        &compressor
            .compress_chunk(&data[CHUNK_SIZE..], true)
            .unwrap(),
    );
    assert_eq!(full, chunks);
    assert_eq!(independent_decode(&full, Format::Raw), data);
    assert!(matches!(
        compressor.compress_chunk(&data, true),
        Err(Error::ChunkTooLarge { .. })
    ));
    assert!(matches!(Level::new(10), Err(Error::InvalidLevel(10))));
}

#[test]
fn decoder_supports_small_output_and_reuse() {
    let data = input(100_003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let code = compress(&data, Level::BEST, format).unwrap();
        let mut dec = Decompressor::new(format);
        for _ in 0..2 {
            let mut at = 0;
            let mut out = Vec::new();
            let mut buf = [0; 31];
            let mut finished = false;
            while !finished {
                let end = (at + 9).min(code.len());
                let p = dec.decode(&code[at..end], &mut buf).unwrap();
                at += p.consumed;
                out.extend_from_slice(&buf[..p.produced]);
                assert!(p.consumed > 0 || p.produced > 0 || p.finished);
                finished = p.finished;
            }
            assert_eq!(at, code.len());
            assert_eq!(out, data);
            assert!(matches!(dec.decode(&[], &mut buf), Err(Error::Finished)));
            dec.reset();
        }
    }
}

#[test]
fn limits_and_integrity_are_enforced() {
    let data = input(150_003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let encoded = compress(&data, Level::BEST, format).unwrap();
        assert!(matches!(
            decompress(&encoded, format, (data.len() - 1) as u64),
            Err(Error::OutputLimitExceeded { .. })
        ));
        let mut truncated = encoded.clone();
        truncated.pop();
        assert!(decompress(&truncated, format, data.len() as u64).is_err());
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(matches!(
            decompress(&trailing, format, data.len() as u64),
            Err(Error::TrailingData)
        ));
        if format != Format::Raw {
            let mut invalid = encoded;
            let i = invalid.len() - 1;
            invalid[i] ^= 0x80;
            assert!(decompress(&invalid, format, data.len() as u64).is_err());
        }
    }
}

#[test]
fn writer_output_failure_is_reported() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("test failure"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut writer = EncoderWriter::new(Broken, Level::BEST, Format::Raw).unwrap();
    writer.write_all(&input(CHUNK_SIZE)).unwrap();
    assert!(writer.write(&[1]).is_err());
    assert!(writer.finish().is_err());
}
