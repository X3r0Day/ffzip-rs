use ffzip_rs::deflate::{
    CHUNK_SIZE, CompressionLevel as Level, Deflate, DeflateFlush, Decompressor, Error, Format,
    Status, StreamEncoder, compress, decompress,
};
use std::io::Write;
use std::process::{Command, Stdio};

fn pattern(len: usize) -> Vec<u8> {
    let row = b"alpha=0123456789; beta=abcdefghijklmnopqrstuvwxyz\n";
    let mut out = Vec::with_capacity(len);
    let mut state = 0x1234_5678u32;
    for i in 0..len {
        if i % 8191 < 23 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            out.push((state >> 24) as u8);
        } else {
            out.push(row[i % row.len()]);
        }
    }
    out
}

fn random_bytes(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        out.push((state >> 24) as u8);
    }
    out
}

fn periodic(len: usize, period: usize) -> Vec<u8> {
    let seed = random_bytes(period.max(1), 0x9e37_79b9);
    (0..len).map(|i| seed[i % period]).collect()
}

fn python_decode(data: &[u8], format: Format) -> Vec<u8> {
    let wbits = match format {
        Format::Raw => -15,
        Format::Zlib => 15,
        Format::Gzip => 31,
    };
    let script = format!(
        "import sys, zlib\ndata=sys.stdin.buffer.read()\nout=zlib.decompress(data, {wbits})\nsys.stdout.buffer.write(out)"
    );
    let mut child = Command::new("python3")
        .arg("-c")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python3");
    child.stdin.take().unwrap().write_all(data).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "python zlib failed for {format:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn ffzip_decode(data: &[u8], format: Format, max: u64) -> Vec<u8> {
    decompress(data, format, max).unwrap()
}

fn check_decoders(data: &[u8], format: Format, expected: &[u8]) {
    assert_eq!(ffzip_decode(data, format, expected.len() as u64), expected);
    assert_eq!(python_decode(data, format), expected);
}

struct SmallRng(u32);
impl SmallRng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + (self.next() as usize) % (hi - lo + 1)
    }
}

/// Drive an encoder with a schedule of (input_len, flush) operations and
/// pseudo-random output slice sizes, advancing slices by consumed/produced.
fn drive(
    enc: &mut Deflate,
    input: &[u8],
    ops: &[(usize, DeflateFlush)],
    out_sizes: &[usize],
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut input_at = 0usize;
    let mut size_at = 0usize;
    let mut calls = 0usize;
    for &(want, flush) in ops {
        let end = (input_at + want).min(input.len());
        let mut remaining = &input[input_at..end];
        input_at = end;
        loop {
            calls += 1;
            assert!(calls < 5_000_000, "encoder made no progress");
            let cap = out_sizes[size_at % out_sizes.len()];
            size_at += 1;
            let mut buf = vec![0u8; cap];
            let before_in = enc.total_in();
            let before_out = enc.total_out();
            let status = enc.compress(remaining, &mut buf, flush).unwrap();
            let consumed = (enc.total_in() - before_in) as usize;
            let produced = (enc.total_out() - before_out) as usize;
            assert!(consumed <= remaining.len());
            assert!(produced <= buf.len());
            out.extend_from_slice(&buf[..produced]);
            remaining = &remaining[consumed..];
            match status {
                Status::StreamEnd => {
                    assert_eq!(flush, DeflateFlush::Finish);
                    assert!(remaining.is_empty());
                    break;
                }
                Status::Ok => {
                    assert!(remaining.is_empty(), "Ok with unconsumed input");
                    assert_ne!(flush, DeflateFlush::Finish);
                    break;
                }
                Status::BufError => {
                    assert!(produced > 0 || consumed > 0, "BufError without progress");
                }
            }
        }
    }
    assert_eq!(input_at, input.len());
    out
}

#[test]
fn single_shot_finish_matches_existing_api_byte_for_byte() {
    for size in [0, 1, 2, 3, 4, 17, 4096, 65535, CHUNK_SIZE - 1, CHUNK_SIZE] {
        let data = pattern(size);
        for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
            for format in [Format::Raw, Format::Zlib, Format::Gzip] {
                let expected = compress(&data, level, format).unwrap();
                let mut enc = Deflate::new(format, level);
                let mut out = vec![0u8; expected.len() + 1024];
                let status = enc.compress(&data, &mut out, DeflateFlush::Finish).unwrap();
                assert_eq!(status, Status::StreamEnd, "{size} {level:?} {format:?}");
                let produced = enc.total_out() as usize;
                out.truncate(produced);
                assert_eq!(out, expected, "streaming mismatch {size} {level:?} {format:?}");
                assert_eq!(enc.total_in(), size as u64);
                check_decoders(&out, format, &data);
            }
        }
    }
}

