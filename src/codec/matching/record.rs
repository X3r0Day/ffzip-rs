//! Experimental fixed-record matcher, entirely custom ffzip LZ77.
//!
//! A cold content probe learns up to two adjacent repeated record widths.
//! Exact stride probes (no dictionary lookup) precede a compact six-byte
//! chain. Stride hints never authorize output without byte verification.
use super::chain::{Table, Match, hash3, hash4, hash8, word4, word8, match_length, probe3};
use super::MatchFinder;
use super::super::deflate::format::match_saving;

const WINDOW: usize = 1 << 15;
const MASK: usize = WINDOW - 1;
const DEAD: i16 = i16::MIN;
const SIX: u64 = (1 << 48) - 1;
const SAMPLE: usize = 4096;
const MAX_STRIDE: usize = 512;

#[derive(Clone, Copy, Debug)]
pub(crate) struct RecordLayout {
    strides: [usize; 2], // zero means no second hint
}

// Called only for existing low-alphabet Wide6 chunks >=128KB. Evidence is
// weighted by adjacent equal-width complete records, not names/extensions.
// A second check demands actual eight-byte repeats at the learned distances.
pub(crate) fn record_layout(x: &[u8]) -> Option<RecordLayout> {
    if x.len() < 128 * 1024 { return None; }
    let mut mass = [0u32; MAX_STRIDE + 1];
    for q in 0..4 {
        let off = q * (x.len() - SAMPLE) / 3;
        let sample = &x[off..off + SAMPLE];
        let mut prev_end = None;
        let mut previous_width = 0usize;
        for (i, &b) in sample.iter().enumerate() {
            if b != b'\n' { continue; }
            let end = i + 1;
            if let Some(start) = prev_end {
                let width = end - start;
                if width == previous_width && (8..=MAX_STRIDE).contains(&width) {
                    mass[width] += width as u32;
                }
                previous_width = width;
            }
            prev_end = Some(end);
        }
    }
    let mut strides = [0usize; 2];
    for d in 8..=MAX_STRIDE {
        if mass[d] > mass[strides[0]] {
            strides[1] = strides[0];
            strides[0] = d;
        } else if mass[d] > mass[strides[1]] {
            strides[1] = d;
        }
    }
    if strides[0] == 0
        || (mass[strides[0]] + mass[strides[1]]) as usize * 2 < 4 * SAMPLE {
        return None;
    }
    let mut hits = [0usize; 2];
    let mut union = 0usize;
    let mut samples = 0usize;
    for q in 0..4 {
        let off = q * (x.len() - SAMPLE) / 3;
        let sample = &x[off..off + SAMPLE];
        for p in (MAX_STRIDE..SAMPLE - 7).step_by(13) {
            let w = word8(sample, p);
            let mut any = false;
            for (i, &d) in strides.iter().enumerate() {
                if d != 0 && word8(sample, p - d) == w {
                    hits[i] += 1;
                    any = true;
                }
            }
            union += usize::from(any);
            samples += 1;
        }
    }
    if union * 10 < samples * 3 { return None; }
    if hits[1] > hits[0] { hits.swap(0, 1); strides.swap(0, 1); }
    if hits[1] * 20 < samples { strides[1] = 0; }
    Some(RecordLayout { strides })
}

// 384 KiB total history versus 640 KiB old paired Wide6. Links share
// the *current* signed frame; rebase them with heads to avoid per-hop
// insertion-frame recovery. No extra table for the two stride hints.
pub(crate) struct RecordMatcher<const SPARSE: bool> {
    head6: Table<i16>,
    links: Table<i16>,
    near4: Table<i16>,
    short3: Table<i16>,
    base: usize,
    layout: RecordLayout,
}

impl<const SPARSE: bool> RecordMatcher<SPARSE> {
    pub(crate) fn new() -> Self {
        Self {
            head6: Table::new(vec![DEAD; 1 << 16]),
            links: Table::new(vec![DEAD; WINDOW]),
            near4: Table::new(vec![DEAD; 1 << 16]),
            short3: Table::new(vec![DEAD; 1 << 15]),
            base: 0,
            layout: RecordLayout { strides: [0, 0] },
        }
    }

