//! Experimental compact single-chain LZ77 parser. No external codec backend.
//!
//! Architectural inspiration: Sirocco 0.4.3 (MIT/Apache-2.0), whose chain
//! parser in turn credits libdeflate. The implementation below is independent
//! ffzip code: our token representation, hashes, match extender, exact
//! fixed-code savings, periodic/store strategies and postparse/Huffman remain.
use super::chain::{Table, Match, word4, word8, hash3, hash4, match_length};
use super::postings::TextPostings;
use super::super::deflate::StoredRange;
use super::super::strategies::{
    MATCH_TAG, MIN_STORE_RUN, PERIOD_PROBE_INTERVAL,
    periodic_detect, periodic_emit, stored_detect,
};

const WINDOW: usize = 1 << 15;
const MASK: usize = WINDOW - 1;
const DEAD: i16 = i16::MIN;

// Tunable initial comparison against Sirocco L9. These are not certified
// quality/speed settings. Half-depth single-lookahead avoids a second lazy.
const TEXT_DEPTH: usize = 48;
const TEXT_NICE: usize = 96;
const WIDE_DEPTH: usize = 32;
const WIDE_NICE: usize = 48;
const SHORT_LIMIT: usize = 8192;

#[derive(Clone, Copy)]
struct Hint {
    position: usize,
    seed: u32,
    hash: usize,
    head: i16,
}

impl Hint {
    const INVALID: Self = Self {
        position: usize::MAX,
        seed: 0,
        hash: 0,
        head: DEAD,
    };
}

pub(crate) struct SimpleParser {
    text_postings: Option<TextPostings>,
    head: Table<i16>,
    links: Table<i16>,
    short: Option<Table<i16>>,
    short_limit: usize,
    base: usize,
    hint: Hint,
}

impl SimpleParser {
    pub(crate) fn new() -> Self {
        Self {
            text_postings: None,
            // The text-only route need not allocate the unused chain.
            // Preserve the original wide route tables, created lazily.
            head: Table::new(Vec::new()),
            links: Table::new(Vec::new()),
            short: None,
            short_limit: SHORT_LIMIT,
            base: 0,
            hint: Hint::INVALID,
        }
    }

    fn reset<const SHORT: bool>(&mut self) {
        self.base = 0;
        self.hint = Hint::INVALID;
        if SHORT {
            if self.head.is_empty() {
                self.head = Table::new(vec![DEAD; 1 << 16]);
                self.links = Table::new(vec![DEAD; WINDOW]);
            } else {
                self.head.fill(DEAD);
            }
            // Links needn't be cleared: after a head reset, only newly inserted
            // positions are reachable. Rebase still uses saturation on every slot.
            self.short.get_or_insert_with(|| Table::new(vec![DEAD; 1 << 15])).fill(DEAD);
        } else {
            self.text_postings.get_or_insert_with(TextPostings::new).reset();
        }
    }

    #[inline(always)]
    fn advance<const SHORT: bool>(&mut self, pos: usize) {
        debug_assert!(pos >= self.base);
        if pos - self.base < WINDOW { return; }
        self.slide::<SHORT>(pos & !MASK);
    }

    #[cold]
    #[inline(never)]
    fn slide<const SHORT: bool>(&mut self, new_base: usize) {
        self.hint = Hint::INVALID;
        if new_base - self.base == WINDOW {
            // Unlike our earlier paired/insertion-frame chain, rebase the
            // link array too. All chain offsets now share one frame and the
            // inner walk needs neither per-hop frame recovery nor u32 unpack.
            subtract_window(&mut self.head);
            subtract_window(&mut self.links);
            if SHORT {
                subtract_window(self.short.as_mut().unwrap());
            }
        } else {
            self.head.fill(DEAD);
            if SHORT { self.short.as_mut().unwrap().fill(DEAD); }
        }
        self.base = new_base;
    }

    #[inline(always)]
    fn warm(&mut self, x: &[u8], pos: usize) {
        if pos + 4 <= x.len() && pos - self.base < WINDOW {
            let seed = word4(x, pos);
            let hash = hash4(seed);
            self.hint = Hint { position: pos, seed, hash, head: self.head[hash] };
        } else {
            self.hint = Hint::INVALID;
        }
    }

