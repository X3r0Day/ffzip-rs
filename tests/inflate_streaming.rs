use ffzip_rs::deflate::{
    CHUNK_SIZE, CompressionLevel as Level, Decompressor, EncoderWriter, Error, Format, Inflate,
    InflateError, InflateFlush, Status, compress,
};
use flate2::{Decompress, FlushDecompress, Status as RefStatus};
use std::io::Write;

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

fn repeated(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let seed = b"the quick brown fox jumps over the lazy dog 0123456789\n";
    while out.len() < len {
        let n = (len - out.len()).min(seed.len());
        out.extend_from_slice(&seed[..n]);
    }
    out
}

fn stream_for(data: &[u8], level: Level, format: Format) -> Vec<u8> {
    compress(data, level, format).unwrap()
}

fn reference_decoder(format: Format) -> Decompress {
    match format {
        Format::Raw => Decompress::new(false),
        Format::Zlib => Decompress::new(true),
        Format::Gzip => Decompress::new_gzip(15),
    }
}

fn map_flush(flush: InflateFlush) -> FlushDecompress {
    match flush {
        InflateFlush::NoFlush => FlushDecompress::None,
        InflateFlush::SyncFlush => FlushDecompress::Sync,
        InflateFlush::Finish => FlushDecompress::Finish,
        InflateFlush::Block | InflateFlush::Trees => {
            unreachable!("flate2 does not expose Block/Trees")
        }
    }
}

fn map_status(status: RefStatus) -> Status {
    match status {
        RefStatus::Ok => Status::Ok,
        RefStatus::BufError => Status::BufError,
        RefStatus::StreamEnd => Status::StreamEnd,
    }
}

fn decode_with_chunks(
    code: &[u8],
    format: Format,
    in_chunk: usize,
    out_chunk: usize,
) -> Vec<u8> {
    let mut dec = Inflate::new(format);
    let mut at = 0usize;
    let mut out = Vec::new();
    let mut buf = vec![0u8; out_chunk];
    let mut guard = 0usize;
    loop {
        let end = (at + in_chunk).min(code.len());
        let p = dec
            .decompress_with_progress(&code[at..end], &mut buf, InflateFlush::NoFlush)
            .unwrap();
        at += p.1.consumed;
        out.extend_from_slice(&buf[..p.1.produced]);
        assert!(p.1.consumed <= end - (at - p.1.consumed));
        assert!(p.1.produced <= out_chunk);
        guard += 1;
        assert!(guard < 10_000_000, "decoder made no end progress");
        if p.0 == Status::StreamEnd {
            assert!(p.1.finished);
            assert_eq!(at, code.len());
            assert_eq!(dec.total_in(), code.len() as u64);
            assert_eq!(dec.total_out(), out.len() as u64);
            assert_eq!(dec.last_progress(), p.1);
            break;
        }
        if at == code.len() && p.1.produced == 0 {
            assert_eq!(p.0, Status::BufError, "truncated stream did not stall");
            break;
        }
    }
    out
}

#[test]
fn pause_resume_at_arbitrary_input_and_output_boundaries() {
    for size in [0, 1, 2, 3, 31, 257, 1024, 5003] {
        let data = if size > 0 && size % 3 == 0 {
            repeated(size)
        } else {
            input(size)
        };
        for level in [Level::NONE, Level::FAST, Level::BEST] {
            for format in [Format::Raw, Format::Zlib, Format::Gzip] {
                let code = stream_for(&data, level, format);
                for (in_chunk, out_chunk) in [
                    (1, 1),
                    (1, 7),
                    (2, 1),
                    (3, 5),
                    (7, 3),
                    (11, 17),
                    (64, 1),
                    (code.len().max(1), 31),
                    (code.len().max(1), data.len().max(1)),
                ] {
                    let got = decode_with_chunks(&code, format, in_chunk, out_chunk);
                    assert_eq!(
                        got, data,
                        "size={size} level={level:?} format={format:?} in={in_chunk} out={out_chunk}"
                    );
                }
            }
        }
    }
}