#[test]
fn every_flush_mode_roundtrips_with_both_decoders() {
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
            let a = pattern(50_003);
            let b = periodic(30_001, 7);
            let c = random_bytes(12_345, 0xabcdef01);
            let d = pattern(17_777);
            let expected = [a.as_slice(), b.as_slice(), c.as_slice(), d.as_slice()].concat();
            let mut enc = Deflate::new(format, level);
            let mut out = Vec::new();
            let mut buf = vec![0u8; 256 * 1024];
            for (part, flush) in [
                (&a[..], DeflateFlush::PartialFlush),
                (&b[..], DeflateFlush::SyncFlush),
                (&c[..], DeflateFlush::FullFlush),
                (&d[..], DeflateFlush::Block),
            ] {
                let status = enc.compress(part, &mut buf, flush).unwrap();
                assert_eq!(status, Status::Ok, "{format:?} {level:?} {flush:?}");
                out.extend_from_slice(&buf[..enc.total_out() as usize - out.len()]);
            }
            let status = enc.compress(&[], &mut buf, DeflateFlush::Finish).unwrap();
            assert_eq!(status, Status::StreamEnd);
            out.extend_from_slice(&buf[..enc.total_out() as usize - out.len()]);
            assert_eq!(enc.total_in(), expected.len() as u64);
            assert_eq!(enc.total_out(), out.len() as u64);
            check_decoders(&out, format, &expected);
        }
    }
}

#[test]
fn sync_and_partial_and_block_byte_semantics() {
    // Raw level 0 makes the stored block and flush markers easy to inspect.
    let mut enc = Deflate::new(Format::Raw, Level::NONE);
    let mut buf = vec![0u8; 1024];
    let status = enc.compress(b"abc", &mut buf, DeflateFlush::PartialFlush).unwrap();
    assert_eq!(status, Status::Ok);
    let partial = buf[..enc.total_out() as usize].to_vec();
    assert_eq!(partial, vec![0, 3, 0, 0xfc, 0xff, b'a', b'b', b'c', 0x02]);
    let status = enc.compress(&[], &mut buf, DeflateFlush::Finish).unwrap();
    assert_eq!(status, Status::StreamEnd);
    let mut full = partial;
    full.extend_from_slice(&buf[..enc.total_out() as usize - full.len()]);
    check_decoders(&full, Format::Raw, b"abc");

    // Fresh raw PartialFlush with no data is exactly the 10-bit empty fixed block.
    let mut enc = Deflate::new(Format::Raw, Level::DEFAULT);
    let status = enc.compress(&[], &mut buf, DeflateFlush::PartialFlush).unwrap();
    assert_eq!(status, Status::Ok);
    assert_eq!(&buf[..enc.total_out() as usize], &[0x02]);
    let status = enc.compress(&[], &mut buf, DeflateFlush::Finish).unwrap();
    assert_eq!(status, Status::StreamEnd);
    let mut out = vec![0x02];
    out.extend_from_slice(&buf[..enc.total_out() as usize - 1]);
    check_decoders(&out, Format::Raw, b"");

    // Fresh raw SyncFlush is the aligned empty stored block: header/pad + 00 00 ff ff.
    let mut enc = Deflate::new(Format::Raw, Level::DEFAULT);
    let status = enc.compress(&[], &mut buf, DeflateFlush::SyncFlush).unwrap();
    assert_eq!(status, Status::Ok);
    assert_eq!(&buf[..enc.total_out() as usize], &[0, 0, 0, 0xff, 0xff]);
    let status = enc.compress(b"payload", &mut buf, DeflateFlush::Finish).unwrap();
    assert_eq!(status, Status::StreamEnd);
    let mut out = vec![0, 0, 0, 0xff, 0xff];
    out.extend_from_slice(&buf[..enc.total_out() as usize - out.len()]);
    check_decoders(&out, Format::Raw, b"payload");

    // A SyncFlush call ends with the marker bytes.
    for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
        for format in [Format::Raw, Format::Zlib, Format::Gzip] {
            let mut enc = Deflate::new(format, level);
            let mut out = Vec::new();
            let status = enc.compress(b"hello hello hello", &mut buf, DeflateFlush::SyncFlush).unwrap();
            assert_eq!(status, Status::Ok);
            out.extend_from_slice(&buf[..enc.total_out() as usize]);
            assert!(out.ends_with(&[0, 0, 0xff, 0xff]), "{format:?} {level:?}");
            let status = enc.compress(&[], &mut buf, DeflateFlush::Finish).unwrap();
            assert_eq!(status, Status::StreamEnd);
            out.extend_from_slice(&buf[..enc.total_out() as usize - out.len()]);
            check_decoders(&out, format, b"hello hello hello");
        }
    }

    // Block flush emits no sync marker/padding: its complete bytes are a
    // prefix of SyncFlush output and shorter by at least the marker bytes.
    let data = pattern(4000);
    let mut enc_block = Deflate::new(Format::Raw, Level::DEFAULT);
    let mut out_block = Vec::new();
    assert_eq!(
        enc_block.compress(&data, &mut buf, DeflateFlush::Block).unwrap(),
        Status::Ok
    );
    let block_flush_len = enc_block.total_out() as usize;
    out_block.extend_from_slice(&buf[..block_flush_len]);
    assert_eq!(
        enc_block.compress(&[], &mut buf, DeflateFlush::Finish).unwrap(),
        Status::StreamEnd
    );
    out_block.extend_from_slice(&buf[..enc_block.total_out() as usize - out_block.len()]);

    let mut enc_sync = Deflate::new(Format::Raw, Level::DEFAULT);
    let mut out_sync = Vec::new();
    assert_eq!(
        enc_sync.compress(&data, &mut buf, DeflateFlush::SyncFlush).unwrap(),
        Status::Ok
    );
    let sync_flush_len = enc_sync.total_out() as usize;
    out_sync.extend_from_slice(&buf[..sync_flush_len]);
    assert_eq!(
        enc_sync.compress(&[], &mut buf, DeflateFlush::Finish).unwrap(),
        Status::StreamEnd
    );
    out_sync.extend_from_slice(&buf[..enc_sync.total_out() as usize - out_sync.len()]);
    assert_eq!(&out_sync[..block_flush_len], &out_block[..block_flush_len]);
    assert!(sync_flush_len >= block_flush_len + 4);
    check_decoders(&out_block, Format::Raw, &data);
    check_decoders(&out_sync, Format::Raw, &data);
}