    #[inline(always)]
    fn put4(&mut self, pos: usize, hash: usize) {
        let prev = self.head[hash];
        self.links[pos & MASK] = prev;
        self.head[hash] = (pos - self.base) as i16;
    }

    #[inline(always)]
    fn put3(&mut self, pos: usize, seed: u32) {
        self.short.as_mut().unwrap()[hash3(seed & 0x00ff_ffff)] =
            (pos - self.base) as i16;
    }

    // Called only after a complete match (with known period/offset) or
    // when explicitly reindexing a periodic region. The short-cache cutoff
    // is independent from the long-chain reachability proof below.
    #[inline]
    fn index_range<const SHORT: bool>(&mut self, from: usize, to: usize, x: &[u8]) {
        if !SHORT {
            self.text_postings.as_mut().unwrap().index_range(from, to, x);
            return;
        }
        self.hint = Hint::INVALID;
        let limit = to.min(x.len().saturating_sub(3));
        let short_start = if SHORT { to.saturating_sub(self.short_limit) } else { usize::MAX };
        let mut p = from;
        while p < limit {
            self.advance::<SHORT>(p);
            let end = limit.min(self.base + WINDOW);
            // Compute multiple independent hash keys from one overlapping
            // source word; writes remain in order even on hash collisions.
            let bulk = end.min(short_start);
            while p + 4 <= bulk && p + 8 <= x.len() {
                let w = word8(x, p);
                let h = [
                    hash4(w as u32), hash4((w >> 8) as u32),
                    hash4((w >> 16) as u32), hash4((w >> 24) as u32),
                ];
                self.put4(p, h[0]);
                self.put4(p+1, h[1]);
                self.put4(p+2, h[2]);
                self.put4(p+3, h[3]);
                p += 4;
            }
            while p < end {
                let seed = word4(x, p);
                self.put4(p, hash4(seed));
                if SHORT && p >= short_start { self.put3(p, seed); }
                p += 1;
            }
        }
        if to >= self.base {
            self.warm(x, to);
        }
    }

    #[inline(always)]
    fn insert_match<const SHORT: bool>(&mut self, x: &[u8], from: usize, end: usize,
        distance: usize, depth: usize)
    {
        // Each internal four-byte seed repeats every distance bytes, except
        // the final three seeds which overlap the match end. Consequently
        // each skipped seed would have >=depth newer equal seeds ahead of it
        // after insertion. Any search bounded by depth cannot visit it. This
        // general reachability invariant is also described by Sirocco's
        // hc_skip_match. We use it with our own index_range implementation.
        let keep = depth.saturating_mul(distance).saturating_add(3);
        let start = if end.saturating_sub(from) > keep.saturating_add(32) {
            end - keep
        } else {
            from
        };
        self.index_range::<SHORT>(start, end, x);
    }

