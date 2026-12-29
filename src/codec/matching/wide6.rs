use super::chain::{Table, Match, hash3, hash4, hash8, word4, word8, probe3, probe_at};
use super::MatchFinder;
use super::super::deflate::format::match_saving;

const WINDOW: usize = 1 << 15;
const MASK: usize = WINDOW - 1;
const HASH_SIZE: usize = 1 << 16;
const HASH3_SIZE: usize = 1 << 15;
const DEAD: i16 = i16::MIN;
const NONE: u32 = u32::MAX;
const SIX: u64 = (1 << 48) - 1;
type Pair = [i16; 2];
const EMPTY: Pair = [DEAD; 2];

// A short four-byte anchor preserves immediate matches. The six-byte hash
// chain spends its search budget distinguishing actual longer prefixes
// rather than revisiting crowded four-byte chains on text.
pub(crate) struct Wide6Matcher {
    head6: Table<Pair>,
    links: Table<Pair>,
    near4: Table<i16>,
    short3: Table<Pair>,
    base: usize,
}

#[inline(always)]
fn absolute(base: usize, encoded: i16) -> u32 {
    if encoded == DEAD { NONE } else { (base as i32 + i32::from(encoded)) as u32 }
}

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

// The hot path loads one word for both hashes. For the final 4..7 bytes,
// avoid reading beyond the slice; only the first six are needed by the hash.
#[inline(always)]
fn prefix(x: &[u8], pos: usize) -> u64 {
    if pos + 8 <= x.len() {
        word8(x, pos)
    } else {
        let mut w = u64::from(word4(x, pos));
        if pos + 6 <= x.len() {
            let high = unsafe { x.as_ptr().add(pos + 4).cast::<u16>().read_unaligned().to_le() };
            w |= u64::from(high) << 32;
        }
        w
    }
}

impl Wide6Matcher {
    pub(crate) fn new() -> Self {
        Self {
            head6: Table::new(vec![EMPTY; HASH_SIZE]),
            links: Table::new(vec![EMPTY; WINDOW]),
            near4: Table::new(vec![DEAD; HASH_SIZE]),
            short3: Table::new(vec![EMPTY; HASH3_SIZE]),
            base: 0,
        }
    }

    fn clear_heads(&mut self) {
        self.head6.fill(EMPTY);
        self.near4.fill(DEAD);
        self.short3.fill(EMPTY);
    }

    #[inline(always)]
    fn advance(&mut self, pos: usize) {
        debug_assert!(pos >= self.base);
        if pos < self.base + WINDOW { return; }
        let base = pos & !MASK;
        if base - self.base == WINDOW {
            shift_frame(self.head6.as_flattened_mut());
            shift_frame(&mut self.near4);
            shift_frame(self.short3.as_flattened_mut());
        } else {
            self.clear_heads();
        }
        self.base = base;
        // Links retain the frame in which their owning node was inserted.
    }

    #[inline(always)]
    fn put_keys<const QUERY: bool>(&mut self, pos: usize, wide: u64, has6: bool)
        -> (u32, Pair, Pair)
    {
        let relative = (pos - self.base) as i16;
        let seed = wide as u32;
        let h4 = hash4(seed);
        let near = if QUERY { absolute(self.base, self.near4[h4]) } else { NONE };
        self.near4[h4] = relative;
        let pair = if has6 {
            let h6 = hash8(wide & SIX);
            let previous = self.head6[h6];
            self.links[pos & MASK] = previous;
            self.head6[h6] = [relative, previous[0]];
            previous
        } else { EMPTY };
        // As in the wide-prefix prototype, don't populate a random short
        // cache entry for every byte covered by an emitted match.
        let short = if QUERY {
            let h = hash3(seed & 0x00ff_ffff);
            let old = self.short3[h];
            self.short3[h] = [relative, old[0]];
            old
        } else { EMPTY };
        (near, pair, short)
    }