#[test]
fn sync_preserves_history_while_full_flush_resets_it() {
    let random_block = random_bytes(32 * 1024, 0x1357_9bdf);
    let data = [random_block.as_slice(), random_block.as_slice()].concat();
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let mut enc_sync = Deflate::new(format, Level::DEFAULT);
        let mut buf = vec![0u8; 128 * 1024];
        assert_eq!(
            enc_sync.compress(&random_block, &mut buf, DeflateFlush::SyncFlush).unwrap(),
            Status::Ok
        );
        let mut sync_out = buf[..enc_sync.total_out() as usize].to_vec();
        assert_eq!(
            enc_sync.compress(&random_block, &mut buf, DeflateFlush::Finish).unwrap(),
            Status::StreamEnd
        );
        sync_out.extend_from_slice(&buf[..enc_sync.total_out() as usize - sync_out.len()]);
        check_decoders(&sync_out, format, &data);

        let mut enc_full = Deflate::new(format, Level::DEFAULT);
        assert_eq!(
            enc_full.compress(&random_block, &mut buf, DeflateFlush::FullFlush).unwrap(),
            Status::Ok
        );
        let mut full_out = buf[..enc_full.total_out() as usize].to_vec();
        assert_eq!(
            enc_full.compress(&random_block, &mut buf, DeflateFlush::Finish).unwrap(),
            Status::StreamEnd
        );
        full_out.extend_from_slice(&buf[..enc_full.total_out() as usize - full_out.len()]);
        check_decoders(&full_out, format, &data);
        assert!(
            sync_out.len() + 20_000 < full_out.len(),
            "SyncFlush did not preserve history: sync={} full={} {format:?}",
            sync_out.len(),
            full_out.len()
        );
    }
}