    #[inline(always)]
    fn find<const SHORT: bool>(&mut self, x: &[u8], pos: usize, minimum: usize,
        depth: usize, nice: usize, look_min: usize) -> Match
    {
        if !SHORT {
            return self.text_postings.as_mut().unwrap().find(x,pos,minimum,depth,nice,look_min);
        }
        self.advance::<SHORT>(pos);
        let rel = (pos - self.base) as i16;
        let (seed, hash, mut node) = if self.hint.position == pos {
            (self.hint.seed, self.hint.hash, self.hint.head)
        } else {
            let seed = word4(x, pos);
            let hash = hash4(seed);
            (seed, hash, self.head[hash])
        };
        self.links[pos & MASK] = node;
        self.head[hash] = rel;
        // Load the next position's head before starting the dependent chain.
        // If its hash equals this position's hash, we deliberately read the
        // newly inserted head, never the stale previous value.
        self.warm(x, pos + 1);

        let mut best = Match::default();
        if SHORT {
            let key = hash3(seed & 0x00ff_ffff);
            let old = self.short.as_ref().unwrap()[key];
            self.short.as_mut().unwrap()[key] = rel;
            if minimum <= 4 && look_min <= 3 && old != DEAD {
                let d = i32::from(rel) - i32::from(old);
                if d > 0 && d as usize <= self.short_limit && d as usize <= pos {
                    let d = d as usize;
                    if word4(x, pos-d) & 0x00ff_ffff == seed & 0x00ff_ffff {
                        best = Match { len: 3, dist: d as u16, saving: 0 };
                    }
                }
            }
        }

        let max = (x.len() - pos).min(258);
        // The nearest-to-farthest chain finds the longest candidate, with
        // the nearest offset breaking ties. In lazy mode, a candidate must
        // at least match the current length. No random distance-cost table
        // lookup nor per-candidate savings calculation is needed.
        let mut need = minimum.max(4).max(look_min);
        if need > max { return best; }
        let mut tail = word4(x, pos + need - 4);
        let mut walked = 0usize;

        while walked < depth {
            if node == DEAD { break; }
            let d = i32::from(rel) - i32::from(node);
            if d <= 0 || d as usize > WINDOW || d as usize > pos { break; }
            let d = d as usize;
            let old = pos-d;
            // The 4 bytes ending at the minimum competitive length are a
            // stronger early rejection than just the final byte. Checking
            // the initial word afterwards protects against hash collisions.
            if word4(x, old + need - 4) == tail && (need == 4 || word4(x, old) == seed) {
                let n = match_length(x, pos, old, max);
                if n >= need {
                    // A close 3-byte candidate is the one exception to
                    // length first: don't replace it with a very distant
                    // 4-byte reference just to gain one byte. A subsequent
                    // 4-byte chain node could only be farther away.
                    if best.len != 3 || n != 4
                        || offset_rank(d) - offset_rank(best.dist as usize) <= 4
                    {
                        best = Match { len: n as u16, dist: d as u16, saving: 0 };
                    }
                    if n >= nice || n == max { return best; }
                    need = n+1;
                    tail = word4(x, pos + need - 4);
                }
            }
            walked += 1;
            // The current ring slot has overwritten the exact-window node's
            // link. Older predecessors can't be within the current history.
            if d == WINDOW { break; }
            node = self.links[old & MASK];
        }

        // The signed sentinel aliases the exact oldest byte only when the
        // current position is the first of a 32 KiB frame. If our bound
        // still allows another probe, independently recover that candidate.
        if rel == 0 && pos >= WINDOW && walked < depth && (best.len as usize) < nice {
            let old = pos - WINDOW;
            if word4(x, old + need - 4) == tail && (need == 4 || word4(x,old) == seed) {
                let n = match_length(x,pos,old,max);
                if n >= need {
                    if best.len != 3 || n != 4
                        || offset_rank(WINDOW) - offset_rank(best.dist as usize) <= 4
                    {
                        best = Match { len:n as u16, dist:WINDOW as u16, saving:0 };
                    }
                }
            }
        }
        best
    }

    // None signals a known wholly high-entropy chunk: write stored blocks.
    // Some ranges are our ordinary ffzip raw-region markers in the u32 stream.
    pub(crate) fn parse(&mut self, x: &[u8], tokens: &mut Vec<u32>, wide: bool)
        -> Option<Vec<StoredRange>>
    {
        if wide { self.parse_mode::<true>(x,tokens) }
        else { self.parse_mode::<false>(x,tokens) }
    }

