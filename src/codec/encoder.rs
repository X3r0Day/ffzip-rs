use super::deflate::{StoredRange, encode_blocks, encode_mixed, encode_periodic, stored_blocks};
use super::matching::{RecordMatcher, record_layout, SimpleParser, Wide6Matcher, CompactMatcher, MatchFinder, Matcher, short_period};
use super::strategies::{
	PERIOD_PROBE_INTERVAL, Step, periodic_detect, periodic_emit, step, tuning,
};

pub(crate) struct Encoder {
    simple: Option<SimpleParser>,
	matcher: Option<Matcher>,
    compact: Option<CompactMatcher>,
    wide6: Option<Wide6Matcher>,
    record: Option<RecordMatcher<false>>,
	tokens: Vec<u32>,
}

impl Encoder {
	pub(crate) fn new() -> Self {
		Self { simple: None, matcher: None, compact: None, wide6: None, record: None, tokens: Vec::new() }
	}

	pub(crate) fn encode(&mut self, input: &[u8], last: bool, level: u32) -> Vec<u8> {
		if let Some(period) = short_period(input) {
			return encode_periodic(input, period, last);
		}
		if input.len() < 4 {
			return stored_blocks(input, last);
		}

        // Experimental fused single-chain parser. Preserve the old route
        // for small chunks/other levels and all existing ZIP/DEFLATE IO.
        if level == 9 && input.len() >= 128 * 1024 && !low_entropy_ascii(input) {
            let parser = self.simple.get_or_insert_with(SimpleParser::new);
            let Some(mut ranges) = parser.parse(input, &mut self.tokens, wide_binary(input)) else {
                return stored_blocks(input,last);
            };
            backward_coalesce(input,&mut self.tokens,&mut ranges);
            return if ranges.is_empty() {
                encode_blocks(input,&self.tokens,last)
            } else {
                encode_mixed(input,&self.tokens,&ranges,last)
            };
        }

        if level == 9 && input.len() >= 128 * 1024 && low_entropy_ascii(input) {
            if let Some(layout) = record_layout(input) {
                let matcher = self.record.get_or_insert_with(RecordMatcher::<false>::new);
                matcher.set_layout(layout);
                return Self::encode_with(matcher,&mut self.tokens,input,last,level);
            }
            let matcher=self.wide6.get_or_insert_with(Wide6Matcher::new);
            Self::encode_with(matcher,&mut self.tokens,input,last,level)
        } else if level == 9 && input.len() >= 128 * 1024 && !wide_binary(input) {
            let matcher = self.compact.get_or_insert_with(CompactMatcher::new);
            Self::encode_with(matcher, &mut self.tokens, input, last, level)
        } else {
            Self::encode_with(self.matcher.get_or_insert_with(Matcher::new), &mut self.tokens, input, last, level)
        }
    }