#[test]
fn persistent_history_across_no_flush_calls_and_block_boundary() {
    // First 32 KiB random block followed by a repeat of the same block across
    // an internal 1 MiB block boundary. Without persistent history, the repeat
    // at the start of the second block would be stored again.
    // A low-alphabet but non-periodic 32 KiB block avoids the stored-block
    // detector while making cross-block matches cheap.
    let mut raw = random_bytes(32 * 1024, 0x2468_ace1);
    for b in &mut raw {
        *b = b'a' + (*b % 16);
    }
    let seed = raw;
    let mut data = Vec::new();
    while data.len() < CHUNK_SIZE + 32 * 1024 {
        let take = (CHUNK_SIZE + 32 * 1024 - data.len()).min(seed.len());
        data.extend_from_slice(&seed[..take]);
    }
    let mut enc = Deflate::new(Format::Raw, Level::DEFAULT);
    let mut out = Vec::new();
    let mut buf = vec![0u8; 256 * 1024];
    for chunk in data.chunks(7777) {
        let status = enc.compress(chunk, &mut buf, DeflateFlush::NoFlush).unwrap();
        assert_eq!(status, Status::Ok);
        out.extend_from_slice(&buf[..enc.total_out() as usize - out.len()]);
    }
    let status = enc.compress(&[], &mut buf, DeflateFlush::Finish).unwrap();
    assert_eq!(status, Status::StreamEnd);
    out.extend_from_slice(&buf[..enc.total_out() as usize - out.len()]);
    check_decoders(&out, Format::Raw, &data);
    // First block compresses the 32 KiB seed once; all later repeats,
    // including the final block after the 1 MiB boundary, reference it.
    assert!(out.len() < 40_000, "history not persistent: {}", out.len());
}

#[test]
fn random_chunk_splits_flush_schedules_and_tiny_outputs() {
    let mut rng = SmallRng(0x0bad_f00d);
    let datasets: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"tiny".to_vec(),
        pattern(12_345),
        random_bytes(20_000, 0x1111_2222),
        periodic(25_000, 3),
        pattern(80_000),
    ];
    let flushes = [
        DeflateFlush::NoFlush,
        DeflateFlush::PartialFlush,
        DeflateFlush::SyncFlush,
        DeflateFlush::FullFlush,
        DeflateFlush::Block,
    ];
    for data in &datasets {
        for format in [Format::Raw, Format::Zlib, Format::Gzip] {
            for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
                for trial in 0..3 {
                    let mut ops = Vec::new();
                    let mut at = 0usize;
                    while at < data.len() {
                        let take = rng.range(0, 9000).min(data.len() - at);
                        at += take;
                        let flush = if rng.range(0, 3) == 0 {
                            flushes[rng.range(0, flushes.len() - 1)]
                        } else {
                            DeflateFlush::NoFlush
                        };
                        ops.push((take, flush));
                    }
                    // Occasionally emit an empty flush before finishing.
                    if trial == 2 {
                        ops.push((0, flushes[rng.range(0, flushes.len() - 1)]));
                    }
                    ops.push((0, DeflateFlush::Finish));
                    let sizes = [1usize, 2, 3, 7, 13, 64, 257, 4096, 65537];
                    let mut enc = Deflate::new(format, level);
                    let out = drive(&mut enc, data, &ops, &sizes);
                    assert_eq!(enc.total_in(), data.len() as u64);
                    assert_eq!(enc.total_out(), out.len() as u64);
                    check_decoders(&out, format, data);
                }
            }
        }
    }
}

#[test]
fn finish_retries_with_no_input_and_more_output() {
    let data = pattern(70_000);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        for level in [Level::NONE, Level::DEFAULT, Level::BEST] {
            let mut enc = Deflate::new(format, level);
            let mut out = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            assert_eq!(
                enc.compress(&data, &mut buf, DeflateFlush::NoFlush).unwrap(),
                Status::Ok
            );
            out.extend_from_slice(&buf[..enc.total_out() as usize]);

            // Zero output space must not report StreamEnd.
            let mut empty = [];
            assert_eq!(
                enc.compress(&[], &mut empty, DeflateFlush::Finish).unwrap(),
                Status::BufError
            );
            assert!(enc.total_out() as usize == out.len());
            let mut done = false;
            while !done {
                let mut one = [0u8; 1];
                let before = enc.total_out() as usize;
                let status = enc.compress(&[], &mut one, DeflateFlush::Finish).unwrap();
                let produced = enc.total_out() as usize - before;
                out.extend_from_slice(&one[..produced]);
                match status {
                    Status::StreamEnd => done = true,
                    Status::BufError => assert_eq!(produced, 1),
                    Status::Ok => panic!("Finish returned Ok"),
                }
            }
            check_decoders(&out, format, &data);

            // Finish with input and output too small for the header/trailer:
            // the input slice must be retried with the same flush until consumed.
            let mut enc = Deflate::new(format, level);
            let mut remaining = &data[..];
            let mut out2 = Vec::new();
            let mut finished = false;
            while !finished {
                let mut one = [0u8; 1];
                let before_in = enc.total_in();
                let before_out = enc.total_out();
                let status = enc.compress(remaining, &mut one, DeflateFlush::Finish).unwrap();
                let consumed = (enc.total_in() - before_in) as usize;
                let produced = (enc.total_out() - before_out) as usize;
                remaining = &remaining[consumed..];
                out2.extend_from_slice(&one[..produced]);
                match status {
                    Status::StreamEnd => {
                        assert!(remaining.is_empty());
                        finished = true;
                    }
                    Status::BufError => assert!(consumed > 0 || produced > 0),
                    Status::Ok => panic!("Finish returned Ok"),
                }
            }
            check_decoders(&out2, format, &data);
        }
    }
}

