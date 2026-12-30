use super::bits::Bits;
use super::fast_lengths;
use super::format::{BASE, DIST_CODES, END, LEN_INDEX, LIT_CODES, MAX_MATCH, ORDER, dist_info};

const STORED_LIMIT: usize = 65535;
const FIXED_RUN_TOKENS: usize = 8;
const LEAF_TOKENS: usize = 32 * 1024;

fn canonical(lens: &[u8], max_bits: usize, codes: &mut [u16]) {
	let mut count = [0u32; 16];
	for &len in lens {
		if len != 0 {
			count[len as usize] += 1;
		}
	}
	let mut next = [0u32; 16];
	for bits in 1..=max_bits {
		next[bits] = (next[bits - 1] + count[bits - 1]) << 1;
	}
	for (symbol, &len) in lens.iter().enumerate() {
		if len != 0 {
			let code = &mut next[len as usize];
			codes[symbol] = (*code as u16).reverse_bits() >> (16 - len);
			*code += 1;
		}
	}
}

#[derive(Clone, Copy)]
struct Rle {
	symbol: u8,
	extra: u16,
	bits: u8,
}

fn rle_lengths(lengths: &[u8], out: &mut [Rle]) -> usize {
	let mut n = 0usize;
	let mut i = 0;
	while i < lengths.len() {
		let value = lengths[i];
		let end = lengths[i..]
			.iter()
			.position(|&n| n != value)
			.map_or(lengths.len(), |skip| i + skip);
		let mut run = end - i;
		if value == 0 {
			while run >= 11 {
				let count = run.min(138);
				out[n] = Rle { symbol: 18, extra: (count - 11) as u16, bits: 7 };
				n += 1;
				run -= count;
			}
			if run >= 3 {
				out[n] = Rle { symbol: 17, extra: (run - 3) as u16, bits: 3 };
				n += 1;
				run = 0;
			}
			for _ in 0..run {
				out[n] = Rle { symbol: 0, extra: 0, bits: 0 };
				n += 1;
			}
		} else {
			out[n] = Rle { symbol: value, extra: 0, bits: 0 };
			n += 1;
			run -= 1;
			while run > 6 {
				let count = if run - 6 < 3 { run - 3 } else { 6 };
				out[n] = Rle { symbol: 16, extra: (count - 3) as u16, bits: 2 };
				n += 1;
				run -= count;
			}
			if run >= 3 {
				out[n] = Rle { symbol: 16, extra: (run - 3) as u16, bits: 2 };
				n += 1;
				run = 0;
			}
			for _ in 0..run {
				out[n] = Rle { symbol: value, extra: 0, bits: 0 };
				n += 1;
			}
		}
		i = end;
	}
	n
}


pub(crate) fn stored_blocks(input: &[u8], last: bool) -> Vec<u8> {
	let mut out = Vec::with_capacity(stored_size(input.len()));
	let mut pos = 0;
	loop {
		let n = (input.len() - pos).min(STORED_LIMIT);
		let final_block = last && pos + n == input.len();
		out.push(u8::from(final_block));
		out.extend_from_slice(&(n as u16).to_le_bytes());
		out.extend_from_slice(&(!(n as u16)).to_le_bytes());
		out.extend_from_slice(&input[pos..pos + n]);
		pos += n;
		if pos == input.len() {
			break;
		}
	}
	out
}

fn stored_size(len: usize) -> usize {
	len + len.max(1).div_ceil(STORED_LIMIT) * 5
}

#[derive(Clone)]
struct Frequencies {
	lit: [u32; LIT_CODES],
	dist: [u32; DIST_CODES],
}

impl Frequencies {
	fn count(tokens: &[u32]) -> Self {
		let mut f = Self { lit: [0; LIT_CODES], dist: [0; DIST_CODES] };
		for &token in tokens {
			if token & 0x8000_0000 == 0 {
				f.lit[token as usize] += 1;
			} else {
				let len = ((token >> 16) & 0x1ff) as usize;
				let dist = (token & 0xffff) as u16;
				f.lit[257 + LEN_INDEX[len] as usize] += 1;
				f.dist[dist_info(dist).0 as usize] += 1;
			}
		}
		f
	}

	fn merge(&mut self, other: &Self) {
		for (a, b) in self.lit.iter_mut().zip(other.lit.iter()) {
			*a += b;
		}
		for (a, b) in self.dist.iter_mut().zip(other.dist.iter()) {
			*a += b;
		}
	}

	fn extra_bits(&self) -> usize {
		let len = (8..28).map(|i| self.lit[257 + i] as usize * ((i - 4) / 4)).sum::<usize>();
		let dist = (4..DIST_CODES).map(|i| self.dist[i] as usize * (i / 2 - 1)).sum::<usize>();
		len + dist
	}
}

struct Tree {
	lit: [u8; LIT_CODES],
	dist: [u8; DIST_CODES],
	cl: [u8; 19],
	rle: [Rle; LIT_CODES + DIST_CODES],
	rle_n: usize,
	nlit: usize,
	ndist: usize,
	hclen: usize,
}