    pub(crate) fn set_layout(&mut self, layout: RecordLayout) { self.layout = layout; }

    #[inline(always)]
    fn is_stride(&self, d: usize) -> bool {
        d != 0 && (d == self.layout.strides[0] || d == self.layout.strides[1])
    }

    fn clear_heads(&mut self) {
        self.head6.fill(DEAD);
        self.near4.fill(DEAD);
        self.short3.fill(DEAD);
    }

    #[inline(always)]
    fn advance(&mut self, pos: usize) {
        debug_assert!(pos >= self.base);
        if pos - self.base >= WINDOW { self.slide(pos & !MASK); }
    }

    #[cold]
    #[inline(never)]
    fn slide(&mut self, base: usize) {
        if base - self.base == WINDOW {
            shift_frame(&mut self.head6);
            shift_frame(&mut self.links);
            shift_frame(&mut self.near4);
            shift_frame(&mut self.short3);
        } else {
            self.clear_heads();
        }
        self.base = base;
    }

    #[inline(always)]
    fn put6(&mut self, pos: usize, wide: u64) -> i16 {
        let h = hash8(wide & SIX);
        let previous = self.head6[h];
        self.links[pos & MASK] = previous;
        self.head6[h] = (pos - self.base) as i16;
        previous
    }

    // Dense long anchors. Conservative mode also preserves all near4
    // interior keys. Aggressive mode writes near4 at actual queries and
    // last six starts; record offsets cover many close interior matches
    // independently. This is a quality heuristic, not exact equivalence.
    fn index_dense(&mut self, x: &[u8], from: usize, to: usize, near_all: bool) {
        let limit = to.min(x.len().saturating_sub(3));
        let near_start = if near_all || !SPARSE { from } else { to.saturating_sub(6) };
        let mut p = from;
        while p < limit {
            self.advance(p);
            let end = limit.min(self.base + WINDOW);
            let bulk = end.min(near_start);
            while p + 3 <= bulk && p + 8 <= x.len() {
                let w = word8(x, p);
                self.put6(p, w);
                self.put6(p + 1, w >> 8);
                self.put6(p + 2, w >> 16);
                p += 3;
            }
            // Once the near cache is to be populated, use the same loaded
            // word for three consecutive six-byte and four-byte hashes.
            while p >= near_start && p + 3 <= end && p + 8 <= x.len() {
                let w = word8(x, p);
                self.put6(p, w);
                self.put6(p + 1, w >> 8);
                self.put6(p + 2, w >> 16);
                self.near4[hash4(w as u32)] = (p - self.base) as i16;
                self.near4[hash4((w >> 8) as u32)] = (p + 1 - self.base) as i16;
                self.near4[hash4((w >> 16) as u32)] = (p + 2 - self.base) as i16;
                p += 3;
            }
            while p < end {
                if p + 6 <= x.len() { self.put6(p, prefix6(x, p)); }
                if p >= near_start {
                    self.near4[hash4(word4(x, p))] = (p - self.base) as i16;
                }
                p += 1;
            }
        }
    }

    // Only a verified *emitted* stride match may be sparsely indexed.
    // Repeated rows already contain the same interior anchor strings.
    // Refresh one of four phases per repeat, retain boundary seeds densely.
    // Every heuristic still verifies candidate bytes, so quality may vary
    // but never the validity of emitted DEFLATE.
    #[inline]
    fn index_stride(&mut self, x: &[u8], from: usize, to: usize, stride: usize) {
        let tail = to.saturating_sub(6).max(from);
        let mut p = from + ((from / stride) & 3);
        while p < tail && p + 6 <= x.len() {
            self.advance(p);
            self.put6(p, prefix6(x, p));
            p += 4;
        }
        self.index_dense(x, tail, to, false);
    }

