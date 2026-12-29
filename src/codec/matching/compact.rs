use super::chain::{Table, Match, hash3, hash4, hash8, word4, word8, match_length,
    probe3_limit, probe_at, probe_skip};
use super::MatchFinder;
use super::super::deflate::format::match_saving;

const WINDOW: usize = 1 << 15;
const MASK: usize = WINDOW - 1;
const HASH_SIZE: usize = 1 << 16;
const HASH3_SIZE: usize = 1 << 15;
const DEAD: i16 = i16::MIN;
const NONE: u32 = u32::MAX;
type Pair = [i16; 2];
const EMPTY: Pair = [DEAD; 2];

pub(crate) struct CompactMatcher {
    head: Table<Pair>,
    links: Table<Pair>,
    short: Table<Pair>,
    long: Table<i16>,
    base: usize,
    short_limit: usize,
}

// Signed positions refer to the current 32 KiB frame. The sentinel is the
// mathematically oldest position at a frame boundary, so only distance 32768
// at that exact boundary is unrepresentable. All other retained positions map
// to their exact absolute locations.
#[inline(always)]
fn absolute(base: usize, encoded: i16) -> u32 {
    if encoded == DEAD { NONE } else { (base as i32 + i32::from(encoded)) as u32 }
}

// Rebase only the live tables. Links are snapshots in their node's insertion
// frame, not in the current frame, so they must never be rebased.
#[inline]
fn shift_frame(values: &mut [i16]) {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{__m128i, _mm_adds_epi16, _mm_loadu_si128,
            _mm_set1_epi16, _mm_storeu_si128};
        let mut q = values.chunks_exact_mut(8);
        unsafe {
            let delta = _mm_set1_epi16(i16::MIN);
            for words in &mut q {
                let p = words.as_mut_ptr().cast::<__m128i>();
                _mm_storeu_si128(p, _mm_adds_epi16(_mm_loadu_si128(p), delta));
            }
        }
        for v in q.into_remainder() { *v = v.saturating_add(i16::MIN); }
    }
    #[cfg(not(target_arch = "x86_64"))]
    for v in values { *v = v.saturating_add(i16::MIN); }
}

impl CompactMatcher {
    pub(crate) fn new() -> Self {
        Self {
            head: Table::new(vec![EMPTY; HASH_SIZE]),
            links: Table::new(vec![EMPTY; WINDOW]),
            short: Table::new(vec![EMPTY; HASH3_SIZE]),
            long: Table::new(vec![DEAD; HASH_SIZE]),
            base: 0,
            short_limit: 64,
        }
    }

    fn clear_heads(&mut self) {
        self.head.fill(EMPTY);
        self.short.fill(EMPTY);
        self.long.fill(DEAD);
    }

    #[inline(always)]
    fn advance(&mut self, pos: usize) {
        debug_assert!(pos >= self.base);
        if pos < self.base + WINDOW { return; }
        let base = pos & !MASK;
        if base - self.base == WINDOW {
            shift_frame(self.head.as_flattened_mut());
            shift_frame(self.short.as_flattened_mut());
            shift_frame(&mut self.long);
        } else {
            // A skip or periodic region can jump multiple frames.
            self.clear_heads();
        }
        self.base = base;
    }

    #[inline(always)]
    fn put(&mut self, pos: usize, seed: u32) -> (Pair, Pair) {
        self.advance(pos);
        let relative = (pos - self.base) as i16;
        let h = hash4(seed);
        let previous = self.head[h];
        self.links[pos & MASK] = previous;
        self.head[h] = [relative, previous[0]];
        let h = hash3(seed & 0x00ff_ffff);
        let short = self.short[h];
        self.short[h] = [relative, short[0]];
        (previous, short)
    }

    #[inline(always)]
    fn insert4_only(&mut self, pos:usize, hash:usize) {
        let previous = self.head[hash];
        self.links[pos & MASK] = previous;
        self.head[hash] = [(pos-self.base) as i16,previous[0]];
    }