#[test]
fn mid_match_pauses_produce_exact_bytes() {
    let data = repeated(40_000);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let code = stream_for(&data, Level::BEST, format);
        for out_chunk in [1, 2, 3, 17, 257, 258, 259, 4096] {
            let got = decode_with_chunks(&code, format, code.len(), out_chunk);
            assert_eq!(got, data, "format={format:?} out={out_chunk}");
        }
        // Pause input mid-match as well, with tiny output chunks.
        let got = decode_with_chunks(&code, format, 5, 1);
        assert_eq!(got, data, "format={format:?}");
    }
}

#[test]
fn zero_length_calls_and_finished_state() {
    let data = input(500);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let code = stream_for(&data, Level::BEST, format);
        let mut dec = Inflate::new(format);
        let mut out = [0u8; 64];
        let (s, p) = dec
            .decompress_with_progress(&[], &mut out, InflateFlush::NoFlush)
            .unwrap();
        assert_eq!((s, p.consumed, p.produced), (Status::BufError, 0, 0));
        let (s, p) = dec
            .decompress_with_progress(&[], &mut [], InflateFlush::Finish)
            .unwrap();
        assert_eq!((s, p.consumed, p.produced), (Status::BufError, 0, 0));
        assert_eq!(dec.total_in(), 0);
        assert_eq!(dec.total_out(), 0);

        // Empty output while consuming framing/block headers is allowed, and
        // must not consume the whole stream or report StreamEnd.
        let (s, p) = dec
            .decompress_with_progress(&code, &mut [], InflateFlush::NoFlush)
            .unwrap();
        assert_ne!(s, Status::StreamEnd);
        assert_eq!(p.produced, 0);
        assert!(p.consumed > 0);
        let mut at = p.consumed;

        let mut decoded = Vec::new();
        let mut buf = [0u8; 23];
        loop {
            let end = (at + 9).min(code.len());
            let (s, p) = dec
                .decompress_with_progress(&code[at..end], &mut buf, InflateFlush::NoFlush)
                .unwrap();
            at += p.consumed;
            decoded.extend_from_slice(&buf[..p.produced]);
            if s == Status::StreamEnd {
                assert!(p.finished);
                break;
            }
            assert!(p.consumed > 0 || p.produced > 0 || at == end);
        }
        assert_eq!(decoded, data);
        assert_eq!(at, code.len());
        assert_eq!(dec.total_in(), code.len() as u64);
        assert_eq!(dec.total_out(), data.len() as u64);

        // Finished decoders report StreamEnd and consume nothing, even with
        // trailing input.
        let before_in = dec.total_in();
        let before_out = dec.total_out();
        let mut trailing = code.clone();
        trailing.extend_from_slice(b"trailing");
        let (s, p) = dec
            .decompress_with_progress(&trailing, &mut out, InflateFlush::NoFlush)
            .unwrap();
        assert_eq!(s, Status::StreamEnd);
        assert_eq!((p.consumed, p.produced), (0, 0));
        assert_eq!(dec.total_in(), before_in);
        assert_eq!(dec.total_out(), before_out);
        let (s, p) = dec
            .decompress_with_progress(&trailing, &mut out, InflateFlush::Finish)
            .unwrap();
        assert_eq!(s, Status::StreamEnd);
        assert_eq!((p.consumed, p.produced), (0, 0));
    }
}