fn build_tree(f: &Frequencies) -> Tree {
	let mut lit_freq = f.lit;
	let mut dist_freq = f.dist;
	lit_freq[END] = 1;
	if dist_freq.iter().filter(|&&f| f != 0).count() < 2 {
		let dummy = if dist_freq[0] == 0 { 0 } else { 1 };
		dist_freq[dummy] = 1;
	}
	let mut lit_lengths = [0u8; LIT_CODES];
	let mut dist_lengths = [0u8; DIST_CODES];
	lengths(&lit_freq, 15, &mut lit_lengths);
	lengths(&dist_freq, 15, &mut dist_lengths);
	let nlit = lit_lengths.iter().rposition(|&len| len != 0).unwrap() + 1;
	let ndist = dist_lengths.iter().rposition(|&len| len != 0).unwrap() + 1;
	let mut combined = [0u8; LIT_CODES + DIST_CODES];
	combined[..nlit].copy_from_slice(&lit_lengths[..nlit]);
	combined[nlit..nlit + ndist].copy_from_slice(&dist_lengths[..ndist]);
	let mut rle_buf = [Rle { symbol: 0, extra: 0, bits: 0 }; LIT_CODES + DIST_CODES];
	let rle_n = rle_lengths(&combined[..nlit + ndist], &mut rle_buf);
	let rle = &rle_buf[..rle_n];
	let mut cl_freq = [0u32; 19];
	for token in rle {
		cl_freq[token.symbol as usize] += 1;
	}
	if cl_freq.iter().filter(|&&f| f != 0).count() < 2 {
		let dummy = if cl_freq[0] == 0 { 0 } else { 1 };
		cl_freq[dummy] = 1;
	}
	let mut cl_lengths = [0u8; 19];
	lengths(&cl_freq, 7, &mut cl_lengths);
	let hclen = ORDER
		.iter()
		.rposition(|&s| cl_lengths[s] != 0)
		.unwrap_or(0)
		.max(3)
		+ 1;
	Tree {
		lit: lit_lengths, dist: dist_lengths, cl: cl_lengths,
		rle: rle_buf, rle_n, nlit, ndist, hclen,
	}
}

impl Tree {
	fn code_bits(&self, f: &Frequencies) -> usize {
		let lit = weighted_bits(&self.lit, &f.lit);
		let dist = weighted_bits(&self.dist, &f.dist);
		let rle = self.rle[..self.rle_n].iter()
			.map(|t| self.cl[t.symbol as usize] as usize + t.bits as usize)
			.sum::<usize>();
		17 + 3 * self.hclen + rle + self.lit[END] as usize + lit + dist
	}
}

fn weighted_bits<const N: usize>(widths: &[u8; N], freq: &[u32; N]) -> usize {
	widths.iter().zip(freq).map(|(&width, &n)| width as usize * n as usize).sum()
}

const fn fixed_codes() -> ([u8; LIT_CODES], [u16; LIT_CODES], [u16; DIST_CODES]) {
	let mut widths = [0; LIT_CODES];
	let mut lit = [0; LIT_CODES];
	let mut dist = [0; DIST_CODES];
	let mut i = 0;
	while i < LIT_CODES {
		let (code, width) = match i {
			0..=143 => (i + 48, 8),
			144..=255 => (i + 256, 9),
			256..=279 => (i - 256, 7),
			_ => (i - 88, 8),
		};
		widths[i] = width;
		lit[i] = (code as u16).reverse_bits() >> (16 - width);
		i += 1;
	}
	i = 0;
	while i < DIST_CODES {
		dist[i] = (i as u16).reverse_bits() >> 11;
		i += 1;
	}
	(widths, lit, dist)
}

const FIXED: ([u8; LIT_CODES], [u16; LIT_CODES], [u16; DIST_CODES]) = fixed_codes();

fn emit_tree_header(tree: &Tree, last: bool, bits: &mut Bits) {
	let Tree { cl, nlit, ndist, hclen, .. } = tree;
	let mut cl_codes = [0u16; 19];
	canonical(cl, 7, &mut cl_codes);
	bits.put(4 | u16::from(last), 3);
	bits.put((nlit - 257) as u16, 5);
	bits.put((ndist - 1) as u16, 5);
	bits.put((hclen - 4) as u16, 4);
	for &symbol in &ORDER[..*hclen] {
		bits.put(cl[symbol] as u16, 3);
	}
	for token in &tree.rle[..tree.rle_n] {
		bits.put(cl_codes[token.symbol as usize], cl[token.symbol as usize]);
		if token.bits != 0 {
			bits.put(token.extra, token.bits);
		}
	}
}

fn emit_tree(tree: &Tree, tokens: &[u32], last: bool, bits: &mut Bits) {
	let mut lit_codes = [0; LIT_CODES];
	let mut dist_codes = [0; DIST_CODES];
	canonical(&tree.lit, 15, &mut lit_codes);
	canonical(&tree.dist, 15, &mut dist_codes);
	emit_tree_header(tree, last, bits);
	write_tokens(tokens, bits, &tree.lit, &lit_codes, &tree.dist, &dist_codes);
}