    // Each visited pair contains two consecutive candidates in this hash
    // chain. Only the second node requires a dependent link-table load.
    #[inline(always)]
    fn scan(&self, x: &[u8], pos: usize, seed: u32, mut pair: Pair,
        depth: usize, nice: u16, cutoff: i32) -> Match
    {
        // Length code and distance code cost at least 12 bits. A smaller
        // candidate cannot beat cutoff, regardless of distance.
        let need = if cutoff > 0 { ((cutoff + 12) / 8 + 1) as usize } else { 3 };
        let mut best = if cutoff > 0 { Match { len: need.saturating_sub(1).min(258) as u16, dist: 0, saving: cutoff } } else { Match::default() };
        let mut walked = 0usize;
        let mut frame = self.base;
        let limit = pos.saturating_sub(WINDOW);
        let max_len = (x.len() - pos).min(258);
        while walked < depth {
            let a = absolute(frame, pair[0]) as usize;
            if a < limit || a >= pos { break; }
            chain_probe(x, pos, a, seed, max_len, &mut best);
            walked += 1;
            if walked == depth || (best.dist != 0 && best.len >= nice) || best.len as usize >= max_len { break; }

            let b = absolute(frame, pair[1]) as usize;
            if b < limit || b >= a { break; }
            chain_probe(x, pos, b, seed, max_len, &mut best);
            walked += 1;
            if (best.dist != 0 && best.len >= nice) || best.len as usize >= max_len || (pos - b) == WINDOW { break; }

            // Stored offsets are relative to the frame of b at insertion.
            // A ring slot can only have been overwritten if b is exactly
            // WINDOW bytes behind pos; the check above excludes that case.
            pair = self.links[b & MASK];
            frame = b & !MASK;
        }
        best
    }

    #[inline(always)]
    fn finish(&self, x: &[u8], pos: usize, seed: u32, near: u32,
        long: u32, short: Pair, mut best: Match) -> Match
    {
        if best.len < 258 && long != near {
            let old = long as usize;
            if old < pos && pos - old <= WINDOW {
                let n=best.len as usize;
                if n<4 || n<=x.len()-pos && unsafe { *x.get_unchecked(pos+n-1) == *x.get_unchecked(old+n-1) } {
                    probe_at(x, pos, old, seed, &mut best);
                }
            }
        }
        if best.saving < 8 {
            let seed3 = seed & 0x00ff_ffff;
            if !probe3_limit(x, pos, absolute(self.base, short[0]), seed3, self.short_limit, &mut best) {
                probe3_limit(x, pos, absolute(self.base, short[1]), seed3, self.short_limit, &mut best);
            }
        }
        best
    }
}

#[inline(always)]
fn chain_probe(x: &[u8], pos: usize, old: usize, seed: u32, max_len: usize, best: &mut Match) {
    // Nearest-to-farthest walk: no equal or shorter match can beat best.
    let n = best.len as usize;
    if n >= 4 && (n >= max_len || unsafe { *x.get_unchecked(pos+n) != *x.get_unchecked(old+n) }) { return; }
    if word4(x, old) != seed { return; }
    let len = match_length(x, pos, old, max_len);
    if len <= n { return; }
    let distance = pos - old;
    let saving = match_saving(len, distance);
    if saving > best.saving {
        *best = Match { len: len as u16, dist: distance as u16, saving };
    }
}

impl MatchFinder for CompactMatcher {
    #[inline(always)] fn configure(&mut self, wide:bool) { self.short_limit = if wide {8192} else {64}; }
    fn reset(&mut self) {
        self.clear_heads();
        self.base = 0;
        // Links need not be cleared. No old link is reachable from a reset head.
    }

    fn reindex(&mut self, x: &[u8], from: usize, to: usize) {
        self.insert_run(x,from.max(to.saturating_sub(WINDOW)),to);
    }

    #[inline(always)]
    fn insert(&mut self, x: &[u8], pos: usize) {
        self.put(pos, word4(x, pos));
    }

    #[inline(always)]
    fn insert_run(&mut self,x:&[u8],from:usize,to:usize) {
        let limit = to.min(x.len().saturating_sub(3));
        // Earlier short entries cannot be observed by the next lookup.
        let cut = to.saturating_sub(self.short_limit).min(limit);
        let mut p=from;
        while p<cut {
            self.advance(p);
            let end=cut.min(self.base+WINDOW);
            while p+4<=end && p+8<=x.len() {
                let w=word8(x,p);
                let h0=hash4(w as u32);
                let h1=hash4((w>>8) as u32);
                let h2=hash4((w>>16) as u32);
                let h3=hash4((w>>24) as u32);
                // Keep insertion order even if two seeds hash identically.
                self.insert4_only(p,h0);
                self.insert4_only(p+1,h1);
                self.insert4_only(p+2,h2);
                self.insert4_only(p+3,h3);
                p+=4;
            }
            while p<end {
                self.insert4_only(p,hash4(word4(x,p)));
                p+=1;
            }
        }
        for p in from.max(cut)..limit { self.insert(x,p); }
    }