#[test]
fn sync_flush_points_deliver_complete_messages() {
    // Use a shared sink to observe bytes as they are flushed.
    use std::cell::RefCell;
    use std::rc::Rc;
    struct Shared(Rc<RefCell<Vec<u8>>>);
    impl Write for Shared {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    for level in [Level::NONE, Level::BEST] {
        for format in [Format::Raw, Format::Zlib, Format::Gzip] {
            let bytes = Rc::new(RefCell::new(Vec::new()));
            let mut writer = EncoderWriter::new(Shared(Rc::clone(&bytes)), level, format).unwrap();
            let mut dec = Inflate::new(format);
            let mut out = [0u8; 4096];
            let mut decoded = Vec::new();
            let mut consumed = 0usize;
            let messages: [&[u8]; 3] = [
                b"first message",
                b"second message with repeats repeats repeats",
                b"third message",
            ];
            for (idx, msg) in messages.iter().enumerate() {
                writer.write_all(msg).unwrap();
                writer.flush().unwrap();
                let available = bytes.borrow();
                let p = dec
                    .decompress_with_progress(
                        &available[consumed..],
                        &mut out,
                        InflateFlush::SyncFlush,
                    )
                    .unwrap();
                consumed += p.1.consumed;
                assert_eq!(p.0, Status::Ok, "idx={idx} level={level:?} format={format:?}");
                assert_eq!(p.1.consumed, available.len() - (consumed - p.1.consumed));
                assert_eq!(consumed, available.len());
                decoded.extend_from_slice(&out[..p.1.produced]);
                assert_eq!(decoded, messages[..=idx].concat());
                drop(available);
            }
            writer.finish().unwrap();
            let available = bytes.borrow();
            let p = dec
                .decompress_with_progress(&available[consumed..], &mut out, InflateFlush::Finish)
                .unwrap();
            consumed += p.1.consumed;
            decoded.extend_from_slice(&out[..p.1.produced]);
            assert_eq!(p.0, Status::StreamEnd);
            assert_eq!(consumed, available.len());
            assert_eq!(decoded, messages.concat());
        }
    }
}

#[test]
fn finish_truncated_and_complete_semantics() {
    let data = input(2003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let code = stream_for(&data, Level::BEST, format);
        let mut dec = Inflate::new(format);
        let mut out = vec![0u8; data.len() + 64];
        let (s, p) = dec
            .decompress_with_progress(&code, &mut out, InflateFlush::Finish)
            .unwrap();
        assert_eq!(s, Status::StreamEnd, "format={format:?}");
        assert_eq!(p.consumed, code.len());
        assert_eq!(p.produced, data.len());
        assert_eq!(&out[..p.produced], data.as_slice());
        assert_eq!(dec.total_in(), code.len() as u64);
        assert_eq!(dec.total_out(), data.len() as u64);

        // Output too small with Finish reports BufError and progress, then can
        // be resumed with the remaining input/output.
        let mut dec = Inflate::new(format);
        let mut got = Vec::new();
        let mut at = 0usize;
        let mut buf = [0u8; 37];
        loop {
            let p = dec
                .decompress_with_progress(&code[at..], &mut buf, InflateFlush::Finish)
                .unwrap();
            at += p.1.consumed;
            got.extend_from_slice(&buf[..p.1.produced]);
            if p.0 == Status::StreamEnd {
                break;
            }
            assert_eq!(p.0, Status::BufError);
            assert!(p.1.consumed > 0 || p.1.produced > 0 || at == code.len());
            if p.1.consumed == 0 && p.1.produced == 0 {
                break;
            }
        }
        assert_eq!(got, data);
        assert_eq!(at, code.len());

        // Every truncation prefix must report BufError with Finish (not
        // StreamEnd and not an error), and later resuming completes it.
        for cut in 1..code.len().min(40) {
            let prefix = &code[..code.len() - cut];
            let mut dec = Inflate::new(format);
            let mut out = vec![0u8; data.len() + 64];
            let (s, p) = dec
                .decompress_with_progress(prefix, &mut out, InflateFlush::Finish)
                .unwrap();
            assert_eq!(s, Status::BufError, "format={format:?} cut={cut}");
            assert!(p.produced <= data.len());
            // Resume with the rest of the stream (including any bytes the
            // truncated call did not yet consume).
            let (s2, p2) = dec
                .decompress_with_progress(
                    &code[p.consumed..],
                    &mut out[p.produced..],
                    InflateFlush::Finish,
                )
                .unwrap();
            assert_eq!(s2, Status::StreamEnd, "format={format:?} cut={cut}");
            assert_eq!(p.consumed + p2.consumed, code.len());
            assert_eq!(p.produced + p2.produced, data.len());
            assert_eq!(&out[..data.len()], data.as_slice());
        }
    }
}

#[test]
fn status_contract_matches_reference_on_full_and_truncated_streams() {
    let data = input(2003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let code = stream_for(&data, Level::BEST, format);
        for flush in [
            InflateFlush::NoFlush,
            InflateFlush::SyncFlush,
            InflateFlush::Finish,
        ] {
            for (label, input) in [
                ("full", code.as_slice()),
                ("empty", &[][..]),
                ("truncated", &code[..code.len() / 2]),
                ("truncated-tail", &code[..code.len() - 1]),
            ] {
                let mut ours = Inflate::new(format);
                let mut reference = reference_decoder(format);
                let mut out = vec![0u8; data.len() + 128];
                let mut ref_out = vec![0u8; data.len() + 128];
                let (os, op) = ours
                    .decompress_with_progress(input, &mut out, flush)
                    .unwrap();
                let rs = reference.decompress(input, &mut ref_out, map_flush(flush)).unwrap();
                assert_eq!(
                    os,
                    map_status(rs),
                    "format={format:?} flush={flush:?} input={label}"
                );
                assert_eq!(
                    &out[..op.produced],
                    &ref_out[..reference.total_out() as usize],
                    "format={format:?} flush={flush:?} input={label}"
                );
                assert_eq!(ours.total_in(), reference.total_in());
                assert_eq!(ours.total_out(), reference.total_out());
            }
        }

        // A full streaming schedule with small chunks must still terminate
        // with the exact bytes and byte counts, regardless of where internal
        // bit buffering lets each implementation make per-call progress.
        for flush in [
            InflateFlush::NoFlush,
            InflateFlush::SyncFlush,
            InflateFlush::Finish,
        ] {
            for (in_chunk, out_chunk) in [(1, 1), (3, 7), (code.len().max(1), data.len().max(1))] {
                let mut ours = Inflate::new(format);
                let mut at = 0usize;
                let mut out = Vec::new();
                let mut buf = vec![0u8; out_chunk];
                let mut steps = 0usize;
                loop {
                    let end = (at + in_chunk).min(code.len());
                    let (s, p) = ours
                        .decompress_with_progress(&code[at..end], &mut buf, flush)
                        .unwrap();
                    at += p.consumed;
                    out.extend_from_slice(&buf[..p.produced]);
                    steps += 1;
                    assert!(steps < 200_000);
                    if s == Status::StreamEnd {
                        break;
                    }
                    if at == code.len() && p.consumed == 0 && p.produced == 0 {
                        assert_eq!(s, Status::BufError);
                        break;
                    }
                }
                assert_eq!(out, data, "format={format:?} flush={flush:?}");
                assert_eq!(at, code.len());
                assert_eq!(ours.total_in(), code.len() as u64);
                assert_eq!(ours.total_out(), data.len() as u64);
            }
        }
    }
}

fn stored_block(data: &[u8], final_block: bool) -> Vec<u8> {
    let mut block = vec![u8::from(final_block)];
    block.extend_from_slice(&(data.len() as u16).to_le_bytes());
    block.extend_from_slice(&(!(data.len() as u16)).to_le_bytes());
    block.extend_from_slice(data);
    block
}

#[test]
fn block_and_trees_stop_points_are_observable() {
    // Two synthetic stored blocks give exact byte boundaries.
    let a = input(400);
    let b = repeated(600);
    let data = [a.as_slice(), b.as_slice()].concat();
    let mut raw = stored_block(&a, false);
    raw.extend_from_slice(&stored_block(&b, true));

    let mut dec = Inflate::new(Format::Raw);
    let mut out = vec![0u8; data.len() + 16];
    let (s, p) = dec
        .decompress_with_progress(&raw, &mut out, InflateFlush::Block)
        .unwrap();
    assert_eq!(s, Status::Ok);
    assert_eq!(p.consumed, 5 + a.len());
    assert_eq!(p.produced, a.len());
    assert_eq!(&out[..p.produced], a.as_slice());
    let (s, p2) = dec
        .decompress_with_progress(&raw[p.consumed..], &mut out[p.produced..], InflateFlush::Block)
        .unwrap();
    assert_eq!(s, Status::Ok);
    assert_eq!(p2.consumed, 5 + b.len());
    assert_eq!(p2.produced, b.len());
    assert_eq!(&out[p.produced..p.produced + p2.produced], b.as_slice());
    let (s, p3) = dec
        .decompress_with_progress(
            &raw[p.consumed + p2.consumed..],
            &mut out[data.len()..],
            InflateFlush::Block,
        )
        .unwrap();
    assert_eq!(s, Status::StreamEnd);
    assert_eq!((p3.consumed, p3.produced), (0, 0));

    // Trees on raw stops after each block header before any payload.
    let mut dec = Inflate::new(Format::Raw);
    let (s, p) = dec
        .decompress_with_progress(&raw, &mut out, InflateFlush::Trees)
        .unwrap();
    assert_eq!(s, Status::Ok);
    assert_eq!((p.consumed, p.produced), (5, 0));
    // Next call decodes the first block and stops at its end.
    let (s, p2) = dec
        .decompress_with_progress(&raw[p.consumed..], &mut out, InflateFlush::Trees)
        .unwrap();
    assert_eq!(s, Status::Ok);
    assert_eq!((p2.consumed, p2.produced), (a.len(), a.len()));
    // Next call stops after the second header, still with no payload.
    let (s, p3) = dec
        .decompress_with_progress(
            &raw[p.consumed + p2.consumed..],
            &mut out[a.len()..],
            InflateFlush::Trees,
        )
        .unwrap();
    assert_eq!(s, Status::Ok);
    assert_eq!((p3.consumed, p3.produced), (5, 0));
    // Then decodes the second block and stops at its end.
    let (s, p4) = dec
        .decompress_with_progress(
            &raw[p.consumed + p2.consumed + p3.consumed..],
            &mut out[a.len()..],
            InflateFlush::Trees,
        )
        .unwrap();
    assert_eq!(s, Status::Ok);
    assert_eq!((p4.consumed, p4.produced), (b.len(), b.len()));
    // Then reaches stream end.
    let (s, p5) = dec
        .decompress_with_progress(&[], &mut out[data.len()..], InflateFlush::Trees)
        .unwrap();
    assert_eq!(s, Status::StreamEnd);
    assert_eq!((p5.consumed, p5.produced), (0, 0));

    // Compressed multi-block streams also expose header stops before any
    // payload and decode to the exact original bytes.
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let data = input(1500);
        let code = stream_for(&data, Level::BEST, format);
        let mut dec = Inflate::new(format);
        let mut got = Vec::new();
        let mut buf = vec![0u8; data.len() + 16];
        let mut at = 0usize;
        let mut saw_header_stop = false;
        let mut steps = 0usize;
        loop {
            let (s, p) = dec
                .decompress_with_progress(&code[at..], &mut buf, InflateFlush::Trees)
                .unwrap();
            at += p.consumed;
            got.extend_from_slice(&buf[..p.produced]);
            if p.produced == 0 && p.consumed > 0 {
                saw_header_stop = true;
            }
            steps += 1;
            assert!(steps < 1000);
            if s == Status::StreamEnd {
                break;
            }
            if p.consumed == 0 && p.produced == 0 {
                assert_eq!(s, Status::BufError);
                // At an empty block boundary no progress is observable on the
                // call that notices the end of the zero-length block; the
                // next call advances past the boundary.
                assert!(at < code.len());
                continue;
            }
        }
        assert_eq!(got, data, "format={format:?}");
        assert_eq!(at, code.len());
        assert!(saw_header_stop, "format={format:?} never stopped at a header");
        let _ = format;
    }
}