    fn parse_mode<const SHORT: bool>(&mut self, x: &[u8], tokens: &mut Vec<u32>)
        -> Option<Vec<StoredRange>>
    {
        self.reset::<SHORT>();
        tokens.clear();
        tokens.reserve(x.len()/4 + 16);
        let mut ranges = Vec::new();
        let depth = if SHORT { WIDE_DEPTH } else { TEXT_DEPTH };
        let nice = if SHORT { WIDE_NICE } else { TEXT_NICE };
        let mut pos = 0usize;
        let mut misses = 0usize;
        let mut any_match = false;
        let mut next_period = 0usize;
        let mut next_raw_probe = 0usize;
        let mut next_probe = 10_000usize;
        let mut profile = profile_raw(x,0);
        self.short_limit = profile.short_limit;
        if SHORT { self.warm(x,0); }
        while pos + 4 <= x.len() {
            if pos >= next_probe {
                // The raw alphabet includes bytes that become matches and
                // needn't be cheap literals. Re-estimate from the emitted
                // literal tail at expanding intervals, falling back to a
                // fresh raw sample when too few literals were observed.
                let coded_floor = ranges.last().map_or(0, |r: &StoredRange| r.token_end);
                profile = profile_literals(&tokens[coded_floor..])
                    .unwrap_or_else(|| profile_raw(x,pos));
                self.short_limit = profile.short_limit;
                next_probe = pos.saturating_mul(2).max(pos+10_000);
            }
            if pos >= next_period {
                if let Some((period,end)) = periodic_detect(x,pos) {
                    any_match |= periodic_emit(x,pos,period,end,258,tokens) != 0;
                    self.index_range::<SHORT>(pos.max(end.saturating_sub(WINDOW)),end,x);
                    misses = 0;
                    pos = end;
                    next_period = end;
                    continue;
                }
                next_period = pos + PERIOD_PROBE_INTERVAL;
            }

            let mut m = self.find::<SHORT>(x,pos,profile.minimum,depth,nice,0);
            if m.len >= 3 {
                let mut inserted = 0usize;
                while (m.len as usize) < nice && pos + 5 <= x.len() {
                    let next = self.find::<SHORT>(x,pos+1,profile.minimum,
                        (depth/2).max(1),nice,m.len as usize);
                    inserted = 1;
                    if prefer_lazy(m,next) {
                        tokens.push(x[pos] as u32);
                        pos += 1;
                        m = next;
                        inserted = 0;
                    } else { break; }
                }
                tokens.push(MATCH_TAG | ((m.len as u32)<<16) | m.dist as u32);
                let end = pos + m.len as usize;
                self.insert_match::<SHORT>(x,pos+1+inserted,end,m.dist as usize,depth);
                pos = end;
                any_match = true;
                misses = 0;
            } else {
                tokens.push(x[pos] as u32);
                pos += 1;
                misses += 1;
                if misses >= 64 && pos >= next_raw_probe {
                    let start = pos-misses;
                    if let Some(end) = stored_detect(x,start) {
                        // Avoid throwing away common exact repeated tiles
                        // merely because each local 256-byte window has high
                        // diversity. A witness only suppresses the raw path:
                        // it never authorizes an unverified match.
                        let repeat = if start==0 && !any_match {
                            repeat_witness(x,start,end)
                        } else { None };
                        if let Some(period) = repeat {
                            // Keep searching long enough for the witnessed tile's
                            // next occurrence, rather than retrying the raw detector
                            // 64 literals later before any repeat is reachable.
                            next_raw_probe = end.min(pos + period);
                        } else {
                            if end == x.len() && !any_match && start==0 {
                                return None;
                            }
                            for &b in &x[pos..end] { tokens.push(b as u32); }
                            if end-start >= MIN_STORE_RUN {
                                let token_end = tokens.len();
                                ranges.push(StoredRange { token_start:token_end-(end-start),
                                    token_end,start,end });
                            }
                            pos = end;
                            next_period = pos;
                        }
                    }
                    // Do not issue a detector call at every literal.
                    misses = 0;
                }
            }
        }
        for &b in &x[pos..] { tokens.push(b as u32); }
        Some(ranges)
    }
}

// A distance needs roughly one extra DEFLATE bit each time its order of
// magnitude doubles. Use that relative price only in the lazy decision,
// rather than scoring each chain candidate using an 8-bit literal assumption.
// This is the general length/distance lazy heuristic used by libdeflate and
// documented by Sirocco 0.4.3; this implementation uses our existing Match.
#[inline(always)]
fn offset_rank(distance: usize) -> i32 {
    debug_assert!(distance>0);
    distance.ilog2() as i32
}

#[inline(always)]
fn prefer_lazy(current: Match, next: Match) -> bool {
    if next.len < current.len || next.dist == 0 { return false; }
    let length_gain = i32::from(next.len) - i32::from(current.len);
    let cheaper_distance = offset_rank(current.dist as usize) - offset_rank(next.dist as usize);
    4*length_gain + cheaper_distance > 2
}

#[derive(Clone,Copy)]
struct Profile {
    minimum: usize,
    short_limit: usize,
}