#[test]
fn counters_reset_reuse_and_finished_errors() {
    let data = pattern(33_333);
    let mut enc = StreamEncoder::new(Format::Zlib, Level::DEFAULT);
    let mut out = Vec::new();
    let mut buf = vec![0u8; 128 * 1024];
    for round in 0..2 {
        if round == 1 {
            enc.reset();
            assert_eq!(enc.total_in(), 0);
            assert_eq!(enc.total_out(), 0);
        }
        let mut remaining = &data[..];
        loop {
            let before_in = enc.total_in();
            let before_out = enc.total_out();
            let status = enc.compress(remaining, &mut buf, DeflateFlush::Finish).unwrap();
            let consumed = (enc.total_in() - before_in) as usize;
            let produced = (enc.total_out() - before_out) as usize;
            remaining = &remaining[consumed..];
            out.extend_from_slice(&buf[..produced]);
            if status == Status::StreamEnd {
                break;
            }
            assert_eq!(status, Status::BufError);
        }
        assert_eq!(enc.total_in(), data.len() as u64);
        assert_eq!(enc.total_out(), out.len() as u64);
        check_decoders(&out, Format::Zlib, &data);
        assert!(matches!(
            enc.compress(&[], &mut buf, DeflateFlush::Finish),
            Err(Error::Finished)
        ));
        assert!(matches!(
            enc.compress(b"more", &mut buf, DeflateFlush::NoFlush),
            Err(Error::Finished)
        ));
        out.clear();
    }
    assert!(matches!(Level::new(10), Err(Error::InvalidLevel(10))));
    assert_eq!(enc.format(), Format::Zlib);
    assert_eq!(enc.level(), Level::DEFAULT);
}

#[test]
fn reset_after_partial_output_discards_unfinished_stream() {
    let data = pattern(50_000);
    let mut enc = Deflate::new(Format::Raw, Level::DEFAULT);
    let mut buf = [0u8; 5];
    let status = enc.compress(&data, &mut buf, DeflateFlush::NoFlush).unwrap();
    assert_eq!(status, Status::Ok);
    let status = enc.compress(&[], &mut buf, DeflateFlush::PartialFlush).unwrap();
    assert_eq!(status, Status::BufError);
    enc.reset();
    let mut out = vec![0u8; 128 * 1024];
    let status = enc.compress(&data, &mut out, DeflateFlush::Finish).unwrap();
    assert_eq!(status, Status::StreamEnd);
    out.truncate(enc.total_out() as usize);
    check_decoders(&out, Format::Raw, &data);
}

#[test]
fn decodes_with_decompressor_tiny_output_chunks() {
    let data = pattern(60_000);
    for format in [Format::Raw, Format::Zlib, Format::Gzip] {
        let mut enc = Deflate::new(format, Level::BEST);
        let mut code = Vec::new();
        let mut buf = vec![0u8; 1024];
        for part in data.chunks(3333) {
            assert_eq!(
                enc.compress(part, &mut buf, DeflateFlush::SyncFlush).unwrap(),
                Status::Ok
            );
            code.extend_from_slice(&buf[..enc.total_out() as usize - code.len()]);
        }
        assert_eq!(
            enc.compress(&[], &mut buf, DeflateFlush::Finish).unwrap(),
            Status::StreamEnd
        );
        code.extend_from_slice(&buf[..enc.total_out() as usize - code.len()]);

        let mut dec = Decompressor::new(format);
        let mut decoded = Vec::new();
        let mut at = 0usize;
        let mut small = [0u8; 17];
        loop {
            let end = (at + 23).min(code.len());
            let p = dec.decode(&code[at..end], &mut small).unwrap();
            at += p.consumed;
            decoded.extend_from_slice(&small[..p.produced]);
            if p.finished {
                break;
            }
        }
        assert_eq!(at, code.len());
        assert_eq!(decoded, data);
        assert_eq!(python_decode(&code, format), data);
    }
}