#[test]
fn block_and_trees_start_after_headers_for_zlib_and_gzip() {
    let data = input(700);
    for (format, header_len) in [(Format::Zlib, 2usize), (Format::Gzip, 10usize)] {
        let code = stream_for(&data, Level::BEST, format);
        for flush in [InflateFlush::Block, InflateFlush::Trees] {
            let mut dec = Inflate::new(format);
            let mut out = vec![0u8; data.len() + 16];
            let (s, p) = dec
                .decompress_with_progress(&code, &mut out, flush)
                .unwrap();
            assert_eq!(s, Status::Ok, "format={format:?} flush={flush:?}");
            assert_eq!(p.consumed, header_len, "format={format:?} flush={flush:?}");
            assert_eq!(p.produced, 0, "format={format:?} flush={flush:?}");
            // Next call proceeds into the first block header/body.
            let (s, p2) = dec
                .decompress_with_progress(&code[p.consumed..], &mut out, flush)
                .unwrap();
            assert_eq!(s, Status::Ok, "format={format:?} flush={flush:?}");
            assert!(p2.consumed > 0, "format={format:?} flush={flush:?}");
            if flush == InflateFlush::Trees {
                assert_eq!(p2.produced, 0, "format={format:?}");
            } else {
                assert!(p2.produced > 0, "format={format:?}");
            }
        }
    }
}