#[inline]
fn profile_raw(x: &[u8], pos: usize) -> Profile {
    let mut counts = [0u16;256];
    let sample = &x[pos..x.len().min(pos+4096)];
    for &b in sample { counts[b as usize]+=1; }
    summarize(&counts,sample.len(),false)
}

#[inline]
fn profile_literals(tokens: &[u32]) -> Option<Profile> {
    let mut counts = [0u16;256];
    let mut total = 0usize;
    for &t in tokens.iter().rev().take(4096) {
        if t < 256 { counts[t as usize]+=1; total+=1; }
    }
    if total < 64 { None } else { Some(summarize(&counts,total,true)) }
}

#[inline]
fn summarize(counts: &[u16;256], total: usize, ignore_rare: bool) -> Profile {
    let rare = if ignore_rare { total >> 10 } else { 0 };
    let active = counts.iter().filter(|&&n| n as usize > rare).count().max(2);
    let bits = usize::BITS as usize - (active-1).leading_zeros() as usize;
    // Independent estimate rather than a copied threshold table: typical
    // short/far references cost about 22 bits, so increase the minimum
    // when the effective literal alphabet makes literals cheap.
    let minimum = 22usize.div_ceil(bits).clamp(4,9);

    // Wide-data-only optional 3-byte references get a distance budget from
    // the sampled literal entropy. A fixed length/distance code costs
    // about twelve bits before distance extras. Allow a one-bit cushion
    // for discretization and dynamic Huffman shorter codes, but never grow
    // the previous 8192-byte cap. This profile is cold (doubling intervals),
    // so the floating point logarithm pass isn't part of the hot chain.
    let total = total.max(1) as f32;
    let lt = total.log2();
    let entropy = counts.iter().filter(|&&n| n!=0).map(|&n| {
        let n=n as f32;
        n/total*(lt-n.log2())
    }).sum::<f32>();
    let extras = (3.0*(entropy+0.5) - 12.0).floor().max(0.0).min(11.0) as usize;
    let short_limit = (1usize << (extras+2)).min(SHORT_LIMIT);
    Profile { minimum,short_limit }
}

fn repeat_witness(x: &[u8], start: usize, end: usize) -> Option<usize> {
    [256usize,512,1024,2048,4096,8192,16384,32768].into_iter().find(|&d|
        end-start >= d+64 && x[start..start+64] == x[start+d..start+d+64])
}