    /// Tokenize a new streaming block with up to 32 KiB of prior history.
    /// Returns true when the whole new block should be emitted as stored.
    pub(crate) fn tokenize_stream(
        &mut self,
        history: &[u8],
        input: &[u8],
        level: u32,
        scratch: &mut Vec<u8>,
        tokens: &mut Vec<u32>,
        ranges: &mut Vec<StoredRange>,
    ) -> bool {
        tokens.clear();
        ranges.clear();
        if input.is_empty() {
            return true;
        }
        let history_len = history.len();
        scratch.clear();
        scratch.reserve(history_len + input.len());
        scratch.extend_from_slice(history);
        scratch.extend_from_slice(input);
        let x = &scratch[..];
        let wide = level == 9 && input.len() >= 128 * 1024 && wide_binary(input);
        let matcher = self.matcher.get_or_insert_with(Matcher::new);
        matcher.reset();
        matcher.configure(wide);
        if history_len != 0 {
            matcher.reindex(x, 0, history_len);
        }
        let mut tune = tuning(level);
        if wide {
            tune.depth = 24;
            tune.nice = 32;
            tune.lazy_depth = 4;
        }
        let target = input.len() / 4 + 16;
        if tokens.capacity() < target {
            tokens.reserve(target - tokens.capacity());
        }
        let mut pos = history_len;
        let mut misses = 0u32;
        let mut matches = 0usize;
        let mut next_period_probe = history_len;
        let mut unindexed_from: Option<usize> = None;
        while pos + 4 <= x.len() {
            if pos >= next_period_probe {
                if let Some((period, end)) = periodic_detect(x, pos) {
                    if unindexed_from.is_none() {
                        unindexed_from = Some(pos);
                    }
                    matches += periodic_emit(
                        x,
                        pos,
                        period,
                        end,
                        tune.max_match as usize,
                        tokens,
                    );
                    misses = 0;
                    pos = end;
                    next_period_probe = pos;
                    continue;
                }
                next_period_probe = pos + PERIOD_PROBE_INTERVAL;
            }
            if let Some(gap_start) = unindexed_from.take() {
                matcher.reindex(x, gap_start, pos);
            }
            match step(x, &mut pos, &tune, matcher, tokens, &mut misses, &mut matches) {
                Step::Continue => {}
                Step::Raw(start, end) => {
                    let token_end = tokens.len();
                    let token_start = token_end - (end - start);
                    ranges.push(StoredRange {
                        token_start,
                        token_end,
                        start: start - history_len,
                        end: end - history_len,
                    });
                    next_period_probe = pos;
                }
                Step::Stored => return true,
                Step::Done => break,
            }
        }
        while pos < x.len() {
            tokens.push(x[pos] as u32);
            pos += 1;
        }
        if matches == 0 {
            return true;
        }
        if level == 9 && input.len() >= 16384 {
            backward_coalesce(input, tokens, ranges);
        }
        false
    }

    fn encode_with<M: MatchFinder>(matcher: &mut M, tokens: &mut Vec<u32>,
        input: &[u8], last: bool, level: u32) -> Vec<u8>
    {
        matcher.reset();
        tokens.clear();
		let target = input.len() / 4 + 16;
		if tokens.capacity() < target {
			tokens.reserve(target - tokens.capacity());
		}
		let mut tune = tuning(level);
		let wide = level == 9 && input.len() >= 128*1024 && wide_binary(input);
		matcher.configure(wide);
		if wide {
			// Wide-distance short matching is more useful in byte-diverse
			// binary streams than an expensive two-position lazy search.
			tune.depth = 24; tune.nice = 32; tune.lazy_depth = 4;
		}
		let (mut pos, mut misses, mut matches) = (0usize, 0u32, 0usize);
		let mut next_period_probe = 0usize;
		let mut unindexed_from: Option<usize> = None;
		let mut stored_ranges: Vec<StoredRange> = Vec::new();
		while pos + 4 <= input.len() {
			if pos >= next_period_probe {
				if let Some((period, end)) = periodic_detect(input, pos) {
					if unindexed_from.is_none() {
						unindexed_from = Some(pos);
					}
					matches += periodic_emit(
						input,
						pos,
						period,
						end,
						tune.max_match as usize,
						tokens,
					);
					misses = 0;
					pos = end;
					next_period_probe = pos;
					continue;
				}
				next_period_probe = pos + PERIOD_PROBE_INTERVAL;
			}
			if let Some(gap_start) = unindexed_from.take() {
				matcher.reindex(input, gap_start, pos);
			}
			match step(
				input,
				&mut pos,
				&tune,
				matcher,
				tokens,
				&mut misses,
				&mut matches,
			) {
				Step::Continue => {}
				Step::Raw(start, end) => {
					let token_end = tokens.len();
					let token_start = token_end - (end - start);
					stored_ranges.push(StoredRange { token_start, token_end, start, end });
					next_period_probe = pos;
				}
				Step::Stored => return stored_blocks(input, last),
				Step::Done => break,
			}
		}
		while pos < input.len() {
			tokens.push(input[pos] as u32);
			pos += 1;
		}
		if matches == 0 {
			return stored_blocks(input, last);
		}
		if level == 9 && input.len() >= 16384 {
			backward_coalesce(input, tokens, &mut stored_ranges);
		}
		if stored_ranges.is_empty() {
			encode_blocks(input, tokens, last)
		} else {
			encode_mixed(input, tokens, &stored_ranges, last)
		}
	}
}