#[test]
fn reset_reuse_counters_and_error_recovery() {
    let data = input(1003);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let code = stream_for(&data, Level::BEST, format);
        let mut dec = Inflate::new(format);
        let mut out = vec![0u8; data.len() + 16];
        let (s, p) = dec
            .decompress_with_progress(&code, &mut out, InflateFlush::Finish)
            .unwrap();
        assert_eq!(s, Status::StreamEnd);
        assert_eq!(dec.total_in(), code.len() as u64);
        assert_eq!(dec.total_out(), data.len() as u64);
        assert_eq!(dec.last_progress(), p);
        assert!(dec.is_finished());
        assert_eq!(dec.format(), format);

        // Reset and decode a different payload.
        dec.reset();
        assert!(!dec.is_finished());
        assert_eq!(dec.total_in(), 0);
        assert_eq!(dec.total_out(), 0);
        let data2 = repeated(777);
        let code2 = stream_for(&data2, Level::FAST, format);
        let (s, p) = dec
            .decompress_with_progress(&code2, &mut out, InflateFlush::Finish)
            .unwrap();
        assert_eq!(s, Status::StreamEnd);
        assert_eq!(&out[..p.produced], data2.as_slice());
        assert_eq!(dec.total_in(), code2.len() as u64);
        assert_eq!(dec.total_out(), data2.len() as u64);

        // Malformed data is a sticky error until reset.
        let mut bad = code2.clone();
        if format == Format::Raw {
            bad[0] ^= 0xFF;
            if bad.len() > 2 {
                bad[1] ^= 0xFF;
            }
        } else {
            bad[0] ^= 0xFF;
        }
        let mut bad_dec = Inflate::new(format);
        let first = bad_dec.decompress(&bad, &mut out, InflateFlush::Finish);
        assert!(first.is_err(), "format={format:?} bad data accepted");
        let second = bad_dec.decompress(&bad, &mut out, InflateFlush::NoFlush);
        assert!(matches!(second, Err(Error::InvalidData(_))));
        bad_dec.reset();
        let (s, _) = bad_dec
            .decompress_with_progress(&code2, &mut out, InflateFlush::Finish)
            .unwrap();
        assert_eq!(s, Status::StreamEnd);
    }
}

