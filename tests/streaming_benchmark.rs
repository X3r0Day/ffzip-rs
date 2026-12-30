use ffzip_rs::deflate::{
    CompressionLevel as Level, Deflate, DeflateFlush, Format, Status, compress,
};
use std::time::{Duration, Instant};

fn text_data(len: usize) -> Vec<u8> {
    const WORDS: &[&str] = &[
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
        "india", "juliet", "kilo", "lima", "mike", "november", "oscar", "papa",
        "record", "stream", "window", "compress", "deflate", "block", "flush", "match",
    ];
    let mut out = Vec::with_capacity(len + 64);
    let mut state = 0x1234_5678u32;
    let mut line = 0u32;
    while out.len() < len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let a = WORDS[(state & 31) as usize % WORDS.len()];
        let b = WORDS[((state >> 8) & 31) as usize % WORDS.len()];
        let c = WORDS[((state >> 16) & 31) as usize % WORDS.len()];
        let value = (state % 100_000) as u32;
        out.extend_from_slice(
            format!("{line:07} {a:8} {b:9} {c:10} value={value:05} status=active\n").as_bytes(),
        );
        line += 1;
    }
    out.truncate(len);
    out
}

fn binary_data(len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9u32;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        out.push((state >> 24) as u8);
    }
    out
}

fn bench<F: FnMut() -> usize>(runs: usize, mut f: F) -> (Duration, usize) {
    let _ = f();
    let mut samples = Vec::with_capacity(runs);
    let mut out_len = 0;
    for _ in 0..runs {
        let start = Instant::now();
        out_len = f();
        samples.push(start.elapsed());
    }
    samples.sort();
    (samples[samples.len() / 2], out_len)
}

fn stream_compress(
    data: &[u8],
    level: Level,
    chunk: usize,
    flush: DeflateFlush,
) -> usize {
    let mut enc = Deflate::new(Format::Raw, level);
    let mut out = Vec::with_capacity(data.len() + 4096);
    let mut buf = vec![0u8; 256 * 1024];
    for part in data.chunks(chunk) {
        let mut remaining = part;
        loop {
            let before_in = enc.total_in();
            let before_out = enc.total_out();
            let status = enc.compress(remaining, &mut buf, flush).unwrap();
            let consumed = (enc.total_in() - before_in) as usize;
            let produced = (enc.total_out() - before_out) as usize;
            remaining = &remaining[consumed..];
            out.extend_from_slice(&buf[..produced]);
            if status == Status::Ok {
                break;
            }
            assert_eq!(status, Status::BufError);
        }
    }
    loop {
        let before_out = enc.total_out();
        let status = enc.compress(&[], &mut buf, DeflateFlush::Finish).unwrap();
        let produced = (enc.total_out() - before_out) as usize;
        out.extend_from_slice(&buf[..produced]);
        if status == Status::StreamEnd {
            break;
        }
        assert_eq!(status, Status::BufError);
    }
    out.len()
}

#[test]
#[ignore]
fn streaming_benchmark() {
    let runs = 3;
    let size = 4 * 1024 * 1024;
    let datasets = [("text", text_data(size)), ("binary", binary_data(size))];
    println!("\n== NoFlush streaming vs existing one-shot (Raw, 4 MiB) ==");
    println!("dataset level  mode          mib/s   ratio   bytes");
    for (name, data) in &datasets {
        for level_num in [0u32, 1, 6, 9] {
            let level = Level::new(level_num).unwrap();
            let (existing_time, existing_len) = bench(runs, || {
                compress(data, level, Format::Raw).unwrap().len()
            });
            let (stream_time, stream_len) = bench(runs, || {
                stream_compress(data, level, data.len(), DeflateFlush::NoFlush)
            });
            let mb = data.len() as f64 / (1024.0 * 1024.0);
            for (label, time, len) in [
                ("existing", existing_time, existing_len),
                ("stream", stream_time, stream_len),
            ] {
                println!(
                    "{name:7} L{level_num}   {label:11} {:7.1} {:8.4} {len:8}",
                    mb / time.as_secs_f64(),
                    len as f64 / data.len() as f64,
                );
            }
        }
    }

    println!("\n== Flush overhead at level 6, 4 MiB text, 64 KiB input chunks ==");
    println!("flush          mib/s   ratio   bytes");
    let data = &datasets[0].1;
    for flush in [
        DeflateFlush::NoFlush,
        DeflateFlush::PartialFlush,
        DeflateFlush::Block,
        DeflateFlush::SyncFlush,
        DeflateFlush::FullFlush,
    ] {
        let (time, len) = bench(runs, || {
            stream_compress(data, Level::DEFAULT, 64 * 1024, flush)
        });
        let mb = data.len() as f64 / (1024.0 * 1024.0);
        println!(
            "{flush:?}\t{:7.1} {:8.4} {len:8}",
            mb / time.as_secs_f64(),
            len as f64 / data.len() as f64,
        );
    }

    println!("\n== Single Finish call streaming vs existing (4 MiB text) ==");
    println!("level  existing mib/s  stream mib/s  existing bytes  stream bytes");
    for level_num in [0u32, 1, 6, 9] {
        let level = Level::new(level_num).unwrap();
        let (et, el) = bench(runs, || compress(data, level, Format::Raw).unwrap().len());
        let (st, sl) = bench(runs, || {
            let mut enc = Deflate::new(Format::Raw, level);
            let mut out = vec![0u8; data.len() + 65536];
            let status = enc.compress(data, &mut out, DeflateFlush::Finish).unwrap();
            assert_eq!(status, Status::StreamEnd);
            enc.total_out() as usize
        });
        let mb = data.len() as f64 / (1024.0 * 1024.0);
        println!(
            "L{level_num}    {:7.1}      {:7.1}      {el:8}      {sl:8}",
            mb / et.as_secs_f64(),
            mb / st.as_secs_f64()
        );
    }
}