    #[inline(always)]
    fn search(&mut self, x: &[u8], pos: usize, depth: usize, nice: u16) -> Match {
        let seed = word4(x, pos);
        let (pair, short) = self.put(pos, seed);
        let near = absolute(self.base, pair[0]);
        let old = near as usize;
        let mut long = NONE;
        if pos + 8 <= x.len() && old < pos && pos - old <= WINDOW && word4(x, old) == seed {
            let h = hash8(word8(x, pos));
            long = absolute(self.base, self.long[h]);
            self.long[h] = (pos - self.base) as i16;
        }
        let best = self.scan(x, pos, seed, pair, depth, nice, 0);
        self.finish(x, pos, seed, near, long, short, best)
    }

    #[inline(always)]
    fn search_above(&mut self, x: &[u8], pos: usize, depth: usize, nice: u16, cutoff: i32) -> Match {
        let seed = word4(x, pos);
        let (pair, short) = self.put(pos, seed);
        let near = absolute(self.base, pair[0]);
        let old = near as usize;
        let mut long = NONE;
        if pos + 8 <= x.len() && old < pos && pos - old <= WINDOW && word4(x, old) == seed {
            let h = hash8(word8(x, pos));
            long = absolute(self.base, self.long[h]);
            self.long[h] = (pos - self.base) as i16;
        }
        let best = self.scan(x, pos, seed, pair, depth, nice, cutoff);
        let result = self.finish(x, pos, seed, near, long, short, best);
        if result.dist != 0 && result.saving > cutoff { result } else { Match::default() }
    }

    #[inline(always)]
    fn search_at(&self, x: &[u8], pos: usize, depth: usize, nice: u16) -> Match {
        if pos + 4 > x.len() { return Match::default(); }
        let seed = word4(x, pos);
        let pair = self.head[hash4(seed)];
        let best = self.scan(x, pos, seed, pair, depth, nice, 0);
        let long = if pos + 8 <= x.len() {
            absolute(self.base, self.long[hash8(word8(x, pos))])
        } else { NONE };
        // The classic lookup does not exclude the first node from lookahead's
        // long probe: for identical length/distance it makes no difference.
        self.finish(x, pos, seed, NONE, long, self.short[hash3(seed & 0x00ff_ffff)], best)
    }

    #[inline(always)]
    fn skip_probe(&mut self, x: &[u8], pos: usize) -> Match {
        let seed = word4(x, pos);
        let (pair, _) = self.put(pos, seed);
        let old = absolute(self.base, pair[0]) as usize;
        if old < pos && pos - old <= WINDOW {
            probe_skip(x, pos, old, seed)
        } else { Match::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Matcher;

    #[test]
    fn chain_pairs_follow_original_positions_across_frames() {
        let mut x = Vec::new();
        let mut state = 0x1357_2468u32;
        while x.len() < WINDOW * 5 + 313 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let n = 5 + (state as usize % 260);
            let text = b"The quick brown fox checked the ledger and its allocation report.
";
            x.extend(text.iter().cycle().take(n).copied());
            x.extend_from_slice(&state.to_le_bytes());
        }
        let mut base = Matcher::new();
        let mut compact = CompactMatcher::new();
        base.reset();
        compact.reset();
        for pos in 0..x.len() - 4 {
            let a = base.search(&x, pos, 32, 32);
            let b = compact.search(&x, pos, 32, 32);
            if pos % WINDOW != 0 {
                assert_eq!((a.len, a.dist, a.saving), (b.len, b.dist, b.saving), "pos {pos}");
            }
            if b.len >= 3 {
                let d = b.dist as usize;
                let n = b.len as usize;
                assert_eq!(&x[pos..pos+n], &x[pos-d..pos-d+n]);
            }
        }
    }
}