#[test]
fn malformed_headers_trailers_and_trailing_input() {
    let data = input(300);
    // zlib bad header.
    let zlib = stream_for(&data, Level::BEST, Format::Zlib);
    let mut bad = zlib.clone();
    bad[1] ^= 0x01;
    let mut dec = Inflate::new(Format::Zlib);
    let mut out = vec![0u8; 512];
    assert!(matches!(
        dec.decompress(&bad, &mut out, InflateFlush::Finish),
        Err(Error::InvalidData(InflateError::HeaderError))
    ));
    // gzip bad header.
    let gzip = stream_for(&data, Level::BEST, Format::Gzip);
    let mut bad = gzip.clone();
    bad[0] = 0;
    let mut dec = Inflate::new(Format::Gzip);
    assert!(matches!(
        dec.decompress(&bad, &mut out, InflateFlush::Finish),
        Err(Error::InvalidData(InflateError::HeaderError))
    ));
    // checksum mismatch.
    for format in [Format::Zlib, Format::Gzip] {
        let mut bad = stream_for(&data, Level::BEST, format);
        let last = bad.len() - 1;
        bad[last] ^= 0x80;
        let mut dec = Inflate::new(format);
        assert!(matches!(
            dec.decompress(&bad, &mut out, InflateFlush::Finish),
            Err(Error::InvalidData(InflateError::ChecksumMismatch))
        ));
    }
    // raw malformed: invalid block type 3.
    let mut dec = Inflate::new(Format::Raw);
    assert!(matches!(
        dec.decompress(&[0b111], &mut out, InflateFlush::Finish),
        Err(Error::InvalidData(InflateError::DataError))
    ));
    // trailing input is left unconsumed and StreamEnd still reports success.
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let mut code = stream_for(&data, Level::BEST, format);
        let real_len = code.len();
        code.extend_from_slice(b"tail");
        let mut dec = Inflate::new(format);
        let mut out = vec![0u8; data.len() + 8];
        let (s, p) = dec
            .decompress_with_progress(&code, &mut out, InflateFlush::NoFlush)
            .unwrap();
        assert_eq!(s, Status::StreamEnd);
        assert_eq!(p.consumed, real_len);
        assert_eq!(p.produced, data.len());
        assert_eq!(dec.total_in(), real_len as u64);
        assert_eq!(dec.total_out(), data.len() as u64);
    }
}

