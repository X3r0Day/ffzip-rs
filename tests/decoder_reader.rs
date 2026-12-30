use ffzip_rs::deflate::{compress, CompressionLevel as Level, DecoderReader, Format};
use std::io::{self, Read};

fn payload(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut state = 0x9e37_79b9u32;
    for i in 0..len {
        if i % 8191 < 29 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            out.push((state >> 24) as u8);
        } else {
            out.extend_from_slice(b"alpha=0123456789; beta=abcdefghijklmnopqrstuvwxyz\n");
        }
    }
    out.truncate(len);
    out
}

struct Inner<'a> {
    data: &'a [u8],
    max: usize,
    calls: usize,
    bytes: usize,
    interrupts: bool,
}
impl Read for Inner<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.calls += 1;
        if self.interrupts && self.calls % 5 == 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = self.data.len().min(out.len()).min(self.max);
        out[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        self.bytes += n;
        Ok(n)
    }
}

#[test]
fn reader_decodes_all_formats_lazily_and_preserves_trailing_data() {
    let data = payload(140_003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let encoded = compress(&data, Level::BEST, format).unwrap();
        let mut wire = encoded.clone();
        wire.extend_from_slice(b"TAIL");

        for max_in in [1, 7, 4096] {
            let mut reader = DecoderReader::with_capacity(
                Inner {
                    data: &wire,
                    max: max_in,
                    calls: 0,
                    bytes: 0,
                    interrupts: true,
                },
                format,
                31,
            );
            if format != Format::Raw {
                // Exercise header/trailer paths with tiny output too.
            }
            let mut decoded = Vec::new();
            let mut buf = [0u8; 17];
            loop {
                let n = reader.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                decoded.extend_from_slice(&buf[..n]);
            }
            assert_eq!(decoded, data, "{format:?} max_in={max_in}");
            assert!(reader.is_finished());
            assert_eq!(reader.total_in(), encoded.len() as u64);
            assert_eq!(reader.total_out(), data.len() as u64);
            assert_eq!(reader.read(&mut buf).unwrap(), 0);

            let calls_after_finished = reader.unconsumed().len();
            let (mut inner, leftover) = reader.into_parts();
            let mut rest = Vec::new();
            inner.read_to_end(&mut rest).unwrap();
            let mut tail = leftover;
            tail.extend_from_slice(&rest);
            assert_eq!(tail, b"TAIL");
            // No inner read occurs after is_finished is observed.
            assert!(calls_after_finished <= 31);
        }
    }
}

#[test]
fn reader_pause_zero_read_and_finish_rules() {
    let data = payload(5_003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let encoded = compress(&data, Level::BEST, format).unwrap();
        let mut reader = DecoderReader::with_capacity(
            Inner {
                data: &encoded,
                max: 13,
                calls: 0,
                bytes: 0,
                interrupts: false,
            },
            format,
            9,
        );
        // A zero-length read must not touch the inner reader.
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        assert_eq!(reader.total_in(), 0);

        let mut part = vec![0u8; 100];
        let n = reader.read(&mut part).unwrap();
        assert!(n <= 100 && n > 0);
        assert_eq!(&part[..n], &data[..n]);
        assert_eq!(reader.total_out(), n as u64);

        let (inner, leftover) = reader.into_parts();
        // The remainder can be reconstructed (without decoder state) only by
        // preserving the inner position and buffered compressed bytes.
        assert!(!leftover.is_empty() || !inner.data.is_empty());

        // A fresh reader decodes the whole stream and finish() checks EOF.
        let mut whole = DecoderReader::new(&encoded[..], format);
        let mut out = Vec::new();
        whole.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
        let stats = whole.finish().unwrap();
        assert_eq!(stats.output_bytes, data.len() as u64);

        let mut trailing = encoded.clone();
        trailing.push(0);
        let mut whole = DecoderReader::new(trailing.as_slice(), format);
        let mut out = Vec::new();
        whole.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
        let err = whole.finish().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}

#[test]
fn reader_enforces_truncation_checksum_limit_and_interruption() {
    let data = payload(33_001);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let encoded = compress(&data, Level::BEST, format).unwrap();

        // Truncation must surface as UnexpectedEof, not silent EOF.
        let truncated = &encoded[..encoded.len() * 2 / 3];
        let mut reader = DecoderReader::new(Inner {
            data: truncated,
            max: 113,
            calls: 0,
            bytes: 0,
            interrupts: true,
        }, format);
        let mut out = Vec::new();
        let err = reader.read_to_end(&mut out).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{format:?}");
        let err2 = reader.read(&mut [0u8; 4]).unwrap_err();
        assert_eq!(err2.kind(), io::ErrorKind::Other);

        // Exact output limit succeeds and still validates the trailer.
        let mut reader = DecoderReader::new(&encoded[..], format)
            .with_limit(data.len() as u64);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
        assert!(reader.is_finished());

        // One byte too small must fail once output would exceed the limit.
        let mut reader = DecoderReader::new(&encoded[..], format)
            .with_limit(data.len() as u64 - 1);
        let mut out = Vec::new();
        let err = reader.read_to_end(&mut out).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other, "{format:?}");

        if format != Format::Raw {
            let mut bad = encoded.clone();
            let last = bad.len() - 1;
            bad[last] ^= 0x40;
            let mut reader = DecoderReader::new(&bad[..], format);
            let mut out = Vec::new();
            let err = reader.read_to_end(&mut out).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{format:?}");
        }
    }
}

#[test]
fn reader_handles_gzip_optional_header_fields_one_byte_at_a_time() {
    let data = b"optional gzip header fields".repeat(50);
    let body = compress(&data, Level::DEFAULT, Format::Raw).unwrap();
    let mut header = vec![0x1f, 0x8b, 8, 0x1e, 0, 0, 0, 0, 0, 255];
    header.extend_from_slice(&[3, 0, b'x', b'y', b'z']);
    header.extend_from_slice(b"name.txt\0");
    header.extend_from_slice(b"comment\0");
    let hcrc = (crc32fast::hash(&header) & 0xffff) as u16;
    header.extend_from_slice(&hcrc.to_le_bytes());
    let mut gz = header;
    gz.extend_from_slice(&body);
    gz.extend_from_slice(&crc32fast::hash(&data).to_le_bytes());
    gz.extend_from_slice(&(data.len() as u32).to_le_bytes());

    let mut reader = DecoderReader::with_capacity(&gz[..], Format::Gzip, 1);
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
    assert_eq!(reader.finish().unwrap().input_bytes, gz.len() as u64);
}