fn wide_binary(input:&[u8])->bool {
	let mut masks = [[0u64;4];2];
	let mut ascii = 0;
	for q in 0..4 {
		let off = (q*(input.len()-256)/3)&!1;
		for (i,&b) in input[off..off+256].iter().enumerate() {
			masks[i&1][(b>>6) as usize] |= 1 << (b&63);
			ascii += usize::from(matches!(b, b' '..=b'~' | b'\t' | b'\r' | b'\n'));
		}
	}
	let n = masks.map(|m|m.iter().map(|v|v.count_ones()).sum::<u32>());
	ascii < 665 && (n[0].min(n[1]) >= 40 || n[0].max(n[1]) >= 140)
}

// Revise the token boundaries after parsing, without any new hash-table probes.
// A verified backward match can cover earlier literals and whole matches, or
// move a boundary to a cheaper DEFLATE length code. Raw ranges remain intact.
const MATCH: u32 = 0x8000_0000;

#[inline(always)]
fn token_len(t: u32) -> usize {
	if t & MATCH != 0 { ((t >> 16) & 511) as usize } else { 1 }
}

#[inline(always)]
fn length_bits(len: usize) -> i32 {
	let i = super::deflate::format::LEN_INDEX[len] as usize;
	let extra = if i >= 8 && i < 28 { (i - 4) / 4 } else { 0 };
	(if i <= 22 { 7 } else { 8 }) + extra as i32
}

/// Number of equal bytes ending at a and b (exclusive), up to limit.
/// Word comparison visits the high-address bytes first.
#[inline]
fn backward_equal(x: &[u8], a: usize, b: usize, limit: usize) -> usize {
	debug_assert!(limit > 0 && x[a-1] == x[b-1]);
	let mut n = 0;
	while n + 8 <= limit {
		let aa = unsafe { x.as_ptr().add(a-n-8).cast::<u64>().read_unaligned().to_le() };
		let bb = unsafe { x.as_ptr().add(b-n-8).cast::<u64>().read_unaligned().to_le() };
		let diff = aa ^ bb;
		if diff != 0 {
			return n + diff.leading_zeros() as usize / 8;
		}
		n += 8;
	}
	while n < limit && x[a-n-1] == x[b-n-1] { n += 1; }
	n
}

fn backward_coalesce(input: &[u8], tokens: &mut Vec<u32>, ranges: &mut [StoredRange]) {
	let mut read = 0;
	let mut write = 0;
	let mut pos = 0;
	for range in ranges {
		let count = range.token_end - range.token_start;
		coalesce_segment(input, tokens, read, range.token_start, &mut write, &mut pos);
		debug_assert_eq!(pos, range.start);
		read = range.token_end;
		if write != range.token_start {
			tokens.copy_within(range.token_start..range.token_end, write);
		}
		range.token_start = write;
		write += count;
		range.token_end = write;
		pos = range.end;
	}
	let total = tokens.len();
	coalesce_segment(input, tokens, read, total, &mut write, &mut pos);
	debug_assert_eq!(pos, input.len());
	tokens.truncate(write);
}