#[test]
fn decompressor_wrapper_still_matches_new_api() {
    let data = input(CHUNK_SIZE + 53);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let code = stream_for(&data, Level::BEST, format);
        let mut old = Decompressor::new(format);
        let mut new = Inflate::new(format);
        let mut out_old = vec![0u8; 4096];
        let mut out_new = vec![0u8; 4096];
        let mut at_old = 0usize;
        let mut at_new = 0usize;
        let mut decoded_old = Vec::new();
        let mut decoded_new = Vec::new();
        loop {
            let end_old = (at_old + 97).min(code.len());
            let po = old.decode(&code[at_old..end_old], &mut out_old).unwrap();
            at_old += po.consumed;
            decoded_old.extend_from_slice(&out_old[..po.produced]);
            let end_new = (at_new + 97).min(code.len());
            let pn = new
                .decompress_with_progress(
                    &code[at_new..end_new],
                    &mut out_new,
                    InflateFlush::NoFlush,
                )
                .unwrap();
            at_new += pn.1.consumed;
            decoded_new.extend_from_slice(&out_new[..pn.1.produced]);
            assert_eq!(pn.0 == Status::StreamEnd, pn.1.finished);
            if po.finished {
                break;
            }
        }
        assert_eq!(decoded_old, data);
        assert_eq!(decoded_new, data);
        assert_eq!(old.total_in(), new.total_in());
        assert_eq!(old.total_out(), new.total_out());
        assert!(matches!(
            old.decode(&[], &mut out_old),
            Err(Error::Finished)
        ));
    }
}

#[test]
fn zero_output_capacity_preserves_framing_and_finishes() {
    let data = b"abcabcabcabc".to_vec();
    for format in [Format::Zlib, Format::Gzip] {
        let code = stream_for(&data, Level::DEFAULT, format);
        let mut dec = Decompressor::new(format);
        let mut pos = 0usize;
        let mut out = Vec::new();
        let mut finished = false;
        for call in 0..1000 {
            let end = (pos + 3).min(code.len());
            let mut buf = [0u8; 1];
            let out_slice = if call % 2 == 0 { &mut buf[..0] } else { &mut buf[..] };
            let p = dec.decode(&code[pos..end], out_slice).unwrap();
            pos += p.consumed;
            if call % 2 == 1 {
                out.extend_from_slice(&buf[..p.produced]);
            }
            if p.finished {
                finished = true;
                break;
            }
        }
        assert!(finished, "{format:?}");
        assert_eq!(out, data, "{format:?}");
        assert_eq!(pos, code.len(), "{format:?}");
    }
}