// Batch four adjacent literal codes into one word write, inspired by
// Sirocco's literal-run writer, while keeping ffzip's token representation.
#[inline(always)]
fn four_lit_codes(g: &[u32; 4], code: &[u16; LIT_CODES], width: &[u8; LIT_CODES]) -> (u64, u8) {
    let mut value = 0u64;
    let mut bits = 0u8;
    for &t in g {
        let i = t as usize;
        value |= u64::from(code[i]) << bits;
        bits += width[i];
    }
    (value, bits)
}
fn literal_dense(tokens: &[u32]) -> bool {
    let n = tokens.len().min(128);
    n >= 64 && tokens[..n].iter().filter(|&&t| t < 256).count() * 4 >= n * 3
}

fn emit_tree_relit(tree: &Tree, tokens: &[u32], input: &[u8], pos: &mut usize, last: bool, bits: &mut Bits) {
	let lit_widths = &tree.lit;
	let dist_widths = &tree.dist;
	let mut lit_codes = [0; LIT_CODES];
	let mut dist_codes = [0; DIST_CODES];
	canonical(lit_widths, 15, &mut lit_codes);
	canonical(dist_widths, 15, &mut dist_codes);
	emit_tree_header(tree, last, bits);
	let mut lengths = [(0u32, 0u8); MAX_MATCH+1];
	for len in 3..=MAX_MATCH {
		let li = LEN_INDEX[len] as usize;
		let sym = 257 + li;
		let extra_bits = if (8..28).contains(&li) { ((li - 4) / 4) as u8 } else { 0 };
		let width = lit_widths[sym];
		lengths[len] = (u32::from(lit_codes[sym]) | (((len - BASE[li]) as u32) << width), width + extra_bits);
	}
	let dense = literal_dense(tokens);
    bits.write_words(|words| {
        let mut rest = tokens;
        while let Some((&token, tail)) = rest.split_first() {
            if dense && token < 256 {
                if let Some(g) = rest.first_chunk::<4>() {
                    if (g[0] | g[1] | g[2] | g[3]) < 256 {
                        let (value, width) = four_lit_codes(g, &lit_codes, lit_widths);
                        words.put(value, width);
                        *pos += 4;
                        rest = &rest[4..];
                        continue;
                    }
                }
            }
            rest = tail;
			if token & 0x8000_0000 == 0 {
				words.put(u64::from(lit_codes[token as usize]),lit_widths[token as usize]);
				*pos += 1;
				continue;
			}
			let len = ((token >> 16) & 0x1ff) as usize;
			let (lc, lw) = lengths[len];
			let (dc,de,db) = dist_info((token & 0xffff) as u16);
			let dw = dist_widths[dc as usize];
			let dc = u32::from(dist_codes[dc as usize]) | (u32::from(de) << dw);
			let width = lw + dw + db;
			let mut emitted = false;
			if len <= 8 {
				let mut alt = 0u64;
				let mut w = 0u8;
				for &byte in &input[*pos..*pos+len] {
					let n = lit_widths[byte as usize];
					if n == 0 || w+n >= width { w=width; break; }
					alt |= u64::from(lit_codes[byte as usize]) << w;
					w += n;
				}
				if w < width {
					words.put(alt,w);
					emitted = true;
				}
			}
			if !emitted { words.put(u64::from(lc) | (u64::from(dc) << lw),width); }
			*pos += len;
		}
		words.put(u64::from(lit_codes[END]),lit_widths[END]);
	});
}

fn write_tokens(
	tokens: &[u32], bits: &mut Bits,
	lit_widths: &[u8; LIT_CODES], lit_codes: &[u16; LIT_CODES],
	dist_widths: &[u8; DIST_CODES], dist_codes: &[u16; DIST_CODES],
) {
	if tokens.len() <= 64 {
		write_tokens_small(tokens, bits, lit_widths, lit_codes, dist_widths, dist_codes);
		return;
	}
	let mut lengths = [(0u32, 0u8); MAX_MATCH + 1];
	for len in 3..=MAX_MATCH {
		let li = LEN_INDEX[len] as usize;
		let sym = 257 + li;
		let extra_bits = if (8..28).contains(&li) { ((li - 4) / 4) as u8 } else { 0 };
		let width = lit_widths[sym];
		lengths[len] = (
			u32::from(lit_codes[sym]) | (((len - BASE[li]) as u32) << width),
			width + extra_bits,
		);
	}
	let dense = literal_dense(tokens);
    bits.write_words(|words| {
        let mut rest = tokens;
        while let Some((&token, tail)) = rest.split_first() {
            if dense && token < 256 {
                if let Some(g) = rest.first_chunk::<4>() {
                    if (g[0] | g[1] | g[2] | g[3]) < 256 {
                        let (value, width) = four_lit_codes(g, lit_codes, lit_widths);
                        words.put(value, width);
                        
                        rest = &rest[4..];
                        continue;
                    }
                }
            }
            rest = tail;
			let (code, width) = if token & 0x8000_0000 == 0 {
				(u64::from(lit_codes[token as usize]), lit_widths[token as usize])
			} else {
				let (len_code, len_width) = lengths[((token >> 16) & 0x1ff) as usize];
				let (dc, de, db) = dist_info((token & 0xffff) as u16);
				let dw = dist_widths[dc as usize];
				let dc = u32::from(dist_codes[dc as usize]) | (u32::from(de) << dw);
				(u64::from(len_code) | (u64::from(dc) << len_width), len_width + dw + db)
			};
			words.put(code, width);
		}
		words.put(u64::from(lit_codes[END]), lit_widths[END]);
	});
}