    #[inline(always)]
    fn find(&self, x: &[u8], pos: usize, wide: u64, near: u32, mut pair: Pair,
        short: Pair, depth: usize, nice: u16, cutoff: i32) -> Match
    {
        let max_len = (x.len() - pos).min(258);
        let need = if cutoff > 0 { ((cutoff + 12) / 8 + 1) as usize } else { 3 };
        if need > max_len { return Match::default(); }
        let mut best = if cutoff > 0 {
            Match { len: need.saturating_sub(1) as u16, dist: 0, saving: cutoff }
        } else { Match::default() };
        let first = near as usize;
        let limit = pos.saturating_sub(WINDOW);
        if first < pos && first >= limit {
            // This is the closest four-byte hash candidate, irrespective
            // of whether it also occupies the six-byte chain.
            let n = best.len as usize;
            if n < 4 || (n < max_len && x[pos+n] == x[first+n]) {
                probe_at(x,pos,first,wide as u32,&mut best);
            }
        }
        if max_len >= 6 && best.len < 258 && (best.len as usize) < max_len {
            let mut frame = self.base;
            let mut walked = 0;
            while walked < depth {
                let a = absolute(frame,pair[0]) as usize;
                if a < limit || a >= pos { break; }
                if a != first { probe_wide(x,pos,a,wide,max_len,&mut best); }
                walked += 1;
                if walked == depth || (best.dist != 0 && best.len >= nice.max(64))
                    || best.len as usize >= max_len { break; }

                let b = absolute(frame,pair[1]) as usize;
                if b < limit || b >= a { break; }
                if b != first { probe_wide(x,pos,b,wide,max_len,&mut best); }
                walked += 1;
                if (best.dist != 0 && best.len >= nice.max(64)) || best.len as usize >= max_len
                    || pos - b == WINDOW { break; }
                pair = self.links[b & MASK];
                frame = b & !MASK;
            }
        }
        if best.saving < 8 {
            let seed3 = wide as u32 & 0x00ff_ffff;
            if !probe3(x,pos,absolute(self.base,short[0]),seed3,&mut best) {
                probe3(x,pos,absolute(self.base,short[1]),seed3,&mut best);
            }
        }
        if best.dist != 0 && best.saving > cutoff { best } else { Match::default() }
    }

    #[inline(always)]
    fn search_cutoff(&mut self,x: &[u8],pos: usize,depth: usize,nice: u16,cutoff: i32) -> Match {
        self.advance(pos);
        let wide = prefix(x,pos);
        let (near,pair,short) = self.put_keys::<true>(pos,wide,pos+6<=x.len());
        self.find(x,pos,wide,near,pair,short,depth,nice,cutoff)
    }
}

#[inline(always)]
fn probe_wide(x: &[u8],pos:usize,old:usize,wide:u64,max_len:usize,best:&mut Match) {
    let n = best.len as usize;
    // The nearest four-byte candidate and all prior chain hits are no
    // farther away than any valid six-byte candidate that follows them.
    // Thus equal/shorter matches cannot improve the score.
    if n >= 6 && (n >= max_len || x[pos+n] != x[old+n]) { return; }
    let len = if max_len >= 8 {
        let diff = wide ^ word8(x,old);
        if diff & SIX != 0 { return; }
        if diff != 0 { (diff.trailing_zeros()/8) as usize }
        else { extend8(x,pos,old,max_len) }
    } else {
        if (wide ^ prefix(x,old)) & SIX != 0 { return; }
        let mut len=6;
        while len<max_len && x[pos+len]==x[old+len] { len+=1; }
        len
    };
    if len <= n { return; }
    let distance=pos-old;
    let saving=match_saving(len,distance);
    if saving>best.saving { *best=Match {len:len as u16,dist:distance as u16,saving}; }
}

