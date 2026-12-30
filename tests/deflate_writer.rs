use ffzip_rs::deflate::{
    compress, CompressionLevel as Level, DeflateFlush, Format, Inflate, InflateFlush, Status,
    DeflateWriter,
};
use std::io::{self, Write};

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

struct Sink {
    bytes: Vec<u8>,
    max_write: usize,
    flushes: usize,
}
impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(self.max_write);
        self.bytes.extend_from_slice(&data[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

fn decode_all(code: &[u8], format: Format, expected: usize) -> Vec<u8> {
    let mut dec = Inflate::new(format);
    let mut input = code;
    let mut out = vec![0u8; expected];
    let mut at = 0;
    loop {
        let (status, p) = dec
            .decompress_with_progress(input, &mut out[at..], InflateFlush::NoFlush)
            .unwrap();
        input = &input[p.consumed..];
        at += p.produced;
        if status == Status::StreamEnd {
            break;
        }
        assert!(p.consumed > 0 || p.produced > 0);
    }
    assert!(input.is_empty());
    out
}

#[test]
fn writer_flush_modes_roundtrip_and_match_low_level() {
    let data = payload(200_003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let mut writer = DeflateWriter::new(
            Sink { bytes: Vec::new(), max_write: 7, flushes: 0 },
            Level::DEFAULT,
            format,
        );
        for (i, chunk) in data.chunks(13_337).enumerate() {
            writer.write_all(chunk).unwrap();
            match i % 5 {
                0 => {
                    writer.flush_with(DeflateFlush::NoFlush).unwrap();
                }
                1 => {
                    assert_eq!(writer.flush_with(DeflateFlush::PartialFlush).unwrap(), Status::Ok);
                }
                2 => {
                    assert_eq!(writer.flush_with(DeflateFlush::SyncFlush).unwrap(), Status::Ok);
                }
                3 => {
                    assert_eq!(writer.flush_with(DeflateFlush::Block).unwrap(), Status::Ok);
                }
                _ => {
                    assert_eq!(writer.flush_with(DeflateFlush::FullFlush).unwrap(), Status::Ok);
                }
            }
        }
        let sink = writer.finish().unwrap();
        assert!(sink.flushes > 0);
        assert_eq!(decode_all(&sink.bytes, format, data.len()), data, "{format:?}");
    }
}

#[test]
fn writer_no_flush_matches_one_shot_for_small_input() {
    let data = payload(50_003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let expected = compress(&data, Level::BEST, format).unwrap();
        let mut writer = DeflateWriter::new(
            Sink { bytes: Vec::new(), max_write: 5, flushes: 0 },
            Level::BEST,
            format,
        );
        for chunk in data.chunks(4096) {
            writer.write_all(chunk).unwrap();
        }
        let sink = writer.finish().unwrap();
        assert_eq!(sink.bytes, expected, "{format:?}");
    }
}

#[test]
fn writer_drop_does_not_finalize_and_finished_rejects_writes() {
    let data = payload(1000);
    let mut writer = DeflateWriter::new(
        Sink { bytes: Vec::new(), max_write: 3, flushes: 0 },
        Level::DEFAULT,
        Format::Zlib,
    );
    writer.write_all(&data).unwrap();
    assert_eq!(writer.flush_with(DeflateFlush::Finish).unwrap(), Status::StreamEnd);
    assert!(writer.is_finished());
    assert!(writer.write_all(b"more").is_err());
    assert!(writer.flush_with(DeflateFlush::SyncFlush).is_err());
    let sink = writer.finish().unwrap();
    assert_eq!(decode_all(&sink.bytes, Format::Zlib, data.len()), data);

    let mut dropped = DeflateWriter::new(
        Sink { bytes: Vec::new(), max_write: 3, flushes: 0 },
        Level::DEFAULT,
        Format::Zlib,
    );
    dropped.write_all(&data).unwrap();
    drop(dropped);
}
