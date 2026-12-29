use super::super::matching::MatchFinder;
use super::{MATCH_TAG, MIN_STORE_RUN, SKIP_AFTER, stored_detect};

pub(crate) struct Tuning {
	pub(crate) depth: usize,
	pub(crate) nice: u16,
	pub(crate) lazy_depth: usize,
	pub(crate) lazy_max: u16,
	pub(crate) max_match: u16,
}

pub(crate) fn tuning(level: u32) -> Tuning {
	match level {
		0..=1 => Tuning { depth: 1, nice: 16, lazy_depth: 1, lazy_max: 0, max_match: 32 },
		2 => Tuning { depth: 2, nice: 16, lazy_depth: 1, lazy_max: 0, max_match: 64 },
		3 => Tuning { depth: 4, nice: 16, lazy_depth: 2, lazy_max: 32, max_match: 128 },
		4 => Tuning { depth: 6, nice: 24, lazy_depth: 2, lazy_max: 64, max_match: 258 },
		5 => Tuning { depth: 8, nice: 24, lazy_depth: 2, lazy_max: 128, max_match: 258 },
		6 => Tuning { depth: 10, nice: 32, lazy_depth: 4, lazy_max: 128, max_match: 258 },
		7 => Tuning { depth: 12, nice: 32, lazy_depth: 4, lazy_max: 258, max_match: 258 },
		8 => Tuning { depth: 14, nice: 32, lazy_depth: 4, lazy_max: 258, max_match: 258 },
		_ => Tuning { depth: 32, nice: 128, lazy_depth: 32, lazy_max: 258, max_match: 258 },
	}
}

pub(crate) enum Step {
	Continue,
	Raw(usize, usize),
	Stored,
	Done,
}

#[inline(always)]
pub(crate) fn step<M: MatchFinder>(
	input: &[u8],
	pos: &mut usize,
	tune: &Tuning,
	matcher: &mut M,
	tokens: &mut Vec<u32>,
	misses: &mut u32,
	matches: &mut usize,
) -> Step {
	let mut best = matcher.search(input, *pos, tune.depth, tune.nice);
	if best.len > tune.max_match {
		best.len = tune.max_match;
	}
	let mut indexed_ahead = 0usize;
	if tune.depth >= 32 && best.len >= 3 {
		// A lazy search is also the insertion of the next position.  If
		// that match wins, reuse it rather than searching the same history twice.
		while best.len < tune.nice && *pos + 5 <= input.len() {
			let next = matcher.search_above(input, *pos + 1, tune.lazy_depth, tune.nice, best.saving + 4);
			indexed_ahead = 1;
			if next.saving > best.saving + 4 && next.len >= 3 {
				tokens.push(input[*pos] as u32);
				*pos += 1;
				best = next;
				*misses = 0;
				indexed_ahead = 0;
				continue;
			}
			// A second lazy candidate can justify two literals. Its search
			// also inserts that position, avoiding repeated hash work.
			if matcher.second_lazy(best) && *pos + 6 <= input.len() {
				let second = matcher.search_above(input, *pos + 2, (tune.lazy_depth / 2).max(1), tune.nice, best.saving + 12);
				indexed_ahead = 2;
				if second.saving > best.saving + 12 && second.len >= 3 {
					tokens.push(input[*pos] as u32);
					tokens.push(input[*pos+1] as u32);
					*pos += 2;
					best = second;
					*misses = 0;
					indexed_ahead = 0;
					continue;
				}
			}
			break;
		}
	} else if best.len >= 3 && best.len <= tune.lazy_max && *pos + 5 <= input.len() {
		let next = matcher.search_at(input, *pos + 1, tune.lazy_depth, tune.nice);
		if next.saving > best.saving + 4 {
			tokens.push(input[*pos] as u32);
			*pos += 1;
			*misses = 0;
			return Step::Continue;
		}
	}
	if best.len >= 3 {
		let end = *pos + best.len as usize;
		tokens.push(MATCH_TAG | ((best.len as u32) << 16) | best.dist as u32);
		*matches += 1;
		*misses = 0;
		let start = *pos;
		matcher.insert_match(input,start + 1 + indexed_ahead,end,best.dist as usize);
		*pos = end;
		return Step::Continue;
	}

	tokens.push(input[*pos] as u32);
	*misses += 1;
	if *misses >= SKIP_AFTER {
		let lit_start = *pos + 1 - *misses as usize;
		if let Some(end) = stored_detect(input, lit_start) {
			if end == input.len() && *matches == 0 {
				return Step::Stored;
			}
			for &byte in &input[*pos + 1..end] {
				tokens.push(byte as u32);
			}
			*pos = end;
			*misses = 0;
			if end - lit_start >= MIN_STORE_RUN {
				return Step::Raw(lit_start, end);
			}
			return Step::Continue;
		}
		let start = *pos + 1;
		let mut probe = *pos + 4;
		let mut found = false;
		while probe + 4 <= input.len() {
			let mut hit = matcher.skip_probe(input, probe);
			if hit.len > tune.max_match {
				hit.len = tune.max_match;
			}
			if hit.len >= 4 {
				for &byte in &input[start..probe] {
					tokens.push(byte as u32);
				}
				tokens.push(MATCH_TAG | ((hit.len as u32) << 16) | hit.dist as u32);
				*matches += 1;
				let end = probe + hit.len as usize;
				matcher.insert_match(input,probe+1,end,hit.dist as usize);
				*pos = end;
				found = true;
				break;
			}
			probe += 4;
		}
		if found {
			*misses = 0;
			return Step::Continue;
		}
		if *matches == 0 {
			return Step::Stored;
		}
		for &byte in &input[start..] {
			tokens.push(byte as u32);
		}
		*pos = input.len();
		return Step::Done;
	}
	*pos += 1;
	Step::Continue
}