#[inline(always)]
fn extend8(x:&[u8],pos:usize,old:usize,max_len:usize)->usize {
    let mut n=8;
    let ptr=x.as_ptr();
    unsafe {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{__m128i,_mm_cmpeq_epi8,_mm_loadu_si128,_mm_movemask_epi8};
            while n+16<=max_len {
                let a=_mm_loadu_si128(ptr.add(pos+n).cast::<__m128i>());
                let b=_mm_loadu_si128(ptr.add(old+n).cast::<__m128i>());
                let mask=_mm_movemask_epi8(_mm_cmpeq_epi8(a,b)) as u32;
                if mask!=0xffff { return n+mask.trailing_ones() as usize; }
                n+=16;
            }
        }
        while n+8<=max_len {
            let d=ptr.add(pos+n).cast::<u64>().read_unaligned().to_le()
                ^ ptr.add(old+n).cast::<u64>().read_unaligned().to_le();
            if d!=0 { return n+(d.trailing_zeros()/8) as usize; }
            n+=8;
        }
        while n<max_len && *ptr.add(pos+n)==*ptr.add(old+n) { n+=1; }
    }
    n
}

impl MatchFinder for Wide6Matcher {
    fn reset(&mut self) {
        self.clear_heads();
        self.base=0;
    }

    fn reindex(&mut self,x:&[u8],from:usize,to:usize) {
        self.insert_run(x,from.max(to.saturating_sub(WINDOW)),to);
    }

    #[inline(always)]
    fn insert(&mut self,x:&[u8],pos:usize) {
        self.advance(pos);
        self.put_keys::<false>(pos,prefix(x,pos),pos+6<=x.len());
    }

    #[inline(always)]
    fn insert_run(&mut self,x:&[u8],from:usize,to:usize) {
        // A single unaligned 8-byte word supplies three consecutive 6-byte
        // windows. Check frame advance only at the outside of each run.
        let limit=to.min(x.len().saturating_sub(3));
        let mut p=from;
        while p<limit {
            self.advance(p);
            let end=limit.min(self.base+WINDOW);
            while p+3<=end && p+8<=x.len() {
                let w=word8(x,p);
                self.put_keys::<false>(p,w,true);
                self.put_keys::<false>(p+1,w>>8,true);
                self.put_keys::<false>(p+2,w>>16,true);
                p+=3;
            }
            while p<end {
                self.put_keys::<false>(p,prefix(x,p),p+6<=x.len());
                p+=1;
            }
        }
    }

    #[inline(always)]
    fn search(&mut self,x:&[u8],pos:usize,depth:usize,nice:u16)->Match {
        self.search_cutoff(x,pos,depth,nice,0)
    }

    #[inline(always)]
    fn search_above(&mut self,x:&[u8],pos:usize,depth:usize,nice:u16,cutoff:i32)->Match {
        // The lazy search still inserts the position. The known saving
        // rules out short candidates before performing their extension.
        self.search_cutoff(x,pos,depth,nice,cutoff)
    }

    #[inline(always)]
    fn search_at(&self,x:&[u8],pos:usize,depth:usize,nice:u16)->Match {
        if pos+4>x.len() { return Match::default(); }
        let wide=prefix(x,pos);
        let seed=wide as u32;
        let near=absolute(self.base,self.near4[hash4(seed)]);
        let pair=if pos+6<=x.len() {self.head6[hash8(wide&SIX)]} else {EMPTY};
        self.find(x,pos,wide,near,pair,self.short3[hash3(seed&0x00ff_ffff)],depth,nice,0)
    }

    #[inline(always)]
    fn skip_probe(&mut self,x:&[u8],pos:usize)->Match {
        self.search_cutoff(x,pos,1,32,0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide6_anchors_and_pairs_match_exactly_across_frames() {
        let mut x=Vec::new();
        let mut state=0x12345678u32;
        while x.len()<WINDOW*5+512 {
            state^=state<<13; state^=state>>17; state^=state<<5;
            let row=format!("record id={state:08x} alpha={} beta=common phrase repeated entry
",state%39);
            x.extend_from_slice(row.as_bytes());
        }
        let mut m=Wide6Matcher::new();
        m.reset();
        let mut pos=0;
        while pos+4<=x.len() {
            let hit=m.search(&x,pos,64,96);
            if hit.len>=3 {
                let d=hit.dist as usize;
                let n=hit.len as usize;
                assert_eq!(&x[pos..pos+n],&x[pos-d..pos-d+n]);
                m.insert_run(&x,pos+1,pos+n);
                pos+=n;
            } else {pos+=1;}
        }
    }
}