    // Convert a retained anchor node to a mapped original source distance.
    // Current pos may be inserted already, so anchor distance zero is legal
    // only for a positive offset. Verify every source remains inside window.
    #[inline(always)]
    fn distance(&self, pos: usize, node: i16, shift: usize) -> Option<usize> {
        if node == DEAD { return None; }
        let delta = (pos - self.base) as i32 - i32::from(node);
        let distance = delta + shift as i32;
        if delta < 0 || distance <= 0 { return None; }
        let d = distance as usize;
        (d <= WINDOW && d <= pos).then_some(d)
    }

    #[inline(always)]
    fn probe_distance(&self, x: &[u8], pos: usize, d: usize, seed: u32,
        max: usize, best: &mut Match)
    {
        if d == 0 || d > pos || d > WINDOW { return; }
        let need = needed(best.saving);
        if need > max { return; }
        let tail = if need == 4 { seed } else { word4(x, pos + need - 4) };
        probe(x, pos, pos - d, seed, need, tail, max, best);
    }

    // Search a chain of anchors. The mapped source can be nearer than a
    // stride hit, so this is savings-aware, not longer-only filtering.
    // Use the existing anchor ring (NOT the mapped source's ring).
    #[inline(always)]
    fn scan(&self, x: &[u8], pos: usize, seed: u32, mut node: i16,
        shift: usize, budget: usize, nice: usize, max: usize, best: &mut Match) -> i16
    {
        let mut need = needed(best.saving);
        if need > max { return DEAD; }
        let mut tail = word4(x, pos + need - 4);
        for _ in 0..budget {
            let Some(d) = self.distance(pos, node, shift) else { return DEAD; };
            let old = pos - d;
            if probe(x, pos, old, seed, need, tail, max, best) {
                if best.len as usize >= nice || best.len as usize == max { return DEAD; }
                need = needed(best.saving);
                if need > max { return DEAD; }
                tail = word4(x, pos + need - 4);
            }
            let anchor_dist = d - shift;
            if anchor_dist == WINDOW { return DEAD; }
            node = self.links[(pos - anchor_dist) & MASK];
        }
        node
    }

    #[inline(always)]
    fn find(&self, x: &[u8], pos: usize, seed: u32, head: i16, near: i16,
        short: i16, depth: usize, nice: u16, cutoff: i32) -> Match
    {
        let max = (x.len() - pos).min(258);
        let mut best = Match { saving: cutoff, ..Match::default() };
        if needed(cutoff) > max { return Match::default(); }
        // Two learned distances cost no hash-table touch. Exact tail/prefix
        // rejection and full match extension are shared with chain probes.
        for d in self.layout.strides {
            self.probe_distance(x, pos, d, seed, max, &mut best);
        }
        if let Some(d) = self.distance(pos, near, 0) {
            if !self.is_stride(d) { self.probe_distance(x,pos,d,seed,max,&mut best); }
        }

        let nice = usize::from(nice);
        let strong = best.len >= 16 && self.is_stride(best.dist as usize);
        // Spend candidate budget where prediction failed. A shallow prefix
        // then suffix intersection recovers non-stride values/other rows.
        let budget = depth.min(if strong { 4 } else if cutoff > 0 { 8 } else { 16 });
        if max >= 6 && (best.len as usize) < nice && (best.len as usize) < max {
            let first_budget = budget.min(2);
            let next = self.scan(x, pos, seed, head, 0, first_budget, nice, max, &mut best);
            let remain = budget - first_budget;
            let need = needed(best.saving).max(6);
            if remain != 0 && need <= max && (best.len as usize) < nice && (best.len as usize) < max {
                // A q-byte prefix match must contain its final 6-byte
                // anchor. For sparse indexing prefer an opposite-parity
                // offset where available; this is not complete coverage.
                let mut shift = need - 6;
                if SPARSE && shift >= 2 && shift & 1 == 0 { shift -= 1; }
                let mut selected = (next, 0usize);
                if shift != 0 {
                    let suffix = self.head6[hash8(prefix6(x,pos+shift) & SIX)];
                    if let Some(d) = self.distance(pos, suffix, shift) {
                        let next_d = self.distance(pos, next, 0);
                        if next_d.is_none_or(|n| d >= n + 8) {
                            selected = (suffix, shift);
                        }
                    }
                }
                self.scan(x,pos,seed,selected.0,selected.1,remain,nice,max,&mut best);
            }
        }
        if best.saving < 8 {
            if let Some(d) = self.distance(pos, short, 0) {
                probe3(x,pos,(pos-d) as u32,seed & 0x00ff_ffff,&mut best);
            }
        }
        if best.dist != 0 && best.saving > cutoff { best } else { Match::default() }
    }