struct Block {
	end: usize,
	tree: Option<Tree>,
}

// Count each token once at the leaves. At each node compare the exact cost of
// keeping its best children against replacing them with a single block.
fn plan(tokens: &[u32], end: usize, blocks: &mut Vec<Block>) -> (Frequencies, usize) {
	let start = blocks.len();
	let (f, split_bits) = if tokens.len() > LEAF_TOKENS && tokens.len() <= 2*LEAF_TOKENS {
		let n=tokens.len();
		let p=[0,n/4,n/2,3*n/4,n];
		let q:[Frequencies;4]=std::array::from_fn(|i|Frequencies::count(&tokens[p[i]..p[i+1]]));
		let mut scores=[0u32;3];
		fn score<const N:usize>(q:[&[u32;N];4], s:&mut[u32;3]){
			for i in 0..N {
				let(a,b,c,d)=(q[0][i],q[1][i],q[2][i],q[3][i]);
				let sum=a+b+c+d;
				s[0]+=(4*a).abs_diff(sum);
				s[1]+=2*(2*(a+b)).abs_diff(sum);
				s[2]+=(4*d).abs_diff(sum);
			}
		}
		score([&q[0].lit,&q[1].lit,&q[2].lit,&q[3].lit],&mut scores);
		score([&q[0].dist,&q[1].dist,&q[2].dist,&q[3].dist],&mut scores);
		let mut left=q[0].clone();left.merge(&q[1]);
		let mut right=q[2].clone();right.merge(&q[3]);
		let (lt,a)=plan_leaf_freq(&left);let(rt,b)=plan_leaf_freq(&right);
		let mut best=a+b;let mut split=p[2];let mut trees=(lt,rt);
		let side=if scores[0]>scores[2]{0}else{2};
		if scores[side]>scores[1]+(n as u32/64).max(scores[1]/8) {
			let k=side+1;
			let mut l=q[0].clone();for f in &q[1..k] {l.merge(f)}
			let mut r=q[k].clone();for f in &q[k+1..] {r.merge(f)}
			let (lt,a)=plan_leaf_freq(&l);let(rt,b)=plan_leaf_freq(&r);
			if a+b < best {best=a+b;split=p[k];trees=(lt,rt);}
		}
		blocks.push(Block{end:end-(n-split),tree:trees.0});
		blocks.push(Block{end,tree:trees.1});
		left.merge(&right);(left,best)
	} else if tokens.len() > LEAF_TOKENS {
		let mid = tokens.len() / 2;
		let (mut left, a) = plan(&tokens[..mid], end - (tokens.len() - mid), blocks);
		let (right, b) = plan(&tokens[mid..], end, blocks);
		left.merge(&right);
		(left, a + b)
	} else {
		(Frequencies::count(tokens), usize::MAX)
	};
	let tree = build_tree(&f);
	let dynamic = tree.code_bits(&f);
	let fixed = 3 + FIXED.0[END] as usize + weighted_bits(&FIXED.0, &f.lit)
		+ 5 * f.dist.iter().sum::<u32>() as usize;
	let whole = dynamic.min(fixed) + f.extra_bits();
	if whole <= split_bits {
		blocks.truncate(start);
		blocks.push(Block { end, tree: (dynamic <= fixed).then_some(tree) });
	}
	(f, whole.min(split_bits))
}