#[inline]
fn coalesce_segment(input: &[u8], tokens: &mut [u32], start: usize, end: usize,
	write: &mut usize, pos: &mut usize)
{
	let floor = *write;
	let origin = *pos;
	let (mut w, mut p) = (*write, *pos);
	for r in start..end {
		let mut t = tokens[r];
		let len = token_len(t);
		if t & MATCH != 0 && len < 258 && w > floor {
			let dist = (t & 65535) as usize;
			if p > origin && p > dist && input[p-1] == input[p-dist-1] {
				let limit = (258 - len).min(p - origin).min(p-dist);
				let ext = backward_equal(input, p, p-dist, limit);
				let (mut k, mut used) = (w, 0usize);
				while k > floor && used < ext {
					let prev = tokens[k-1];
					let plen = token_len(prev);
					if plen > ext - used { break; }
					// Removing a whole token always reduces fixed bit cost:
					// literal costs >= 8, match costs >= 12, and growing
					// the new length code adds at most 6 bits.
					k -= 1;
					used += plen;
				}
				if k > floor && used < ext {
					let prev = tokens[k-1];
					let plen = token_len(prev);
					if prev & MATCH != 0 && plen >= 4 {
						let max_shift = (ext-used).min(plen-3);
						let current = len + used;
						let base_cost = length_bits(plen) + length_bits(current);
						let (mut best_gain, mut best_shift) = (0, 0usize);
						let mut consider = |shift: usize| {
							if shift == 0 || shift > max_shift { return; }
							let gain = base_cost - length_bits(current+shift) - length_bits(plen-shift);
							if gain > best_gain || (gain == best_gain && current+shift == 258) {
								best_gain = gain;
								best_shift = shift;
							}
						};
						consider(max_shift);
						if current + max_shift < 258 {
							for edge in [11,19,35,67,115,131] {
								if edge > current && edge <= current + max_shift {
									consider(edge - current - 1);
								}
							}
						}
						if best_shift != 0 {
							tokens[k-1] = MATCH | (((plen-best_shift) as u32) << 16) | (prev & 65535);
							used += best_shift;
						}
					}
				}
				if used != 0 {
					w = k;
					t = MATCH | (((len+used) as u32) << 16) | dist as u32;
				}
			}
		}
		if w != r || tokens[r] != t { tokens[w] = t; }
		w += 1;
		p += len;
	}
	*write = w;
	*pos = p;
}

pub(crate) fn low_entropy_ascii(input: &[u8]) -> bool {
    if input.len() < 256 { return false; }
    let mut mask = [0u64; 4];
    let mut printable = 0usize;
    let (mut digits,mut markup,mut spaces)=(0usize,0usize,0usize);
    for q in 0..4 {
        let off = q * (input.len() - 256) / 3;
        for &v in &input[off..off+256] {
            mask[(v>>6) as usize] |= 1u64 << (v&63);
            digits+=usize::from(v.is_ascii_digit());
            markup+=usize::from(matches!(v,b'<'|b'>'|b'='|b'/'));
            spaces+=usize::from(v==b' ');
            printable += usize::from(matches!(v,b' '..=b'~'|b'\t'|b'\r'|b'\n'));
        }
    }
    if printable < 922 || mask.iter().map(|v|v.count_ones()).sum::<u32>() > 80 {
        return false;
    }
    // Dense markup and numeric-heavy records still benefit from a wider
    // prefix. A moderate digit count alone is weak evidence: tab-separated
    // number-to-text mappings have short changing fields and repeated text.
    if markup >= 160 && spaces <= 64 { return true; }
    if digits < 128 { return false; }
    if digits >= 256 || spaces >= 128 || mask[0] & (1u64 << b'\t') == 0 {
        return true;
    }
    // Only revisit the small existing four samples for plausible sparse
    // tabular records. No extra per-input-byte work or history table.
    let mut tabs = 0usize;
    for q in 0..4 {
        let off = q * (input.len() - 256) / 3;
        tabs += input[off..off+256].iter().filter(|&&v| v == b'\t').count();
    }
    tabs < 32
}

#[cfg(test)]
mod route_tests {
    use super::low_entropy_ascii;

    #[test]
    fn wide_prefix_distinguishes_numeric_and_tabular_text() {
        let grid = b"     1234    -5678    9012    3456   0   0  0  0\n".repeat(300);
        let table = b"0x1234\t0x5678\t# REPEATED SYMBOL NAME AND DESCRIPTION\r\n".repeat(300);
        let dense_number_text = b"[(A)-330(b)1(c)-245(d)22(e)]TJ 0 -13.529 Td ".repeat(300);
        let markup = b"<field><x>1</x><y>2</y></field><item>3</item>\n".repeat(300);
        let prose = b"The quick brown fox jumps over the quiet river and rests.\n".repeat(300);
        assert!(low_entropy_ascii(&grid));
        assert!(!low_entropy_ascii(&table));
        assert!(low_entropy_ascii(&dense_number_text));
        assert!(low_entropy_ascii(&markup));
        assert!(!low_entropy_ascii(&prose));
    }
}