    #[inline(always)]
    fn search_cutoff(&mut self, x: &[u8], pos: usize, depth: usize, nice: u16, cutoff: i32) -> Match {
        self.advance(pos);
        let relative = (pos - self.base) as i16;
        let seed = word4(x,pos);
        let k4 = hash4(seed);
        let near = self.near4[k4];
        self.near4[k4] = relative;
        let k3 = hash3(seed & 0x00ff_ffff);
        let short = self.short3[k3];
        self.short3[k3] = relative;
        let head = if pos + 6 <= x.len() { self.put6(pos,prefix6(x,pos)) } else { DEAD };
        self.find(x,pos,seed,head,near,short,depth,nice,cutoff)
    }
}

impl<const SPARSE: bool> MatchFinder for RecordMatcher<SPARSE> {
    fn reset(&mut self) { self.clear_heads(); self.base = 0; }

    fn reindex(&mut self,x:&[u8],from:usize,to:usize) {
        // Periodic regions bypass normal match callbacks. Reindex densely.
        self.index_dense(x,from.max(to.saturating_sub(WINDOW)),to,true);
    }

    #[inline(always)]
    fn insert(&mut self,x:&[u8],pos:usize) {
        self.advance(pos);
        self.near4[hash4(word4(x,pos))] = (pos-self.base) as i16;
        if pos+6<=x.len() { self.put6(pos,prefix6(x,pos)); }
    }

    #[inline(always)]
    fn insert_run(&mut self,x:&[u8],from:usize,to:usize) {
        self.index_dense(x,from,to,false);
    }

    #[inline(always)]
    fn insert_match(&mut self,x:&[u8],from:usize,to:usize,distance:usize) {
        if SPARSE && to.saturating_sub(from) >= 24 && self.is_stride(distance) {
            self.index_stride(x,from,to,distance);
        } else {
            self.index_dense(x,from,to,false);
        }
    }

    #[inline(always)]
    fn second_lazy(&self, best: Match) -> bool {
        // Strong close stride matches are cheap; the extra speculative
        // two-literal insertion/search is often unnecessary. Only the
        // aggressive variant changes this generic parser decision.
        !SPARSE || best.len < 16 || !self.is_stride(best.dist as usize)
    }

    #[inline(always)]
    fn search(&mut self,x:&[u8],pos:usize,depth:usize,nice:u16)->Match {
        self.search_cutoff(x,pos,depth,nice,0)
    }

    #[inline(always)]
    fn search_above(&mut self,x:&[u8],pos:usize,depth:usize,nice:u16,cutoff:i32)->Match {
        self.search_cutoff(x,pos,depth,nice,cutoff)
    }

    #[inline(always)]
    fn search_at(&self,x:&[u8],pos:usize,depth:usize,nice:u16)->Match {
        if pos+4>x.len() || pos<self.base { return Match::default(); }
        let seed=word4(x,pos);
        let head=if pos+6<=x.len(){self.head6[hash8(prefix6(x,pos)&SIX)]}else{DEAD};
        self.find(x,pos,seed,head,self.near4[hash4(seed)],self.short3[hash3(seed&0x00ff_ffff)],depth,nice,0)
    }

    #[inline(always)]
    fn skip_probe(&mut self,x:&[u8],pos:usize)->Match {
        self.search_cutoff(x,pos,1,32,0)
    }
}