// Statistical block boundaries, independently implemented in ffzip tokens;
// inspiration: Sirocco (srijs/sirocco), libdeflate distribution-change splitter.
fn observed_profile(f: &Frequencies) -> [u32; 24] {
    let mut v = [0u32; 24];
    for (b, &n) in f.lit[..256].iter().enumerate() {
        v[((b >> 5) << 1) | (b & 1)] += n;
    }
    for i in 0..29 {
        let k = match i { 0..=5 => 16, 6..=11 => 17, 12..=19 => 18, _ => 19 };
        v[k] += f.lit[257 + i];
    }
    for (i, &n) in f.dist.iter().enumerate() { v[20 + (i / 8).min(3)] += n; }
    v
}
fn observed_plan(tokens: &[u32], end: usize, blocks: &mut Vec<Block>) -> (Frequencies, usize) {
    if tokens.len() <= 4096 { return plan(tokens, end, blocks); }
    const SAMPLE: usize = 1024;
    const SOFT_MAX: usize = 96 * 1024;
    let base = end - tokens.len();
    let mut all = Frequencies::count(&[]);
    let mut local = Frequencies::count(&[]);
    let mut nlocal = 0usize;
    let mut local_bytes = 0usize;
    let mut pending: Option<(Frequencies, Block, usize)> = None;
    let mut total = 0usize;
    let mut finish = |f: Frequencies, stop: usize| {
        let (t, cost) = plan_leaf_freq(&f);
        let block = Block { end: base + stop, tree: t };
        if let Some((mut prev_f, prev, prev_cost)) = pending.take() {
            prev_f.merge(&f);
            let (mt, merged) = plan_leaf_freq(&prev_f);
            if merged <= prev_cost + cost {
                pending = Some((prev_f, Block { end: block.end, tree: mt }, merged));
            } else {
                total += prev_cost;
                blocks.push(prev);
                pending = Some((f, block, cost));
            }
        } else { pending = Some((f, block, cost)); }
    };
    for (i, sample) in tokens.chunks(SAMPLE).enumerate() {
        let start = i * SAMPLE;
        let mut f = Frequencies::count(&[]);
        let mut bytes = 0usize;
        for &token in sample {
            if token < 256 {
                f.lit[token as usize] += 1;
                bytes += 1;
            } else {
                let n = ((token >> 16) & 511) as usize;
                f.lit[257+LEN_INDEX[n] as usize] += 1;
                f.dist[dist_info((token & 65535) as u16).0 as usize] += 1;
                bytes += n;
            }
        }
        all.merge(&f);
        if nlocal >= 2048 && local_bytes >= 8192 && tokens.len() - start >= 2048 {
            let a = observed_profile(&local);
            let b = observed_profile(&f);
            let an = nlocal as u64;
            let bn = sample.len() as u64;
            let delta = a.iter().zip(&b).map(|(&x, &y)| {
                (u64::from(x) * bn).abs_diff(u64::from(y) * an)
            }).sum::<u64>();
            if local_bytes >= SOFT_MAX || delta * 16 > an * bn * 4 {
                finish(local, start);
                local = Frequencies::count(&[]);
                nlocal = 0;
                local_bytes = 0;
            }
        }
        local.merge(&f);
        nlocal += sample.len();
        local_bytes += bytes;
    }
    if nlocal != 0 { finish(local, tokens.len()); }
    if let Some((_, block, cost)) = pending { blocks.push(block); total += cost; }
    (all, total)
}

pub(crate) fn encode_blocks(input: &[u8], tokens: &[u32], last: bool) -> Vec<u8> {
	let mut blocks = Vec::new();
	let (_, cost) = observed_plan(tokens, tokens.len(), &mut blocks);
	// All coded alternatives have identical framing; stored blocks end aligned already.
	let bytes = if last { cost.div_ceil(8) } else { (cost + 3).div_ceil(8) + 4 };
	if stored_size(input.len()) < bytes {
		return stored_blocks(input, last);
	}
	let mut bits = Bits::new(bytes);
	let mut start = 0;
	let mut pos = 0usize;
	for block in &blocks {
		let final_block = last && block.end == tokens.len();
		let data = &tokens[start..block.end];
		if let Some(tree) = &block.tree {
			emit_tree_relit(tree, data, input, &mut pos, final_block, &mut bits);
		} else {
			bits.put(2 | u16::from(final_block), 3);
			write_tokens(data, &mut bits, &FIXED.0, &FIXED.1, &[5; DIST_CODES], &FIXED.2);
			pos += data.iter().map(|&t| if t & 0x8000_0000 == 0 { 1 } else { ((t >> 16) & 0x1ff) as usize }).sum::<usize>();
		}
		start = block.end;
	}
	if !last {
		// Empty stored block marks the sync-flush boundary between chunks.
		bits.put(0, 3);
	}
	let mut out = bits.finish();
	if !last {
		out.extend_from_slice(&[0, 0, 0xff, 0xff]);
	}
	debug_assert!(out.len() <= bytes);
	out
}

#[cfg(test)]
mod tests {
	use super::*;
	use flate2::read::DeflateDecoder;
	use std::io::Read;

	#[test]
	fn splits_when_the_literal_distribution_changes() {
		let mut tokens = vec![0; LEAF_TOKENS];
		tokens.resize(2 * LEAF_TOKENS, 255);
		let input: Vec<_> = tokens.iter().map(|&t| t as u8).collect();
		let mut single = Bits::new(0);
		emit_tree(&build_tree(&Frequencies::count(&tokens)), &tokens, true, &mut single);
		let encoded = encode_blocks(&input, &tokens, true);
		assert!(encoded.len() < single.finish().len());
		let mut decoded = Vec::new();
		DeflateDecoder::new(&encoded[..]).read_to_end(&mut decoded).unwrap();
		assert_eq!(decoded, input);
	}
}

pub(crate) struct StoredRange {
	pub(crate) token_start: usize,
	pub(crate) token_end: usize,
	pub(crate) start: usize,
	pub(crate) end: usize,
}

enum Segment {
	Coded { start: usize, end: usize },
	Raw { start: usize, end: usize },
}

