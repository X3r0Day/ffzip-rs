//! Experimental text-route static 32KiB hash postings matcher.
//!
//! Each independently buffered input chunk can be indexed tile-by-tile.
//! Stable ascending position postings are enumerated in descending active
//! insertion order, exactly as a conventional newest-to-oldest hash chain.
//! The current and previous tiles only are retained. Indexing all possible
//! seeds does NOT make them visible: explicit activation mirrors the old
//! parser's insertions, including periodic and depth-shadowed skip behavior.
//! No external compressor backend or alternate DEFLATE representation.
use super::chain::{Table, Match, hash4, word4, match_length};

const WINDOW: usize = 1 << 15;
const MASK: usize = WINDOW - 1;
const HASH_SIZE: usize = 1 << 16;

struct Tile {
    base: usize,
    count: usize,
    valid: bool,
    offsets: Table<u16>,
    postings: Table<u16>,
    rank: Table<u16>,
    active: Table<u64>,
    // Every local position below dense_prefix has been inserted.
    dense_prefix: usize,
}
impl Tile {
    fn new() -> Self {
        Self {
            base: 0,
            count: 0,
            valid: false,
            offsets: Table::new(vec![0; HASH_SIZE + 2]),
            postings: Table::new(vec![0; WINDOW]),
            rank: Table::new(vec![0; WINDOW]),
            active: Table::new(vec![0; WINDOW / 64]),
            dense_prefix: 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn build(&mut self, x: &[u8], base: usize) {
        self.base = base;
        self.count = (base + WINDOW).min(x.len().saturating_sub(3)).saturating_sub(base);
        self.valid = true;
        self.dense_prefix = 0;
        self.active.fill(0);
        self.offsets.fill(0);

        // Store hash keys in rank temporarily, so the scatter pass does
        // not rehash or reload input. Each bucket count and all cumulative
        // offsets fit u16 (a tile has at most 32768 positions).
        for local in 0..self.count {
            let h = hash4(word4(x, base + local));
            self.rank[local] = h as u16;
            self.offsets[h + 1] += 1;
        }
        let mut prefix = 0u16;
        for slot in &mut (&mut *self.offsets)[1..] {
            prefix += *slot;
            *slot = prefix;
        }
        // Fill each bucket from its end, processing positions backwards.
        // Postings are stable and ascending; use the offsets as cursors,
        // then keep the resulting shifted starts in [1..=HASH_SIZE]. The
        // extra terminal slot holds count. No extra cursor array, memmove,
        // comparison sort or temporary positions.
        for local in (0..self.count).rev() {
            let h = self.rank[local] as usize;
            let r = self.offsets[h + 1] - 1;
            self.offsets[h + 1] = r;
            self.postings[r as usize] = local as u16;
            self.rank[local] = r;
        }
        debug_assert_eq!(self.offsets[HASH_SIZE+1] as usize,self.count);
    }

    #[inline(always)]
    fn activate(&mut self, pos: usize) {
        let i = pos - self.base;
        debug_assert!(i < self.count);
        self.active[i >> 6] |= 1u64 << (i & 63);
        if i == self.dense_prefix { self.dense_prefix += 1; }
    }

    // Equivalent to a sequence of ordered put4() calls, without any hash
    // writes. The parser's ranges are monotonic, never duplicate an indexed
    // position, and may have deliberate holes. Keep those holes invisible.
    #[inline]
    fn activate_range(&mut self, from: usize, to: usize) {
        let lo = from - self.base;
        let hi = to - self.base;
        debug_assert!(lo < hi && hi <= self.count);
        let a = lo >> 6;
        let b = (hi - 1) >> 6;
        let first = u64::MAX << (lo & 63);
        let last = u64::MAX >> (63 - ((hi - 1) & 63));
        if a == b {
            self.active[a] |= first & last;
        } else {
            self.active[a] |= first;
            (&mut *self.active)[a + 1..b].fill(u64::MAX);
            self.active[b] |= last;
        }
        if lo <= self.dense_prefix && self.dense_prefix < hi {
            self.dense_prefix = hi;
        }
    }

    #[inline(always)]
    fn is_active(&self, i: usize) -> bool {
        (self.active[i >> 6] >> (i & 63)) & 1 != 0
    }

    #[inline(always)]
    fn scan<const DENSE: bool>(&self, x: &[u8], start: usize, end: usize, s: &mut Search) -> bool {
        // Read consecutive u16 positions, no dependent ring-link loads.
        // Active check can be compiled away for a fully inserted prefix.
        for &local in (&*self.postings)[start..end].iter().rev() {
            if s.walked == s.depth { break; }
            let i = local as usize;
            let old = self.base + i;
            if old < s.lower { break; }
            if !DENSE && !self.is_active(i) { continue; }
            debug_assert!(old < s.pos && s.pos - old <= WINDOW);
            if word4(x, old + s.need - 4) == s.tail
                && (s.need == 4 || word4(x, old) == s.seed)
            {
                let n = match_length(x, s.pos, old, s.max);
                if n >= s.need {
                    // Text-only route has no 3-byte short-cache result:
                    // nearest-first ties and length-first ranking are
                    // exactly the original non-SHORT SimpleParser rules.
                    s.best = Match { len: n as u16, dist: (s.pos-old) as u16, saving: 0 };
                    if n >= s.nice || n == s.max { return true; }
                    s.need = n + 1;
                    s.tail = word4(x, s.pos + s.need - 4);
                }
            }
            s.walked += 1;
        }
        false
    }
}

struct Search {
    pos: usize,
    lower: usize,
    seed: u32,
    max: usize,
    need: usize,
    tail: u32,
    walked: usize,
    depth: usize,
    nice: usize,
    best: Match,
}

pub(super) struct TextPostings {
    current: Tile,
    previous: Tile,
}
impl TextPostings {
    pub(super) fn new() -> Self {
        Self { current: Tile::new(), previous: Tile::new() }
    }

    pub(super) fn reset(&mut self) {
        self.current.valid = false;
        self.previous.valid = false;
    }

    #[cold]
    #[inline(never)]
    fn advance_slow(&mut self, x: &[u8], base: usize) {
        if self.current.valid {
            debug_assert!(base > self.current.base);
            if base - self.current.base == WINDOW {
                std::mem::swap(&mut self.current, &mut self.previous);
            } else {
                // Original SimpleParser discards all history after a
                // jump across multiple frames. No skipped tile appears
                // in the active history simply because it was indexed.
                self.previous.valid = false;
            }
        } else {
            self.previous.valid = false;
        }
        self.current.build(x, base);
    }

    #[inline(always)]
    fn advance(&mut self, x: &[u8], pos: usize) {
        let base = pos & !MASK;
        if !self.current.valid || base != self.current.base {
            self.advance_slow(x, base);
        }
    }

    #[inline]
    pub(super) fn index_range(&mut self, from: usize, to: usize, x: &[u8]) {
        let limit = to.min(x.len().saturating_sub(3));
        let mut p = from;
        while p < limit {
            self.advance(x, p);
            let end = limit.min(self.current.base + WINDOW);
            self.current.activate_range(p, end);
            p = end;
        }
    }

    #[inline(always)]
    pub(super) fn find(&mut self, x: &[u8], pos: usize, minimum: usize,
        depth: usize, nice: usize, look_min: usize) -> Match
    {
        self.advance(x, pos);
        let rel = pos - self.current.base;
        self.current.activate(pos);
        let max = (x.len() - pos).min(258);
        let need = minimum.max(4).max(look_min);
        if need > max { return Match::default(); }
        let seed = word4(x,pos);
        let h = hash4(seed);
        let exact_oldest = rel == 0 && pos >= WINDOW;
        let mut s = Search {
            pos,
            // The original i16 DEAD sentinel excludes the exact oldest at
            // rel==0 from ordinary chain traversal; preserve its *separate*
            // recovery probe, including when it was not actively inserted.
            lower: pos.saturating_sub(WINDOW) + usize::from(exact_oldest),
            seed, max, need, tail:word4(x,pos + need - 4),
            walked:0, depth, nice, best:Match::default(),
        };

        let start = self.current.offsets[h+1] as usize;
        let end = self.current.rank[rel] as usize;
        debug_assert!(start <= end && end < self.current.offsets[h+2] as usize);
        let done = if self.current.dense_prefix >= rel {
            self.current.scan::<true>(x,start,end,&mut s)
        } else {
            self.current.scan::<false>(x,start,end,&mut s)
        };
        if done { return s.best; }

        if s.walked < s.depth && self.previous.valid {
            debug_assert_eq!(self.previous.base + WINDOW,self.current.base);
            let start = self.previous.offsets[h+1] as usize;
            let end = self.previous.offsets[h+2] as usize;
            let done = if self.previous.dense_prefix == self.previous.count {
                self.previous.scan::<true>(x,start,end,&mut s)
            } else {
                self.previous.scan::<false>(x,start,end,&mut s)
            };
            if done { return s.best; }
        }

        if exact_oldest && s.walked < depth && (s.best.len as usize) < nice {
            let old = pos - WINDOW;
            if word4(x, old + s.need - 4) == s.tail
                && (s.need == 4 || word4(x, old) == seed)
            {
                let n = match_length(x,pos,old,max);
                if n >= s.need {
                    s.best = Match { len:n as u16, dist:WINDOW as u16, saving:0 };
                }
            }
        }
        s.best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pseudo(n: usize) -> Vec<u8> {
        let mut s=0x123ab41du32;
        (0..n).map(|_| {s^=s<<13; s^=s>>17; s^=s<<5; s as u8}).collect()
    }

    #[test]
    fn postings_stable_bucket_offsets_and_rank() {
        let mut x=b"ABCD: repetitive seed;\n".repeat(1900);
        x.extend_from_slice(&pseudo(11000));
        let mut tile=Tile::new();
        for base in [0,WINDOW] {
            tile.build(&x,base);
            let count=tile.count;
            let mut seen=0usize;
            assert_eq!(tile.offsets[1],0);
            assert_eq!(tile.offsets[HASH_SIZE+1] as usize,count);
            for h in 0..HASH_SIZE {
                let a=tile.offsets[h+1] as usize;
                let b=tile.offsets[h+2] as usize;
                assert!(a<=b && b<=count);
                let mut prev=None;
                for rank in a..b {
                    let pos=tile.postings[rank] as usize;
                    assert!(pos<count);
                    assert!(prev.is_none_or(|p|p<pos));
                    assert_eq!(hash4(word4(&x,base+pos)),h);
                    assert_eq!(tile.rank[pos] as usize,rank);
                    prev=Some(pos);
                    seen+=1;
                }
            }
            assert_eq!(seen,count);
            assert!(tile.active.iter().all(|&a|a==0));
        }
    }

    #[test]
    fn active_bit_ranges_do_not_index_gaps() {
        let x=pseudo(WINDOW+3);
        let mut tile=Tile::new();
        tile.build(&x,0);
        let mut check=vec![false;WINDOW];
        for (lo,hi) in [(0,1),(1,63),(63,64),(64,65),(67,131),
            (193,255),(255,257),(1000,8129),(WINDOW-65,WINDOW)] {
            if hi-lo==1 {tile.activate(lo);} else {tile.activate_range(lo,hi);}
            check[lo..hi].fill(true);
        }
        for (i,&expected) in check.iter().enumerate() {
            assert_eq!(tile.is_active(i),expected,"activation at {i}");
        }
        assert_eq!(tile.dense_prefix,65);
        // Same buffers may be recycled for a later tile/chunk.
        tile.build(&x,0);
        assert_eq!(tile.dense_prefix,0);
        assert!(tile.active.iter().all(|&a|a==0));
    }
}