// A reference costs at least twelve fixed-code bits. Ceil, not floor+1,
// retains equal-saving nearer candidates (stride and anchor probes are
// not globally distance ordered); actual savings checked after extension.
#[inline(always)]
fn needed(saving: i32) -> usize { (((saving.max(0) + 19) / 8) as usize).max(4) }

#[inline(always)]
fn probe(x:&[u8],pos:usize,old:usize,seed:u32,need:usize,tail:u32,max:usize,best:&mut Match)->bool {
    if word4(x,old+need-4)!=tail || (need != 4 && word4(x,old)!=seed) { return false; }
    let len=match_length(x,pos,old,max);
    if len<need { return false; }
    let distance=pos-old;
    let saving=match_saving(len,distance);
    if saving>best.saving || (saving==best.saving && best.dist!=0 && distance < best.dist as usize) {
        *best=Match{len:len as u16,dist:distance as u16,saving};
        true
    } else { false }
}

// Caller checks pos+6; final two bytes are never loaded beyond the slice.
#[inline(always)]
fn prefix6(x:&[u8],pos:usize)->u64 {
    if pos+8<=x.len(){word8(x,pos)}else{
        let high=u16::from_le_bytes([x[pos+4],x[pos+5]]);
        u64::from(word4(x,pos)) | (u64::from(high)<<32)
    }
}

#[inline(never)]
fn shift_frame(values:&mut [i16]) {
    #[cfg(target_arch="x86_64")]
    {
        use std::arch::x86_64::{__m128i,_mm_adds_epi16,_mm_loadu_si128,_mm_set1_epi16,_mm_storeu_si128};
        let mut chunks=values.chunks_exact_mut(8);
        unsafe {
            let delta=_mm_set1_epi16(i16::MIN);
            for block in &mut chunks {
                let p=block.as_mut_ptr().cast::<__m128i>();
                _mm_storeu_si128(p,_mm_adds_epi16(_mm_loadu_si128(p),delta));
            }
        }
        for v in chunks.into_remainder(){*v=v.saturating_add(i16::MIN);}
    }
    #[cfg(not(target_arch="x86_64"))]
    for v in values{*v=v.saturating_add(i16::MIN);}
}

#[cfg(test)]
mod tests {
    use super::*;
    fn check<const S:bool>(x:&[u8],layout:RecordLayout) {
        let mut m=RecordMatcher::<S>::new();
        m.set_layout(layout); m.reset();
        let mut pos=0usize;
        while pos+4<=x.len() {
            let mut best=m.search(x,pos,32,128);
            if best.len>=3 {
                let mut ahead=0usize;
                if pos+5<=x.len() && best.len<128 {
                    let lazy=m.search_above(x,pos+1,32,128,best.saving+4);
                    ahead=1;
                    if lazy.len>=3 && lazy.saving>best.saving+4 {
                        pos+=1; best=lazy; ahead=0;
                    }
                }
                let n=best.len as usize; let d=best.dist as usize;
                assert!(d>0 && d<=WINDOW && d<=pos);
                assert_eq!(&x[pos..pos+n],&x[pos-d..pos-d+n]);
                m.insert_match(x,pos+1+ahead,pos+n,d);
                pos+=n;
            }else{pos+=1}
        }
    }
    #[test]
    fn learns_record_width_from_data_and_checks_both_modes_across_frames() {
        let mut x=Vec::new();
        for i in 0..7300usize {
            if i%53<30 {
                x.extend(format!("{:06}    123.456    -000.000   status  0  0\n",i%997).bytes());
            }else{
                x.extend(format!("{:03} {:04}   0  0  0\n",i%271,i%4131).bytes());
            }
        }
        let layout=record_layout(&x).expect("repeated fixed width records");
        assert!(layout.strides[0] != 0);
        check::<false>(&x,layout); check::<true>(&x,layout);
        assert!(record_layout(&vec![b'x';140_000]).is_none());
    }
}