enum OutBlock<'a> {
	Coded { data: &'a [u32], tree: Option<Tree> },
	Stored { data: &'a [u8] },
}

fn write_block(data: &[u32], tree: Option<&Tree>, final_block: bool, bits: &mut Bits) {
	if let Some(tree) = tree {
		emit_tree(tree, data, final_block, bits);
	} else {
		bits.put(2 | u16::from(final_block), 3);
		write_tokens(data, bits, &FIXED.0, &FIXED.1, &[5; DIST_CODES], &FIXED.2);
	}
}

fn write_stored(data: &[u8], final_block: bool, bits: &mut Bits) {
	debug_assert!(!data.is_empty() && data.len() <= STORED_LIMIT);
	bits.put(u16::from(final_block), 3);
	bits.align();
	let len = data.len() as u16;
	let mut header = [0u8; 4];
	header[..2].copy_from_slice(&len.to_le_bytes());
	header[2..].copy_from_slice(&(!len).to_le_bytes());
	bits.put_raw(&header);
	bits.put_raw(data);
}

fn finish_stream(mut bits: Bits, last: bool) -> Vec<u8> {
	if !last {
		bits.put(0, 3);
	}
	let mut out = bits.finish();
	if !last {
		out.extend_from_slice(&[0, 0, 0xff, 0xff]);
	}
	out
}

fn split_segments(tokens_len: usize, input_len: usize, ranges: &[StoredRange]) -> Vec<Segment> {
	let mut out = Vec::new();
	let mut coded_start = 0usize;
	for range in ranges {
		debug_assert!(range.token_start >= coded_start && range.token_end <= tokens_len);
		if range.token_start > coded_start {
			out.push(Segment::Coded { start: coded_start, end: range.token_start });
		}
		if let Some(Segment::Raw { end, .. }) = out.last_mut() {
			*end = range.end;
		} else {
			out.push(Segment::Raw { start: range.start, end: range.end });
		}
		coded_start = range.token_end;
	}
	if coded_start < tokens_len {
		out.push(Segment::Coded { start: coded_start, end: tokens_len });
	}
	debug_assert!(ranges.last().map_or(true, |range| range.end <= input_len));
	out
}

pub(crate) fn encode_mixed(
	input: &[u8],
	tokens: &[u32],
	ranges: &[StoredRange],
	last: bool,
) -> Vec<u8> {
	let mut base_blocks = Vec::new();
	let (_, base_cost) = observed_plan(tokens, tokens.len(), &mut base_blocks);
	let base_bytes = if last { base_cost.div_ceil(8) } else { (base_cost + 3).div_ceil(8) + 4 };

	let segments = split_segments(tokens.len(), input.len(), ranges);
	let mut mixed_blocks: Vec<OutBlock<'_>> = Vec::new();
	let mut mixed_bits = 0usize;
	for segment in &segments {
		match *segment {
			Segment::Coded { start, end } => {
				let run = &tokens[start..end];
				if run.len() <= FIXED_RUN_TOKENS {
					mixed_bits += fixed_cost(run);
					mixed_blocks.push(OutBlock::Coded { data: run, tree: None });
					continue;
				}
				if run.len() <= LEAF_TOKENS {
					let (tree, cost) = plan_leaf(run);
					mixed_bits += cost;
					mixed_blocks.push(OutBlock::Coded { data: run, tree });
					continue;
				}
				let mut blocks = Vec::new();
				let (_, cost) = observed_plan(run, run.len(), &mut blocks);
				mixed_bits += cost;
				let mut block_start = 0usize;
				for block in blocks {
					mixed_blocks.push(OutBlock::Coded {
						data: &run[block_start..block.end],
						tree: block.tree,
					});
					block_start = block.end;
				}
			}
			Segment::Raw { start, end } => {
				let mut pos = start;
				while pos < end {
					let n = (end - pos).min(STORED_LIMIT);
					let offset = mixed_bits & 7;
					let pad = (8 - ((offset + 3) & 7)) & 7;
					mixed_bits += 3 + pad + 32 + 8 * n;
					mixed_blocks.push(OutBlock::Stored { data: &input[pos..pos + n] });
					pos += n;
				}
			}
		}
	}
	let mixed_bytes = if last { mixed_bits.div_ceil(8) } else { (mixed_bits + 3).div_ceil(8) + 4 };
	let whole_bytes = stored_size(input.len());
	if whole_bytes < base_bytes.min(mixed_bytes) {
		return stored_blocks(input, last);
	}
	if base_bytes <= mixed_bytes {
		let mut bits = Bits::new(base_bytes);
		let mut start = 0usize;
		for (i, block) in base_blocks.iter().enumerate() {
			let final_block = last && i + 1 == base_blocks.len();
			write_block(&tokens[start..block.end], block.tree.as_ref(), final_block, &mut bits);
			start = block.end;
		}
		let out = finish_stream(bits, last);
		debug_assert_eq!(out.len(), base_bytes);
		return out;
	}
	let mut bits = Bits::new(mixed_bytes);
	let total = mixed_blocks.len();
	for (i, block) in mixed_blocks.iter().enumerate() {
		let final_block = last && i + 1 == total;
		match block {
			OutBlock::Coded { data, tree } => {
				write_block(data, tree.as_ref(), final_block, &mut bits);
			}
			OutBlock::Stored { data } => write_stored(data, final_block, &mut bits),
		}
	}
	let out = finish_stream(bits, last);
	debug_assert_eq!(out.len(), mixed_bytes);
	out
}

fn fixed_cost(tokens: &[u32]) -> usize {
	let mut bits = 3 + FIXED.0[END] as usize;
	for &token in tokens {
		if token & 0x8000_0000 == 0 {
			bits += FIXED.0[token as usize] as usize;
		} else {
			let len = ((token >> 16) & 0x1ff) as usize;
			let li = LEN_INDEX[len] as usize;
			let extra_len = if (8..28).contains(&li) { (li - 4) / 4 } else { 0 };
			let (_, _, db) = dist_info((token & 0xffff) as u16);
			bits += FIXED.0[257 + li] as usize + extra_len + 5 + db as usize;
		}
	}
	bits
}

fn plan_leaf(tokens: &[u32]) -> (Option<Tree>, usize) {
	plan_leaf_freq(&Frequencies::count(tokens))
}
fn plan_leaf_freq(f:&Frequencies)->(Option<Tree>,usize){
	let tree = build_tree(f);
	let dynamic = tree.code_bits(&f);
	let fixed = 3 + FIXED.0[END] as usize + weighted_bits(&FIXED.0, &f.lit)
		+ 5 * f.dist.iter().sum::<u32>() as usize;
	let whole = dynamic.min(fixed) + f.extra_bits();
	((dynamic <= fixed).then_some(tree), whole)
}


fn write_tokens_small(
	tokens: &[u32], bits: &mut Bits,
	lit_widths: &[u8; LIT_CODES], lit_codes: &[u16; LIT_CODES],
	dist_widths: &[u8; DIST_CODES], dist_codes: &[u16; DIST_CODES],
) {
	bits.write_words(|words| {
		for &token in tokens {
			let (code, width) = if token & 0x8000_0000 == 0 {
				(u64::from(lit_codes[token as usize]), lit_widths[token as usize])
			} else {
				let len = ((token >> 16) & 0x1ff) as usize;
				let li = LEN_INDEX[len] as usize;
				let sym = 257 + li;
				let width = lit_widths[sym];
				let extra_bits = if (8..28).contains(&li) { ((li - 4) / 4) as u8 } else { 0 };
				let len_code = u32::from(lit_codes[sym]) | (((len - BASE[li]) as u32) << width);
				let len_width = width + extra_bits;
				let (dc, de, db) = dist_info((token & 0xffff) as u16);
				let dw = dist_widths[dc as usize];
				let dc = u32::from(dist_codes[dc as usize]) | (u32::from(de) << dw);
				(u64::from(len_code) | (u64::from(dc) << len_width), len_width + dw + db)
			};
			words.put(code, width);
		}
		words.put(u64::from(lit_codes[END]), lit_widths[END]);
	});
}


fn write_stored_any(data: &[u8], final_block: bool, bits: &mut Bits) {
	debug_assert!(data.len() <= STORED_LIMIT);
	bits.put(u16::from(final_block), 3);
	bits.align();
	let len = data.len() as u16;
	let mut header = [0u8; 4];
	header[..2].copy_from_slice(&len.to_le_bytes());
	header[2..].copy_from_slice(&(!len).to_le_bytes());
	bits.put_raw(&header);
	if !data.is_empty() {
		bits.put_raw(data);
	}
}

fn stored_stream_cost(len: usize, mut offset: u8) -> usize {
	let mut pos = 0usize;
	let mut cost = 0usize;
	loop {
		let n = (len - pos).min(STORED_LIMIT);
		let pad = (8 - ((usize::from(offset) + 3) & 7)) & 7;
		cost += 3 + pad + 32 + 8 * n;
		offset = 0;
		pos += n;
		if pos == len {
			break;
		}
	}
	cost
}

fn emit_stored_blocks(input: &[u8], last: bool, bits: &mut Bits) {
	let mut pos = 0usize;
	loop {
		let n = (input.len() - pos).min(STORED_LIMIT);
		let final_block = last && pos + n == input.len();
		write_stored_any(&input[pos..pos + n], final_block, bits);
		pos += n;
		if pos == input.len() {
			break;
		}
	}
}

pub(crate) fn emit_stored_stream(input: &[u8], last: bool, bits: &mut Bits) {
	emit_stored_blocks(input, last, bits);
}

/// Append one streaming block (or several planned blocks) to a persistent bit writer.
/// `tokens` and `ranges` describe `input` only; match distances may refer to earlier
/// history. Only the final block of the group carries `last`.
pub(crate) fn emit_stream_blocks(
	input: &[u8],
	tokens: &[u32],
	ranges: &[StoredRange],
	last: bool,
	bits: &mut Bits,
) {
	if input.is_empty() || tokens.is_empty() {
		emit_stored_blocks(input, last, bits);
		return;
	}
	let mut base_blocks = Vec::new();
	let (_, base_cost) = observed_plan(tokens, tokens.len(), &mut base_blocks);
	let stored_cost = stored_stream_cost(input.len(), bits.offset());
	if ranges.is_empty() {
		if stored_cost < base_cost {
			emit_stored_blocks(input, last, bits);
			return;
		}
		let total = base_blocks.len();
		let mut start = 0usize;
		for (i, block) in base_blocks.iter().enumerate() {
			let final_block = last && i + 1 == total;
			write_block(&tokens[start..block.end], block.tree.as_ref(), final_block, bits);
			start = block.end;
		}
		return;
	}

	let segments = split_segments(tokens.len(), input.len(), ranges);
	let mut mixed_blocks: Vec<OutBlock<'_>> = Vec::new();
	let mut mixed_bits = 0usize;
	let mut offset = bits.offset();
	for segment in &segments {
		match *segment {
			Segment::Coded { start, end } => {
				let run = &tokens[start..end];
				let cost;
				if run.len() <= FIXED_RUN_TOKENS {
					cost = fixed_cost(run);
					mixed_bits += cost;
					mixed_blocks.push(OutBlock::Coded { data: run, tree: None });
				} else if run.len() <= LEAF_TOKENS {
					let (tree, c) = plan_leaf(run);
					cost = c;
					mixed_bits += cost;
					mixed_blocks.push(OutBlock::Coded { data: run, tree });
				} else {
					let mut blocks = Vec::new();
					let (_, c) = observed_plan(run, run.len(), &mut blocks);
					cost = c;
					mixed_bits += cost;
					let mut block_start = 0usize;
					for block in blocks {
						mixed_blocks.push(OutBlock::Coded {
							data: &run[block_start..block.end],
							tree: block.tree,
						});
						block_start = block.end;
					}
				}
				offset = (offset + (cost % 8) as u8) & 7;
			}
			Segment::Raw { start, end } => {
				let mut pos = start;
				while pos < end {
					let n = (end - pos).min(STORED_LIMIT);
					let pad = (8 - ((usize::from(offset) + 3) & 7)) & 7;
					mixed_bits += 3 + pad + 32 + 8 * n;
					mixed_blocks.push(OutBlock::Stored { data: &input[pos..pos + n] });
					offset = 0;
					pos += n;
				}
			}
		}
	}
	if stored_cost < base_cost.min(mixed_bits) {
		emit_stored_blocks(input, last, bits);
		return;
	}
	if base_cost <= mixed_bits {
		let total = base_blocks.len();
		let mut start = 0usize;
		for (i, block) in base_blocks.iter().enumerate() {
			let final_block = last && i + 1 == total;
			write_block(&tokens[start..block.end], block.tree.as_ref(), final_block, bits);
			start = block.end;
		}
		return;
	}
	let total = mixed_blocks.len();
	for (i, block) in mixed_blocks.iter().enumerate() {
		let final_block = last && i + 1 == total;
		match block {
			OutBlock::Coded { data, tree } => {
				write_block(data, tree.as_ref(), final_block, bits);
			}
			OutBlock::Stored { data } => {
				write_stored_any(data, final_block, bits);
			}
		}
	}
}

fn lengths(freq: &[u32], max_bits: u8, lens: &mut [u8]) {
	if !simple_lengths(freq, max_bits, lens) {
		fast_lengths::into::<35>(freq, max_bits, lens);
	}
}

fn simple_lengths(freq: &[u32], max_bits: u8, lens: &mut [u8]) -> bool {
	let mut keys = [0u64; 288];
	let mut m = 0usize;
	for (sym, &f) in freq.iter().enumerate() {
		if f != 0 {
			keys[m] = ((f as u64) << 16) | sym as u64;
			m += 1;
		}
	}
	if m == 0 {
		return true;
	}
	if m == 1 {
		lens[(keys[0] & 0xffff) as usize] = 1;
		return true;
	}
	keys[..m].sort_unstable();
	let mut weights = [0u32; 576];
	let mut parent = [0u16; 576];
	let mut leaf_i = 0usize;
	let mut inner_i = m;
	let mut next = m;
	for _ in 0..m - 1 {
		let mut picks = [(0u16, 0u32); 2];
		for slot in &mut picks {
			let take_leaf = leaf_i < m
				&& (inner_i >= next || ((keys[leaf_i] >> 16) as u32) <= weights[inner_i]);
			if take_leaf {
				let w = (keys[leaf_i] >> 16) as u32;
				*slot = (leaf_i as u16, w);
				leaf_i += 1;
			} else {
				let idx = inner_i;
				inner_i += 1;
				*slot = (idx as u16, weights[idx]);
			}
		}
		let (a, wa) = picks[0];
		let (b, wb) = picks[1];
		weights[next] = wa + wb;
		parent[a as usize] = next as u16;
		parent[b as usize] = next as u16;
		next += 1;
	}
	parent[next - 1] = u16::MAX;
	for i in 0..m {
		let mut node = i;
		let mut depth = 0u8;
		while node != next - 1 {
			node = parent[node] as usize;
			depth += 1;
			if depth > max_bits {
				return false;
			}
		}
		lens[(keys[i] & 0xffff) as usize] = depth;
	}
	true
}