#[inline(never)]
fn subtract_window(values: &mut [i16]) {
    #[cfg(target_arch="x86_64")]
    {
        use std::arch::x86_64::{__m128i,_mm_adds_epi16,_mm_loadu_si128,_mm_set1_epi16,_mm_storeu_si128};
        let mut chunks = values.chunks_exact_mut(8);
        unsafe {
            let delta = _mm_set1_epi16(i16::MIN);
            for block in &mut chunks {
                let p=block.as_mut_ptr().cast::<__m128i>();
                _mm_storeu_si128(p,_mm_adds_epi16(_mm_loadu_si128(p),delta));
            }
        }
        for v in chunks.into_remainder() { *v = v.saturating_add(i16::MIN); }
    }
    #[cfg(not(target_arch="x86_64"))]
    for v in values { *v = v.saturating_add(i16::MIN); }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(x: &[u8], wide: bool, require_match: bool) {
        let mut parser=SimpleParser::new();
        let mut tokens=Vec::new();
        let Some(ranges)=parser.parse(x,&mut tokens,wide) else {
            assert!(!require_match);
            return;
        };
        let mut out=Vec::new();
        let mut starts=Vec::new();
        for &t in &tokens {
            starts.push(out.len());
            if t & MATCH_TAG != 0 {
                let n=((t>>16)&511) as usize;
                let d=(t&65535) as usize;
                assert!((3..=258).contains(&n) && (1..=WINDOW).contains(&d) && d<=out.len());
                for _ in 0..n {
                    let v=out[out.len()-d];
                    out.push(v);
                }
            } else { out.push(t as u8); }
        }
        starts.push(out.len());
        assert_eq!(out,x);
        for r in ranges {
            assert_eq!(starts[r.token_start],r.start);
            assert_eq!(starts[r.token_end],r.end);
            assert!(tokens[r.token_start..r.token_end].iter().all(|t|*t<256));
        }
        if require_match { assert!(tokens.iter().any(|t|t&MATCH_TAG != 0)); }
    }

    #[test]
    fn literal_profile_and_lazy_distance_rules() {
        let compact=profile_raw(&b"ACGT".repeat(1024),0);
        assert!(compact.minimum>=8 && compact.short_limit<=64);
        let broad:Vec<_>=(0u8..=255).cycle().take(4096).collect();
        let broad=profile_raw(&broad,0);
        assert_eq!(broad.minimum,4);
        assert!(broad.short_limit>=1024);
        let m=|len,dist|Match{len,dist,saving:0};
        assert!(prefer_lazy(m(12,4096),m(12,128)));
        assert!(prefer_lazy(m(12,256),m(13,256)));
        assert!(!prefer_lazy(m(12,4096),m(11,1)));
        assert!(!prefer_lazy(m(12,256),m(12,256)));
    }

    #[test]
    fn simple_tokens_across_frames_and_raw_regions() {
        let mut seed=0xa5a5_1234u32;
        let noise:Vec<u8>=(0..WINDOW).map(|_|{
            seed^=seed<<13;
            seed^=seed>>17;
            seed^=seed<<5;
            (seed>>24) as u8
        }).collect();
        let mut tiles=noise.clone();
        tiles.extend_from_slice(&noise);
        tiles.extend_from_slice(&noise);
        for wide in [false,true] {
            check(&tiles,wide,true);
            let mut mixed=b"foo=123; bar=456;
".repeat(2200);
            mixed.extend_from_slice(&noise);
            mixed.extend(b"ABC".iter().cycle().take(77000).copied());
            mixed.extend(b"ordinary text / literal / match;
".repeat(1700));
            check(&mixed,wide,true);
        }
    }
}

#[cfg(test)]
mod exact_differential {
    use super::*;
    use super::super::simple_reference::SimpleParser as Reference;

    fn random(n: usize, mut seed: u32) -> Vec<u8> {
        (0..n).map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 24) as u8
        }).collect()
    }

    // Construct actual 4-byte hash collisions, not merely equal prefixes.
    // Multiplicative hash is a permutation before top-16-bit truncation.
    fn collide() -> Vec<u8> {
        let mul = 0x9e37_79b1u32;
        let mut inv = 1u32;
        for _ in 0..5 {
            inv = inv.wrapping_mul(2u32.wrapping_sub(inv.wrapping_mul(mul)));
        }
        assert_eq!(inv.wrapping_mul(mul), 1);
        let mut x = Vec::new();
        for i in 0..18000u32 {
            let key = ((0x601du32 << 16) | ((i*29) & 255)).wrapping_mul(inv);
            assert_eq!(hash4(key), 0x601d);
            x.extend_from_slice(&key.to_le_bytes());
            x.extend_from_slice(&(i%127).to_le_bytes());
            x.extend_from_slice(b"abc");
        }
        x
    }

    fn fixtures() -> Vec<Vec<u8>> {
        let tile = random(WINDOW, 0x79e9_21da);
        let mut tiles = tile.repeat(3);
        tiles.extend_from_slice(&tile[..177]);
        let mut windows = random(WINDOW*4 + 333, 0x18a7_6dd1);
        for (p,d,n) in [
            (WINDOW-1, WINDOW-1, 100),
            (2*WINDOW, WINDOW, 258),
            (3*WINDOW+1, WINDOW-1, 97),
            (4*WINDOW-7, 7, 258),
        ] {
            for i in 0..n {
                windows[p+i] = windows[p+i-d];
            }
        }
        let mut mixed = b"field=2192; word=common prefix; suffix=short;\n".repeat(2300);
        mixed.extend_from_slice(&random(75000,0x4f3b_24d9));
        mixed.extend(b"ABCD".iter().cycle().take(92011).copied());
        mixed.extend_from_slice(&random(4096,0xd3a7_157b).repeat(30));
        let dense = (0..190000u32).map(|i|((i.wrapping_mul(i.wrapping_add(17))) >> (i%5)) as u8).collect::<Vec<_>>();
        vec![vec![],vec![255],b"xyz".to_vec(),b"xyzz".to_vec(),
            b"abcabcabcabc".to_vec(),random(WINDOW+17,0x567ab21f),
            tiles,windows,mixed,dense,collide(),tile.repeat(32)]
    }

    fn reconstruct(x: &[u8], tokens: &[u32], ranges: &[StoredRange]) {
        let mut out = Vec::new();
        let mut starts = Vec::with_capacity(tokens.len()+1);
        for &t in tokens {
            starts.push(out.len());
            if t & MATCH_TAG != 0 {
                let n = ((t>>16)&511) as usize;
                let d = (t&65535) as usize;
                assert!((3..=258).contains(&n) && (1..=WINDOW).contains(&d) && d<=out.len());
                for _ in 0..n {
                    let b=out[out.len()-d];
                    out.push(b);
                }
            } else {
                assert!(t<256);
                out.push(t as u8);
            }
        }
        assert_eq!(out,x);
        starts.push(out.len());
        for r in ranges {
            assert_eq!(starts[r.token_start],r.start);
            assert_eq!(starts[r.token_end],r.end);
            assert!(tokens[r.token_start..r.token_end].iter().all(|t|*t<256));
        }
    }

    #[test]
    fn exact_tokens_reconstruction_and_raw_ranges() {
        let mut p = SimpleParser::new();
        let mut r = Reference::new();
        let (mut a,mut b) = (Vec::new(),Vec::new());
        // Reuse the parser across mode changes and chunk resets. The long
        // reference arrays deliberately retain stale ring entries on reset.
        for (i,x) in fixtures().iter().enumerate() {
            for wide in [false,true,false,true] {
                let ra=p.parse(x,&mut a,wide);
                let rb=r.parse(x,&mut b,wide);
                assert_eq!(a,b,"token mismatch fixture {i}, wide={wide}");
                match (ra,rb) {
                    (Some(ra),Some(rb)) => {
                        let tup=|v: &[StoredRange]|v.iter().map(|r|[r.token_start,r.token_end,r.start,r.end]).collect::<Vec<_>>();
                        assert_eq!(tup(&ra),tup(&rb));
                        reconstruct(x,&a,&ra);
                    }
                    (None,None) => {},
                    _ => panic!("raw mode decision mismatch fixture {i}, wide={wide}"),
                }
            }
        }
    }

    fn compare_queries<const SHORT: bool>(x:&[u8], sparse:bool) {
        let mut p=SimpleParser::new();
        let mut r=Reference::new();
        p.reset::<SHORT>();
        r.reset::<SHORT>();
        let mut pos=0usize;
        let mut i=0usize;
        let budgets=[0,1,2,3,5,15,16,17,31,32,47,48];
        let needs=[3,4,5,7,9,12,27,63,96,258,259];
        let nice=[4,16,32,48,96,258];
        let limits=[4,16,64,1024,8192];
        while pos+4<=x.len() {
            i+=1;
            // Exercise both sides of the short insertion cutoff, scalar
            // remnants, exact frame crossing, and occasional empty ranges.
            let sh=limits[i%limits.len()];
            p.short_limit=sh;
            r.short_limit=sh;
            if sparse && (i%7==0 || i%11==0) {
                let to=(pos+((i*31)%280)).min(x.len());
                p.index_range::<SHORT>(pos,to,x);
                r.index_range::<SHORT>(pos,to,x);
                if to!=pos {pos=to; continue;}
            }
            let depth=budgets[i%budgets.len()];
            let min=needs[(i/3)%needs.len()];
            let n=nice[(i/5)%nice.len()];
            let look=if i%5==0 {needs[(i/13)%needs.len()]} else {0};
            let a=p.find::<SHORT>(x,pos,min,depth,n,look);
            let b=r.find::<SHORT>(x,pos,min,depth,n,look);
            assert_eq!((a.len,a.dist,a.saving),(b.len,b.dist,b.saving),
                "SHORT={SHORT} sparse={sparse} pos={pos} depth={depth} min={min} nice={n} look={look}");
            if sparse && a.len>=3 && i%3==0 {
                let end=pos+a.len as usize;
                p.insert_match::<SHORT>(x,pos+1,end,a.dist as usize,depth);
                r.insert_match::<SHORT>(x,pos+1,end,a.dist as usize,depth);
                pos=end;
            } else {
                pos+=1;
            }
        }
    }

    fn oldest<const SHORT: bool>() {
        let tile=random(WINDOW,0x8d35_6c92);
        let x=tile.repeat(2);
        let mut p=SimpleParser::new();
        let mut r=Reference::new();
        p.reset::<SHORT>();
        r.reset::<SHORT>();
        p.index_range::<SHORT>(0,WINDOW,&x);
        r.index_range::<SHORT>(0,WINDOW,&x);
        // At this position, the true oldest i16 is DEAD: the
        // separate fallback must still recover the full-window match.
        let a=p.find::<SHORT>(&x,WINDOW,4,48,258,0);
        let b=r.find::<SHORT>(&x,WINDOW,4,48,258,0);
        assert_eq!((a.len,a.dist,a.saving),(b.len,b.dist,b.saving));
        assert_eq!((b.len,b.dist),(258,WINDOW as u16));
        // In the next positions exact-window references are no longer
        // DEAD, but must never follow their overwritten ring slot.
        for pos in WINDOW+1..WINDOW+200 {
            let a=p.find::<SHORT>(&x,pos,4,47,258,0);
            let b=r.find::<SHORT>(&x,pos,4,47,258,0);
            assert_eq!((a.len,a.dist,a.saving),(b.len,b.dist,b.saving));
            assert_eq!((b.len,b.dist),(258,WINDOW as u16));
        }
    }

    #[test]
    fn exact_window_sentinel_and_overwritten_link() {
        oldest::<false>();
        oldest::<true>();
    }

    #[test]
    fn exact_text_tile_multi_frame_jump_and_inactive_oldest_fallback() {
        let tile=random(WINDOW,0x33c1_751d);
        let x=tile.repeat(6);
        let mut p=SimpleParser::new();
        let mut r=Reference::new();
        p.reset::<false>();
        r.reset::<false>();
        p.index_range::<false>(0,WINDOW,&x);
        r.index_range::<false>(0,WINDOW,&x);
        // Deliberately skip two entire tiles. The legacy chain resets;
        // its special rel==0 oldest probe is unconditional on activation.
        // Static postings must NOT make the unindexed gap visible.
        let pos=3*WINDOW;
        let a=p.find::<false>(&x,pos,4,48,258,0);
        let b=r.find::<false>(&x,pos,4,48,258,0);
        assert_eq!((a.len,a.dist,a.saving),(b.len,b.dist,b.saving));
        assert_eq!((b.len,b.dist),(258,WINDOW as u16));
        for pos in 3*WINDOW+1..3*WINDOW+200 {
            let a=p.find::<false>(&x,pos,4,48,258,0);
            let b=r.find::<false>(&x,pos,4,48,258,0);
            assert_eq!((a.len,a.dist,a.saving),(b.len,b.dist,b.saving));
        }
        // Activate a sparse range that crosses the next frame; the
        // postings have source positions for all tiles but only activated
        // positions represent chain nodes.
        p.index_range::<false>(4*WINDOW-3,4*WINDOW+113,&x);
        r.index_range::<false>(4*WINDOW-3,4*WINDOW+113,&x);
        for pos in 4*WINDOW+113..4*WINDOW+400 {
            let a=p.find::<false>(&x,pos,4,47,258,0);
            let b=r.find::<false>(&x,pos,4,47,258,0);
            assert_eq!((a.len,a.dist,a.saving),(b.len,b.dist,b.saving));
        }
    }

    #[test]
    fn exact_chain_candidates_odd_budgets_collisions_and_frames() {
        let x=collide();
        let tile=random(WINDOW,0x24f3_9821);
        let repeated=tile.repeat(4);
        for data in [&x,&repeated] {
            compare_queries::<false>(data,false);
            compare_queries::<true>(data,false);
            compare_queries::<false>(data,true);
            compare_queries::<true>(data,true);
        }
    }
}
