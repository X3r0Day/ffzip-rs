//! Native raw DEFLATE decoder.
//!
//! One-shot fast path with a literal-pair step table and an 8-bit literal run
//! accelerator, plus an incremental state machine with a 32 KiB history window.
//! Portable Rust: no target-feature intrinsics, no architecture-specific code,
//! and no CPU dispatch.

#![allow(unsafe_op_in_unsafe_fn)]

use std::fmt;

pub const WINDOW: usize = 32768;
pub const MAX_MATCH_LEN: usize = 258;

const NUM_PRECODE_SYMS: usize = 19;
const NUM_LITLEN_SYMS: usize = 288;
const NUM_OFFSET_SYMS: usize = 32;

const PRECODE_TABLEBITS: u32 = 7;
const PRECODE_TABLE_ENOUGH: usize = 128;
const LITLEN_TABLEBITS: u32 = 11;
const LITLEN_TABLE_ENOUGH: usize = 2560;
const OFFSET_TABLEBITS: u32 = 8;
const OFFSET_TABLE_ENOUGH: usize = 1024;

const STEP_BITS: u32 = 12;
const STEP_SIZE: usize = 1 << STEP_BITS;
const STEP_MASK: usize = STEP_SIZE - 1;
const MAX_STEP_BITS: u32 = (63 - STEP_BITS) / 2;
const STEP_MATCH_MARK: u8 = 0x20;
const STEP_LENGTH_ONLY: u8 = 0x40;
const STEP_OTHER: u8 = 0x80;

const HUFFDEC_LITERAL: u32 = 0x8000_0000;
const HUFFDEC_EXCEPTIONAL: u32 = 0x0000_8000;
const HUFFDEC_SUBTABLE_POINTER: u32 = 0x0000_4000;
const HUFFDEC_END_OF_BLOCK: u32 = 0x0000_2000;
const HUFFDEC_INVALID: u32 = 0x0000_1000;

const COPY_SHORT: usize = 16;
const COPY_LONG: usize = 32;
const COPY_LONGEST: usize = 64;

/// Decoder error. Maps onto ffzip-rs's `Error` variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BadData,
    Truncated,
    OutputTooSmall,
    TrailingData,
    Finished,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::BadData => "invalid deflate data",
            Error::Truncated => "truncated deflate stream",
            Error::OutputTooSmall => "output buffer too small",
            Error::TrailingData => "trailing data after stream",
            Error::Finished => "decoder has finished; reset before reuse",
        })
    }
}
impl std::error::Error for Error {}

/// Result of a one-shot decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeResult {
    pub consumed: usize,
    pub produced: usize,
}

const fn make_litlen_results() -> [u32; NUM_LITLEN_SYMS] {
    let base: [u32; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99,
        115, 131, 163, 195, 227, 258,
    ];
    let extra: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    let mut t = [0u32; NUM_LITLEN_SYMS];
    let mut i = 0;
    while i < 256 {
        t[i] = HUFFDEC_LITERAL | ((i as u32) << 8);
        i += 1;
    }
    t[256] = HUFFDEC_EXCEPTIONAL | HUFFDEC_END_OF_BLOCK;
    let mut j = 0;
    while j < 29 {
        t[257 + j] = (base[j] << 16) | extra[j];
        j += 1;
    }
    t[286] = HUFFDEC_EXCEPTIONAL | HUFFDEC_END_OF_BLOCK | HUFFDEC_INVALID;
    t[287] = t[286];
    t
}
const LITLEN_RESULTS: [u32; NUM_LITLEN_SYMS] = make_litlen_results();

const fn make_offset_results() -> [u32; NUM_OFFSET_SYMS] {
    let base: [u32; NUM_OFFSET_SYMS] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025,
        1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577, 0, 0,
    ];
    let extra: [u32; NUM_OFFSET_SYMS] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12,
        12, 13, 13, 0, 0,
    ];
    let mut t = [0u32; NUM_OFFSET_SYMS];
    let mut i = 0;
    while i < NUM_OFFSET_SYMS {
        t[i] = (base[i] << 16) | extra[i];
        i += 1;
    }
    t
}
const OFFSET_RESULTS: [u32; NUM_OFFSET_SYMS] = make_offset_results();

const fn make_precode_results() -> [u32; NUM_PRECODE_SYMS] {
    let mut t = [0u32; NUM_PRECODE_SYMS];
    let mut i = 0;
    while i < 16 {
        t[i] = (i as u32) << 16;
        i += 1;
    }
    t[16] = (16 << 16) | 2;
    t[17] = (17 << 16) | 3;
    t[18] = (18 << 16) | 7;
    t
}
const PRECODE_RESULTS: [u32; NUM_PRECODE_SYMS] = make_precode_results();

const PRECODE_LENS_PERMUTATION: [u8; NUM_PRECODE_SYMS] =
    [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

const fn make_static_litlen_lens() -> [u8; NUM_LITLEN_SYMS] {
    let mut t = [0u8; NUM_LITLEN_SYMS];
    let mut i = 0;
    while i < 144 {
        t[i] = 8;
        i += 1;
    }
    while i < 256 {
        t[i] = 9;
        i += 1;
    }
    while i < 280 {
        t[i] = 7;
        i += 1;
    }
    while i < NUM_LITLEN_SYMS {
        t[i] = 8;
        i += 1;
    }
    t
}
const STATIC_LITLEN_LENS: [u8; NUM_LITLEN_SYMS] = make_static_litlen_lens();
const STATIC_OFFSET_LENS: [u8; NUM_OFFSET_SYMS] = [5u8; NUM_OFFSET_SYMS];

const REV8: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut x = i as u8;
        let mut r = 0u8;
        let mut k = 0;
        while k < 8 {
            r = (r << 1) | (x & 1);
            x >>= 1;
            k += 1;
        }
        t[i] = r;
        i += 1;
    }
    t
};

#[inline(always)]
fn reverse_u16(x: u32, len: u32) -> u32 {
    let lo = REV8[(x & 0xFF) as usize] as u32;
    let hi = REV8[((x >> 8) & 0xFF) as usize] as u32;
    ((lo << 8) | hi) >> (16 - len)
}

#[inline(always)]
const fn mask64(n: u32) -> u64 {
    if n >= 64 { u64::MAX } else { (1u64 << n) - 1 }
}

#[inline(always)]
fn small_mask(n: u32) -> u64 {
    (1u64 << n) - 1
}

#[inline(always)]
fn make_entry(results: &[u32], sym: usize, len: u32) -> u32 {
    let r = results[sym];
    if r & HUFFDEC_LITERAL != 0 {
        r.wrapping_add(len)
    } else {
        r.wrapping_add(len << 8).wrapping_add(len)
    }
}

/// Build a canonical Huffman lookup table.
fn build_decode_table(
    table: &mut [u32],
    lens: &[u8],
    table_bits: u32,
    results: &[u32],
    missing: Option<usize>,
) -> Result<(), ()> {
    let n = lens.len();
    let mut counts = [0u32; 16];
    for &l in lens {
        if l > 15 {
            return Err(());
        }
        counts[l as usize] += 1;
    }
    counts[0] = 0;
    let mut max_len = 15u32;
    while max_len > 0 && counts[max_len as usize] == 0 {
        max_len -= 1;
    }
    if max_len == 0 {
        if let Some(miss) = missing {
            let e = make_entry(results, miss, 1);
            table[..1usize << table_bits].fill(e);
            return Ok(());
        }
        return Err(());
    }
    let mut left: i64 = 1;
    for bits in 1..=max_len as usize {
        left <<= 1;
        left -= counts[bits] as i64;
        if left < 0 {
            return Err(());
        }
    }
    if left != 0 {
        if let Some(miss) = missing {
            if left == 1 && max_len == 1 && counts[1] == 1 {
                let sym = lens.iter().position(|&l| l == 1).ok_or(())?;
                let used_e = make_entry(results, sym, 1);
                let miss_e = make_entry(results, miss, 1);
                for pair in table[..1usize << table_bits].chunks_exact_mut(2) {
                    pair[0] = used_e;
                    pair[1] = miss_e;
                }
                return Ok(());
            }
        }
        return Err(());
    }
    let mut next_code = [0u32; 16];
    let mut code = 0u32;
    for bits in 1..=max_len as usize {
        code = (code + counts[bits - 1]) << 1;
        next_code[bits] = code;
    }
    let main_size = 1usize << table_bits;
    let main_mask = (main_size - 1) as u32;
    if max_len <= table_bits {
        for sym in 0..n {
            let l = lens[sym] as u32;
            if l == 0 {
                continue;
            }
            let c = next_code[l as usize];
            next_code[l as usize] += 1;
            let rev = reverse_u16(c, l);
            let e = make_entry(results, sym, l);
            let stride = 1u32 << l;
            let mut idx = rev;
            while (idx as usize) < main_size {
                table[idx as usize] = e;
                idx += stride;
            }
        }
        return Ok(());
    }
    if table_bits <= 8 {
        let mut max_rem = [0u8; 256];
        let mut starts = [0u32; 256];
        let mut long_rev = [0u32; NUM_LITLEN_SYMS];
        let mut long_len = [0u8; NUM_LITLEN_SYMS];
        let mut long_sym = [0u16; NUM_LITLEN_SYMS];
        let mut num_long = 0usize;
        for sym in 0..n {
            let l = lens[sym] as u32;
            if l == 0 {
                continue;
            }
            let c = next_code[l as usize];
            next_code[l as usize] += 1;
            let rev = reverse_u16(c, l);
            if l <= table_bits {
                let e = make_entry(results, sym, l);
                let stride = 1u32 << l;
                let mut idx = rev;
                while (idx as usize) < main_size {
                    table[idx as usize] = e;
                    idx += stride;
                }
            } else {
                let prefix = rev & main_mask;
                let rem = (l - table_bits) as u8;
                if rem > max_rem[prefix as usize] {
                    max_rem[prefix as usize] = rem;
                }
                long_rev[num_long] = rev;
                long_len[num_long] = l as u8;
                long_sym[num_long] = sym as u16;
                num_long += 1;
            }
        }
        if num_long > 0 {
            let mut cur_end = main_size as u32;
            for prefix in 0..main_size {
                let rem = max_rem[prefix];
                if rem != 0 {
                    let size = 1u32 << rem;
                    if cur_end as usize + size as usize > table.len() {
                        return Err(());
                    }
                    starts[prefix] = cur_end;
                    table[prefix] = (cur_end << 16)
                        | HUFFDEC_EXCEPTIONAL
                        | HUFFDEC_SUBTABLE_POINTER
                        | ((rem as u32) << 8)
                        | table_bits;
                    cur_end += size;
                }
            }
            for j in 0..num_long {
                let l = long_len[j] as u32;
                let sym = long_sym[j] as usize;
                let rev = long_rev[j];
                let prefix = (rev & main_mask) as usize;
                let rem = l - table_bits;
                let e = make_entry(results, sym, rem);
                let start = starts[prefix];
                let size = 1u32 << max_rem[prefix];
                let stride = 1u32 << rem;
                let mut idx = start + (rev >> table_bits);
                let end = start + size;
                while idx < end {
                    table[idx as usize] = e;
                    idx += stride;
                }
            }
        }
        return Ok(());
    }
    let mut long_codes = [(0u32, 0u32, 0u32, 0u16); NUM_LITLEN_SYMS];
    let mut num_long = 0usize;
    for sym in 0..n {
        let l = lens[sym] as u32;
        if l == 0 {
            continue;
        }
        let c = next_code[l as usize];
        next_code[l as usize] += 1;
        let rev = reverse_u16(c, l);
        if l <= table_bits {
            let e = make_entry(results, sym, l);
            let stride = 1u32 << l;
            let mut idx = rev;
            while (idx as usize) < main_size {
                table[idx as usize] = e;
                idx += stride;
            }
        } else {
            long_codes[num_long] = (rev & main_mask, rev, l, sym as u16);
            num_long += 1;
        }
    }
    if num_long > 0 {
        long_codes[..num_long].sort_unstable_by_key(|x| x.0);
        let mut cur_end = main_size as u32;
        let mut i = 0;
        while i < num_long {
            let prefix = long_codes[i].0;
            let mut j = i;
            let mut max_l = 0u32;
            while j < num_long && long_codes[j].0 == prefix {
                max_l = max_l.max(long_codes[j].2);
                j += 1;
            }
            let sub_bits = max_l - table_bits;
            let size = 1u32 << sub_bits;
            if cur_end as usize + size as usize > table.len() {
                return Err(());
            }
            let start = cur_end;
            table[prefix as usize] = (start << 16)
                | HUFFDEC_EXCEPTIONAL
                | HUFFDEC_SUBTABLE_POINTER
                | (sub_bits << 8)
                | table_bits;
            for &(_, rev, l, sym) in &long_codes[i..j] {
                let rem = l - table_bits;
                let e = make_entry(results, sym as usize, rem);
                let rem_rev = rev >> table_bits;
                let stride = 1u32 << rem;
                let mut idx = start + rem_rev;
                let end = start + size;
                while idx < end {
                    table[idx as usize] = e;
                    idx += stride;
                }
            }
            cur_end += size;
            i = j;
        }
    }
    Ok(())
}

#[inline(always)]
fn share_lens(lens: &[u8], range: std::ops::Range<usize>) -> u32 {
    let end = range.end.min(lens.len());
    let mut s = 0u32;
    for &l in lens.iter().take(end).skip(range.start) {
        if l != 0 {
            s += (1u32 << 15) >> l;
        }
    }
    s
}

#[inline(always)]
fn step_worth(litlen_lens: &[u8]) -> bool {
    let all = 1u32 << 15;
    // Blocks dominated by long matches are better handled by the symbol loop.
    share_lens(litlen_lens, 277..286) < all / 4
}

#[derive(Clone)]
pub struct Tables {
    litlen: [u32; LITLEN_TABLE_ENOUGH],
    offset: [u32; OFFSET_TABLE_ENOUGH],
    precode: [u32; PRECODE_TABLE_ENOUGH],
    step_bits: [u8; STEP_SIZE],
    steps: [u32; STEP_SIZE],
    lit_hi: [u16; 256],
    lit8: [u32; 512],
    litlen_mask: usize,
    use_fast8: bool,
    step_ready: bool,
    step_copy: usize,
    cached_off_lens: [u8; NUM_OFFSET_SYMS],
    cached_off_n: usize,
    cached_off_valid: bool,
    fixed_kind: u8,
}

impl Tables {
    pub fn new() -> Self {
        Self {
            litlen: [0; LITLEN_TABLE_ENOUGH],
            offset: [0; OFFSET_TABLE_ENOUGH],
            precode: [0; PRECODE_TABLE_ENOUGH],
            step_bits: [STEP_OTHER; STEP_SIZE],
            steps: [0; STEP_SIZE],
            lit_hi: [0; 256],
            lit8: [0x1_0000; 512],
            litlen_mask: (1 << LITLEN_TABLEBITS) - 1,
            use_fast8: false,
            step_ready: false,
            step_copy: COPY_SHORT,
            cached_off_lens: [0; NUM_OFFSET_SYMS],
            cached_off_n: 0,
            cached_off_valid: false,
            fixed_kind: 0,
        }
    }

    fn build_precode(&mut self, lens: &[u8]) -> Result<(), ()> {
        build_decode_table(
            &mut self.precode,
            lens,
            PRECODE_TABLEBITS,
            &PRECODE_RESULTS,
            None,
        )
    }

    fn build_litlen(&mut self, lens: &[u8], bits: u32) -> Result<(), ()> {
        self.litlen_mask = (1usize << bits) - 1;
        build_decode_table(&mut self.litlen, lens, bits, &LITLEN_RESULTS, Some(286))
    }

    fn build_offset(&mut self, lens: &[u8]) -> Result<(), ()> {
        if self.cached_off_valid
            && self.cached_off_n == lens.len()
            && self.cached_off_lens[..lens.len()] == *lens
        {
            return Ok(());
        }
        build_decode_table(
            &mut self.offset,
            lens,
            OFFSET_TABLEBITS,
            &OFFSET_RESULTS,
            Some(30),
        )?;
        self.cached_off_lens[..lens.len()].copy_from_slice(lens);
        self.cached_off_n = lens.len();
        self.cached_off_valid = true;
        Ok(())
    }

    #[inline]
    fn build_lit8(&mut self) {
        let mut t = [0x1_0000u32; 512];
        for i in 0..256 {
            let e = self.litlen[i];
            if e & HUFFDEC_LITERAL != 0 && (e & 0xFF) == 8 {
                let sym = ((e >> 8) & 0xFF) as u32;
                t[i] = sym;
                t[256 + i] = sym << 8;
            }
        }
        self.lit8 = t;
    }

    fn choose_copy(litlen_lens: &[u8]) -> usize {
        if litlen_lens.len() == NUM_LITLEN_SYMS {
            return COPY_SHORT;
        }
        let all = 1u32 << 15;
        if share_lens(litlen_lens, 273..277) >= all / 32 {
            COPY_LONGEST
        } else if share_lens(litlen_lens, 268..273) >= all / 32 {
            COPY_LONG
        } else {
            COPY_SHORT
        }
    }

    fn build_steps(&mut self, litlen_lens: &[u8], offset_lens: &[u8]) {
        const K: usize = STEP_BITS as usize;
        const MASK: usize = STEP_MASK;
        const LONGEST: usize = COPY_LONGEST;

        let copy = Self::choose_copy(litlen_lens);
        let fast8 = self.use_fast8;
        self.step_copy = copy;
        let max_copy = copy;

        let n = litlen_lens.len();
        let mut counts = [0u32; 16];
        for &l in litlen_lens {
            counts[l as usize & 15] += 1;
        }
        let mut sorted = [0u16; NUM_LITLEN_SYMS];
        let mut sort_pos = [0usize; 16];
        let mut acc = 0usize;
        for len in 1..=15usize {
            sort_pos[len] = acc;
            acc += counts[len] as usize;
        }
        let so = acc.min(sorted.len());
        for sym in 0..n.min(sorted.len()) {
            let l = litlen_lens[sym] as usize;
            if l != 0 && l < 16 {
                sorted[sort_pos[l]] = sym as u16;
                sort_pos[l] += 1;
            }
        }

        let mut off_counts = [0u32; 16];
        for &l in offset_lens {
            off_counts[l as usize & 15] += 1;
        }
        off_counts[0] = 0;
        let mut off_next = [0u32; 16];
        let mut oc = 0u32;
        for bits in 1..=15usize {
            oc = (oc + off_counts[bits - 1]) << 1;
            off_next[bits] = oc;
        }
        let mut offsets = [(0u16, 0u32); NUM_OFFSET_SYMS];
        let mut offsets_to = [0usize; 16];
        let mut oi = 0usize;
        for len in 1..=15usize {
            for sym in 0..offset_lens.len() {
                if offset_lens[sym] as usize == len {
                    let c = off_next[len];
                    off_next[len] += 1;
                    offsets[oi] = (reverse_u16(c, len as u32) as u16, OFFSET_RESULTS[sym]);
                    oi += 1;
                }
            }
            offsets_to[len] = oi;
        }

        self.step_bits = [0; STEP_SIZE];
        self.steps = [0; STEP_SIZE];
        self.lit_hi = [0; 256];
        self.step_bits[0] = STEP_OTHER;
        self.step_ready = true;

        let mut literals = [0u32; 256];
        let mut literals_to = [0usize; 16];
        let mut num_literals = 0usize;
        let mut lengths = [[0u32; LONGEST]; K];
        let mut num_lengths = [0usize; K];
        let mut no_literal = 0usize;
        let mut first = [0u32; 16];

        let mut code = 0u32;
        let mut sorted_idx = 0usize;

        for total in 1..=K {
            let half = 1usize << (total - 1);
            self.step_bits.copy_within(0..half, half);
            self.steps.copy_within(0..half, half);
            code <<= 1;
            first[total] = code;

            while sorted_idx < so {
                let sym = sorted[sorted_idx] as usize;
                if litlen_lens[sym] as usize != total {
                    break;
                }
                let codeword = reverse_u16(code, total as u32);
                code += 1;
                sorted_idx += 1;
                let codeword_usize = codeword as usize;
                match sym {
                    0..=255 => {
                        if total != 8 || !fast8 {
                            let word = (1u32 << 8)
                                | (1u32 << 16)
                                | ((total as u32) << 24)
                                | sym as u32;
                            self.put(codeword_usize, total as u8, word);
                        }
                        if total <= 8 {
                            let hi = (sym as u16) << 8;
                            let ext_count = 1usize << (8 - total);
                            for ext in 0..ext_count {
                                self.lit_hi[codeword_usize | (ext << total)] = hi;
                            }
                        }
                        literals[num_literals & 255] =
                            codeword | ((sym as u32) << 16);
                        num_literals += 1;
                    }
                    257..=285 => {
                        let result = LITLEN_RESULTS[sym];
                        let extra_bits = (result & 0xFF) as usize;
                        let used = total + extra_bits;
                        let base = (result >> 16) as usize;
                        let word = (base as u32) | ((total as u32) << 24);
                        self.put(
                            codeword_usize,
                            (STEP_LENGTH_ONLY as usize + used) as u8,
                            word,
                        );
                        if used < K {
                            let end = (base + (1 << extra_bits)).min(max_copy + 1);
                            for length in base..end {
                                let val = length - base;
                                let head = codeword
                                    | ((length as u32) << 16)
                                    | ((val as u32) << total);
                                let slot = &mut num_lengths[used];
                                if *slot < LONGEST {
                                    lengths[used][*slot] = head;
                                }
                                *slot += 1;
                            }
                        }
                    }
                    _ => {
                        self.put(codeword_usize, STEP_OTHER, 0);
                    }
                }
            }
            literals_to[total] = num_literals;
            if num_literals == 0 {
                no_literal = total;
            }

            for len in no_literal + 1..total.saturating_sub(no_literal) {
                if (len == 8 && fast8) || total - len > 8 {
                    continue;
                }
                let h_start = literals_to[len - 1];
                let h_end = literals_to[len].min(literals.len());
                let t_start = literals_to[total - len - 1];
                let t_end = literals_to[total - len].min(literals.len());
                if h_start >= h_end || t_start >= t_end {
                    continue;
                }
                let word = (1u32 << 8) | (2u32 << 16) | ((len as u32) << 24);
                let nh = h_end - h_start;
                let mut head_cw = [0u16; 256];
                let mut head_word = [0u32; 256];
                for i in 0..nh {
                    let head = literals[h_start + i];
                    head_cw[i] = (head as u16) & (MASK as u16);
                    head_word[i] = word | (head >> 16);
                }
                for &tail in &literals[t_start..t_end] {
                    let tail_slot = ((tail as usize) & MASK) << len;
                    for i in 0..nh {
                        let idx = (head_cw[i] as usize) | tail_slot;
                        self.step_bits[idx] = total as u8;
                        self.steps[idx] = head_word[i];
                    }
                }
            }

            if total >= 2 {
                for used in 1..total {
                    let nl = num_lengths[used].min(LONGEST);
                    if nl == 0 {
                        continue;
                    }
                    let off_len = total - used;
                    if off_len > 15 {
                        continue;
                    }
                    let start = offsets_to[off_len - 1];
                    let end = offsets_to[off_len];
                    if start >= end {
                        continue;
                    }
                    for &(tail, result) in &offsets[start..end] {
                        let base = (result >> 16) as usize;
                        let extra_bits = (result & 0xFF) as usize;
                        let bits = total as u32 + extra_bits as u32;
                        if bits > MAX_STEP_BITS {
                            continue;
                        }
                        let word = (base as u32)
                            | ((total as u32) << 24)
                            | 0x8000_0000;
                        for &head in &lengths[used][..nl] {
                            let length = (head >> 16) as usize;
                            if base != 0 && length <= base {
                                let slot = (head as usize) | ((tail as usize) << used);
                                self.put(
                                    slot,
                                    STEP_MATCH_MARK + bits as u8 - 1,
                                    word | (head & 0xFFFF_0000),
                                );
                            }
                        }
                    }
                }
            }
        }

        for len in no_literal + 1..K {
            if len == 8 && fast8 {
                continue;
            }
            let h_start = literals_to[len - 1];
            let h_end = literals_to[len].min(literals.len());
            if h_start >= h_end {
                continue;
            }
            let left = K - len;
            for second in left + 1..=K.min(8) {
                let count = literals_to[second].saturating_sub(literals_to[second - 1]);
                if count == 0 {
                    continue;
                }
                let cut = (second - left) as u32;
                let from = (first[second] + (1u32 << cut) - 1) >> cut;
                let to = (first[second] + count as u32) >> cut;
                let total = (len + second) as u32;
                if total > MAX_STEP_BITS {
                    continue;
                }
                let word = (1u32 << 8) | (2u32 << 16) | ((len as u32) << 24);
                let nh = h_end - h_start;
                let mut head_cw = [0u16; 256];
                let mut head_word = [0u32; 256];
                for i in 0..nh {
                    let head = literals[h_start + i];
                    head_cw[i] = (head as u16) & (MASK as u16);
                    head_word[i] = word | (head >> 16);
                }
                for start in from..to {
                    let tail = (reverse_u16(start, left as u32) << len) as usize;
                    for i in 0..nh {
                        let idx = ((head_cw[i] as usize) | tail) & MASK;
                        self.step_bits[idx] = total as u8;
                        self.steps[idx] = head_word[i];
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn put(&mut self, slot: usize, bits: u8, word: u32) {
        let idx = slot & STEP_MASK;
        self.step_bits[idx] = bits;
        self.steps[idx] = word;
    }
}

impl Default for Tables {
    fn default() -> Self {
        Self::new()
    }
}

struct BitState {
    in_pos: usize,
    buf: u64,
    bitcnt: u32,
    pad_bits: u32,
}

impl BitState {
    fn new() -> Self {
        Self {
            in_pos: 0,
            buf: 0,
            bitcnt: 0,
            pad_bits: 0,
        }
    }

    #[inline]
    fn ensure_pad(&mut self, input: &[u8], n: u32) {
        while self.bitcnt < n {
            let b = if self.in_pos < input.len() {
                let b = input[self.in_pos];
                self.in_pos += 1;
                b
            } else {
                self.pad_bits += 8;
                0
            };
            self.buf |= (b as u64) << self.bitcnt;
            self.bitcnt += 8;
        }
    }

    #[inline]
    fn consume(&mut self, n: u32) -> Result<(), Error> {
        if n > self.bitcnt - self.pad_bits {
            return Err(Error::Truncated);
        }
        self.buf >>= n;
        self.bitcnt -= n;
        Ok(())
    }

    #[inline]
    fn bit_pos(&self) -> usize {
        self.in_pos * 8 - (self.bitcnt - self.pad_bits) as usize
    }

    #[inline]
    fn peek(&self, n: u32) -> usize {
        (self.buf & mask64(n)) as usize
    }
}

fn decompress_raw_with_tables(
    t: &mut Tables,
    input: &[u8],
    output: &mut [u8],
) -> Result<DecodeResult, Error> {
    let mut bits = BitState::new();
    let mut out_pos = 0usize;


        'blocks: loop {
            bits.ensure_pad(input, 3);
            let header = bits.buf & 7;
            let final_block = header & 1 != 0;
            let btype = (header >> 1) & 3;
            bits.consume(3)?;

            match btype {
                0 => {
                    let bitpos = bits.bit_pos();
                    let bytepos = (bitpos + 7) / 8;
                    bits.in_pos = bytepos;
                    bits.buf = 0;
                    bits.bitcnt = 0;
                    bits.pad_bits = 0;
                    if bits.in_pos + 4 > input.len() {
                        return Err(Error::Truncated);
                    }
                    let len = u16::from_le_bytes([input[bits.in_pos], input[bits.in_pos + 1]]);
                    let nlen =
                        u16::from_le_bytes([input[bits.in_pos + 2], input[bits.in_pos + 3]]);
                    if len != !nlen {
                        return Err(Error::BadData);
                    }
                    bits.in_pos += 4;
                    let len = len as usize;
                    if bits.in_pos + len > input.len() {
                        return Err(Error::Truncated);
                    }
                    if out_pos + len > output.len() {
                        return Err(Error::OutputTooSmall);
                    }
                    output[out_pos..out_pos + len]
                        .copy_from_slice(&input[bits.in_pos..bits.in_pos + len]);
                    bits.in_pos += len;
                    out_pos += len;
                    if final_block {
                        break 'blocks;
                    }
                    continue;
                }
                1 => {
                    let input_left = input.len().saturating_sub(bits.in_pos);
                    let out_left = output.len().saturating_sub(out_pos);
                    let use_steps =
                        input_left >= 256 && out_left >= 256 && step_worth(&STATIC_LITLEN_LENS);
                    let want = if use_steps { 1 } else { 2 };
                    if t.fixed_kind != want {
                        t.use_fast8 = false;
                        t.build_litlen(&STATIC_LITLEN_LENS, if use_steps { 8 } else { 11 })
                            .map_err(|_| Error::BadData)?;
                        t.build_offset(&STATIC_OFFSET_LENS)
                            .map_err(|_| Error::BadData)?;
                        if use_steps {
                            t.build_steps(&STATIC_LITLEN_LENS, &STATIC_OFFSET_LENS);
                        } else {
                            t.step_ready = false;
                        }
                        t.fixed_kind = want;
                    }
                }
                2 => {
                    bits.ensure_pad(input, 14);
                    let hdr = bits.buf;
                    let hlit = (hdr & 31) as usize + 257;
                    let hdist = ((hdr >> 5) & 31) as usize + 1;
                    let hclen = ((hdr >> 10) & 15) as usize + 4;
                    bits.consume(14)?;
                    if hlit > 286 || hdist > 30 {
                        return Err(Error::BadData);
                    }
                    let mut precode_lens = [0u8; NUM_PRECODE_SYMS];
                    for i in 0..hclen {
                        bits.ensure_pad(input, 3);
                        precode_lens[PRECODE_LENS_PERMUTATION[i] as usize] =
                            (bits.buf & 7) as u8;
                        bits.consume(3)?;
                    }
                    t.build_precode(&precode_lens).map_err(|_| Error::BadData)?;
                    let total_lens = hlit + hdist;
                    let mut lens = [0u8; NUM_LITLEN_SYMS + NUM_OFFSET_SYMS + 138];
                    let mut i = 0usize;
                    let mut prev = 0u8;
                    while i < total_lens {
                        bits.ensure_pad(input, 14);
                        let entry = t.precode[(bits.buf & 0x7F) as usize];
                        let saved = bits.buf;
                        let code_len = (entry >> 8) & 0xF;
                        let total = entry & 0xFF;
                        let sym = (entry >> 16) as u8;
                        bits.consume(total)?;
                        let extra = ((saved & mask64(total)) >> code_len) as usize;
                        if sym < 16 {
                            if i >= total_lens {
                                return Err(Error::BadData);
                            }
                            lens[i] = sym;
                            prev = sym;
                            i += 1;
                        } else {
                            let (val, repeat) = match sym {
                                16 => {
                                    if i == 0 {
                                        return Err(Error::BadData);
                                    }
                                    (prev, 3 + extra)
                                }
                                17 => (0, 3 + extra),
                                18 => (0, 11 + extra),
                                _ => return Err(Error::BadData),
                            };
                            if i + repeat > total_lens {
                                return Err(Error::BadData);
                            }
                            for _ in 0..repeat {
                                lens[i] = val;
                                i += 1;
                            }
                            prev = val;
                        }
                    }
                    if lens[256] == 0 {
                        return Err(Error::BadData);
                    }
                    let (litlen_lens, offset_lens) = lens.split_at(hlit);
                    let offset_lens = &offset_lens[..hdist];
                    let input_left = input.len().saturating_sub(bits.in_pos);
                    let out_left = output.len().saturating_sub(out_pos);
                    t.fixed_kind = 0;
                    let lit8_count = litlen_lens.iter().take(256).filter(|&&l| l == 8).count();
                    let use_fast8 = lit8_count >= 192;
                    let use_steps = !use_fast8
                        && input_left >= 256
                        && out_left >= 256
                        && step_worth(litlen_lens);
                    t.use_fast8 = use_fast8;
                    t.build_litlen(litlen_lens, if use_fast8 { 9 } else if use_steps { 8 } else { 11 })
                        .map_err(|_| Error::BadData)?;
                    t.build_offset(offset_lens).map_err(|_| Error::BadData)?;
                    if use_fast8 {
                        t.build_lit8();
                        t.step_ready = false;
                    } else if use_steps {
                        t.build_steps(litlen_lens, offset_lens);
                    } else {
                        t.step_ready = false;
                    }
                }
                _ => return Err(Error::BadData),
            }

            let mut fast_done = false;
            if input.len().saturating_sub(bits.in_pos) >= IN_MARGIN
                && output.len().saturating_sub(out_pos) >= OUT_MARGIN
            {
                let exit = unsafe { fast_dispatch(input, output, &mut bits, &mut out_pos, t) };
                let bc = bits.bitcnt;
                bits.buf &= mask64(bc);
                match exit {
                    FastExit::EndOfBlock => fast_done = true,
                    FastExit::BadData => return Err(Error::BadData),
                    FastExit::Margin => {}
                }
            }
            if fast_done {
                if final_block {
                    break 'blocks;
                }
                continue;
            }

            let litlen = &t.litlen;
            let offset = &t.offset;
            let litlen_mask = t.litlen_mask;
            loop {
                bits.ensure_pad(input, 20);
                let mut entry = litlen[(bits.buf as usize) & litlen_mask];
                if entry & (HUFFDEC_LITERAL | HUFFDEC_SUBTABLE_POINTER)
                    == HUFFDEC_SUBTABLE_POINTER
                {
                    bits.consume(entry & 0xFF)?;
                    let sub_bits = (entry >> 8) & 0x3F;
                    let sub_idx = (entry >> 16) as usize + bits.peek(sub_bits);
                    entry = litlen[sub_idx];
                }
                let saved = bits.buf;
                let total = entry & 0xFF;
                bits.consume(total)?;
                if entry & HUFFDEC_LITERAL != 0 {
                    if out_pos >= output.len() {
                        return Err(Error::OutputTooSmall);
                    }
                    output[out_pos] = (entry >> 8) as u8;
                    out_pos += 1;
                    continue;
                }
                if entry & HUFFDEC_EXCEPTIONAL != 0 {
                    if entry & HUFFDEC_END_OF_BLOCK != 0 {
                        if entry & HUFFDEC_INVALID != 0 {
                            return Err(Error::BadData);
                        }
                        break;
                    }
                    return Err(Error::BadData);
                }
                let length = ((entry >> 16) as usize)
                    + (((saved & mask64(total)) >> ((entry >> 8) & 0xF)) as usize);

                bits.ensure_pad(input, 28);
                let mut oentry = offset[(bits.buf as usize) & 0xFF];
                if oentry & HUFFDEC_SUBTABLE_POINTER != 0 {
                    bits.consume(oentry & 0xFF)?;
                    let sub_bits = (oentry >> 8) & 0x3F;
                    let sub_idx = (oentry >> 16) as usize + bits.peek(sub_bits);
                    oentry = offset[sub_idx];
                }
                let osaved = bits.buf;
                let ototal = oentry & 0xFF;
                bits.consume(ototal)?;
                let offset_val = ((oentry >> 16) as usize)
                    + (((osaved & mask64(ototal)) >> ((oentry >> 8) & 0xF)) as usize);
                if offset_val == 0 || offset_val > out_pos {
                    return Err(Error::BadData);
                }
                if out_pos + length > output.len() {
                    return Err(Error::OutputTooSmall);
                }
                copy_match_slow(&mut output[..], out_pos, offset_val, length);
                out_pos += length;
            }
            if final_block {
                break 'blocks;
            }
        }
        let bitpos = bits.bit_pos();
        let consumed = (bitpos + 7) / 8;
        Ok(DecodeResult {
            consumed,
            produced: out_pos,
        })
}

fn copy_match_slow(output: &mut [u8], dst: usize, offset: usize, length: usize) {
    if offset >= length {
        output.copy_within(dst - offset..dst - offset + length, dst);
    } else {
        for i in 0..length {
            output[dst + i] = output[dst + i - offset];
        }
    }
}

const IN_MARGIN: usize = 96;
const OUT_MARGIN: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FastExit {
    Margin,
    EndOfBlock,
    BadData,
}

/// Fast symbol-at-a-time loop with short literal-run batching.
#[inline(always)]
unsafe fn fast_symbol_loop(
    input: &[u8],
    output: &mut [u8],
    bits: &mut BitState,
    out_pos: &mut usize,
    tables: &Tables,
) -> FastExit {
    let mut ip = bits.in_pos;
    let mut bb = bits.buf;
    let mut used = !bits.bitcnt;
    let mut op = *out_pos;
    let in_ptr = input.as_ptr();
    let in_limit = input.len() - IN_MARGIN;
    let out_ptr = output.as_mut_ptr();
    let out_limit = output.len() - OUT_MARGIN;
    let litlen_ptr = tables.litlen.as_ptr();
    let offset_ptr = tables.offset.as_ptr();

    macro_rules! refill {
        () => {{
            let word = (in_ptr.add(ip) as *const u64).read_unaligned();
            bb |= word << ((!used) & 63);
            ip += ((used >> 3) & 7) as usize;
            used &= 7;
        }};
    }
    macro_rules! decode_offset {
        () => {{
            let mut oe = *offset_ptr.add((bb as usize) & 0xFF);
            if oe & HUFFDEC_SUBTABLE_POINTER != 0 {
                let primary = (oe & 0xFF) as u32;
                bb >>= primary;
                used = used.wrapping_add(primary);
                let sub_bits = (oe >> 8) & 0x3F;
                let sub_idx = (oe >> 16) as usize + ((bb as usize) & ((1usize << sub_bits) - 1));
                oe = *offset_ptr.add(sub_idx);
            }
            let osaved = bb;
            let ototal = oe & 0xFF;
            bb >>= ototal;
            used = used.wrapping_add(ototal);
            ((oe >> 16) as usize)
                + (((osaved & small_mask(ototal)) >> ((oe >> 8) & 0xF)) as usize)
        }};
    }
    let exit = 'outer: loop {
        if ip > in_limit || op > out_limit {
            break 'outer FastExit::Margin;
        }
        refill!();
        let mut lit_count = 0u32;
        loop {
            let mut entry =
                *litlen_ptr.add((bb as usize) & ((1usize << LITLEN_TABLEBITS) - 1));
            if entry & (HUFFDEC_LITERAL | HUFFDEC_SUBTABLE_POINTER)
                == HUFFDEC_SUBTABLE_POINTER
            {
                let primary = (entry & 0xFF) as u32;
                bb >>= primary;
                used = used.wrapping_add(primary);
                let sub_bits = (entry >> 8) & 0x3F;
                let sub_idx =
                    (entry >> 16) as usize + ((bb as usize) & ((1usize << sub_bits) - 1));
                entry = *litlen_ptr.add(sub_idx);
            }
            if entry & HUFFDEC_LITERAL != 0 {
                let total = entry & 0xFF;
                bb >>= total;
                used = used.wrapping_add(total);
                *out_ptr.add(op) = (entry >> 8) as u8;
                op += 1;
                lit_count += 1;
                if lit_count >= 3 {
                    continue 'outer;
                }
                continue;
            }
            let saved = bb;
            let total = entry & 0xFF;
            bb >>= total;
            used = used.wrapping_add(total);
            if entry & HUFFDEC_EXCEPTIONAL != 0 {
                if entry & HUFFDEC_INVALID != 0 {
                    break 'outer FastExit::BadData;
                }
                break 'outer FastExit::EndOfBlock;
            }
            let length = ((entry >> 16) as usize)
                + (((saved & small_mask(total)) >> ((entry >> 8) & 0xF)) as usize);
            if lit_count != 0 {
                refill!();
            }
            let offset_val = decode_offset!();
            if offset_val == 0 || offset_val > op {
                break 'outer FastExit::BadData;
            }
            copy_match_dispatch(out_ptr, op, offset_val, length);
            op += length;
            continue 'outer;
        }
    };
    bits.in_pos = ip;
    bits.buf = bb;
    bits.bitcnt = (!used) & 63;
    *out_pos = op;
    exit
}

/// Step loop for blocks without the 8-bit literal fast path.
#[inline(always)]
unsafe fn fast_loop_no_fast8<const COPY: usize>(
    input: &[u8],
    output: &mut [u8],
    bits: &mut BitState,
    out_pos: &mut usize,
    tables: &Tables,
) -> FastExit {
    let in_base = input.as_ptr();
    let mut ip = in_base.add(bits.in_pos);
    let in_limit = in_base.add(input.len() - IN_MARGIN);
    let mut bb = bits.buf;
    let mut used = !bits.bitcnt;
    let out_base = output.as_mut_ptr();
    let out_limit = out_base.add(output.len() - OUT_MARGIN);
    let mut op_ptr = out_base.add(*out_pos);
    let bits_ptr = tables.step_bits.as_ptr();
    let steps_ptr = tables.steps.as_ptr();
    let lit_hi_ptr = tables.lit_hi.as_ptr();
    let litlen_ptr = tables.litlen.as_ptr();
    let offset_ptr = tables.offset.as_ptr();
    let litlen_mask = tables.litlen_mask;

    macro_rules! refill {
        () => {{
            let word = (ip as *const u64).read_unaligned();
            bb |= word << ((!used) & 63);
            ip = ip.add(((used >> 3) & 7) as usize);
            used &= 7;
        }};
    }
    macro_rules! decode_offset {
        () => {{
            let mut oe = *offset_ptr.add((bb as usize) & 0xFF);
            if oe & HUFFDEC_SUBTABLE_POINTER != 0 {
                let primary = (oe & 0xFF) as u32;
                bb >>= primary;
                used = used.wrapping_add(primary);
                let sub_bits = (oe >> 8) & 0x3F;
                let sub_idx =
                    (oe >> 16) as usize + ((bb as usize) & ((1usize << sub_bits) - 1));
                oe = *offset_ptr.add(sub_idx);
            }
            let osaved = bb;
            let ototal = oe & 0xFF;
            bb >>= ototal;
            used = used.wrapping_add(ototal);
            ((oe >> 16) as usize)
                + (((osaved & small_mask(ototal)) >> ((oe >> 8) & 0xF)) as usize)
        }};
    }
    let exit = 'outer: loop {
        if (ip > in_limit) | (op_ptr > out_limit) {
            break 'outer FastExit::Margin;
        }
        refill!();
        let mut step_i = 0;
        loop {
            let idx = (bb as usize) & STEP_MASK;
            let marker = *bits_ptr.add(idx);
            if marker >= STEP_MATCH_MARK {
                refill!();
                let op = op_ptr.offset_from(out_base) as usize;
                if marker < STEP_LENGTH_ONLY {
                    let nbits = (marker - STEP_MATCH_MARK + 1) as u32;
                    let step = *steps_ptr.add(idx);
                    let saved = bb;
                    bb >>= nbits;
                    used = used.wrapping_add(nbits);
                    let shift = (step >> 24) & 0x3F;
                    let extra = ((saved & small_mask(nbits)) >> shift) as usize;
                    let offset_val = (step & 0xFFFF) as usize + extra;
                    if offset_val == 0 || offset_val > op {
                        break 'outer FastExit::BadData;
                    }
                    let src_ptr = out_base.add(op - offset_val);
                    let dst_ptr = op_ptr;
                    let c0 = (src_ptr as *const u128).read_unaligned();
                    (dst_ptr as *mut u128).write_unaligned(c0);
                    if COPY > 16 {
                        let c1 = (src_ptr.add(16) as *const u128).read_unaligned();
                        (dst_ptr.add(16) as *mut u128).write_unaligned(c1);
                    }
                    if COPY > 32 {
                        let c2 = (src_ptr.add(32) as *const u128).read_unaligned();
                        let c3 = (src_ptr.add(48) as *const u128).read_unaligned();
                        (dst_ptr.add(32) as *mut u128).write_unaligned(c2);
                        (dst_ptr.add(48) as *mut u128).write_unaligned(c3);
                    }
                    op_ptr = op_ptr.add((step >> 16) as u8 as usize);
                    continue 'outer;
                }
                if marker < STEP_OTHER {
                    let step = *steps_ptr.add(idx);
                    let consumed = (marker - STEP_LENGTH_ONLY) as u32;
                    let saved = bb;
                    bb >>= consumed;
                    used = used.wrapping_add(consumed);
                    let shift = (step >> 24) & 0x3F;
                    let length = (step & 0xFFFF) as usize
                        + (((saved & small_mask(consumed)) >> shift) as usize);
                    let offset_val = decode_offset!();
                    if offset_val == 0 || offset_val > op {
                        break 'outer FastExit::BadData;
                    }
                    copy_match_dispatch(out_base, op, offset_val, length);
                    op_ptr = op_ptr.add(length);
                    continue 'outer;
                }
                let mut entry = *litlen_ptr.add((bb as usize) & litlen_mask);
                if entry & (HUFFDEC_LITERAL | HUFFDEC_SUBTABLE_POINTER)
                    == HUFFDEC_SUBTABLE_POINTER
                {
                    let primary = (entry & 0xFF) as u32;
                    bb >>= primary;
                    used = used.wrapping_add(primary);
                    let sub_bits = (entry >> 8) & 0x3F;
                    let sub_idx =
                        (entry >> 16) as usize + ((bb as usize) & ((1usize << sub_bits) - 1));
                    entry = *litlen_ptr.add(sub_idx);
                }
                let saved = bb;
                let total = entry & 0xFF;
                bb >>= total;
                used = used.wrapping_add(total);
                if entry & HUFFDEC_LITERAL != 0 {
                    *op_ptr = (entry >> 8) as u8;
                    op_ptr = op_ptr.add(1);
                    continue 'outer;
                }
                if entry & HUFFDEC_EXCEPTIONAL != 0 {
                    if entry & HUFFDEC_INVALID != 0 {
                        break 'outer FastExit::BadData;
                    }
                    break 'outer FastExit::EndOfBlock;
                }
                let length = ((entry >> 16) as usize)
                    + (((saved & small_mask(total)) >> ((entry >> 8) & 0xF)) as usize);
                let offset_val = decode_offset!();
                if offset_val == 0 || offset_val > op {
                    break 'outer FastExit::BadData;
                }
                copy_match_dispatch(out_base, op, offset_val, length);
                op_ptr = op_ptr.add(length);
                continue 'outer;
            }
            let nbits = marker as u32;
            let step = *steps_ptr.add(idx);
            let shift = step >> 24;
            let sec_idx = ((bb >> shift) as usize) & 0xFF;
            bb >>= nbits;
            used = used.wrapping_add(nbits);
            let outlen = ((step >> 16) & 0xFF) as usize;
            let lit1 = (step & 0xFF) as u16;
            let hi = *lit_hi_ptr.add(sec_idx);
            (op_ptr as *mut u16).write_unaligned(lit1 | hi);
            op_ptr = op_ptr.add(outlen);
            step_i += 1;
            if step_i >= 2 {
                break;
            }
        }
    };
    bits.in_pos = ip.offset_from(in_base) as usize;
    bits.buf = bb;
    bits.bitcnt = (!used) & 63;
    *out_pos = op_ptr.offset_from(out_base) as usize;
    exit
}

#[inline(always)]
unsafe fn fast_loop_fast8(
    input: &[u8],
    output: &mut [u8],
    bits: &mut BitState,
    out_pos: &mut usize,
    tables: &Tables,
) -> FastExit {
    let in_base = input.as_ptr();
    let mut ip = in_base.add(bits.in_pos);
    let in_limit = in_base.add(input.len() - IN_MARGIN);
    let mut bb = bits.buf;
    let mut used = !bits.bitcnt;
    let out_base = output.as_mut_ptr();
    let out_limit = out_base.add(output.len() - OUT_MARGIN);
    let mut op_ptr = out_base.add(*out_pos);
    let lit8_ptr = tables.lit8.as_ptr();
    let litlen_ptr = tables.litlen.as_ptr();
    let offset_ptr = tables.offset.as_ptr();
    let litlen_mask = tables.litlen_mask;
    macro_rules! refill { () => {{
        let word = (ip as *const u64).read_unaligned();
        bb |= word << ((!used) & 63);
        ip = ip.add(((used >> 3) & 7) as usize);
        used &= 7;
    }}; }
    macro_rules! decode_offset { () => {{
        let mut oe = *offset_ptr.add((bb as usize) & 0xFF);
        if oe & HUFFDEC_SUBTABLE_POINTER != 0 {
            let primary = (oe & 0xFF) as u32;
            bb >>= primary; used = used.wrapping_add(primary);
            let sub_bits = (oe >> 8) & 0x3F;
            let sub_idx = (oe >> 16) as usize + ((bb as usize) & ((1usize << sub_bits) - 1));
            oe = *offset_ptr.add(sub_idx);
        }
        let osaved = bb;
        let ototal = oe & 0xFF;
        bb >>= ototal; used = used.wrapping_add(ototal);
        ((oe >> 16) as usize) + (((osaved & small_mask(ototal)) >> ((oe >> 8) & 0xF)) as usize)
    }}; }
    let exit = 'outer: loop {
        if (ip > in_limit) | (op_ptr > out_limit) { break 'outer FastExit::Margin; }
        refill!();
        let mut units = 0u32;
        let mut single = false;
        let mut need_event = false;
        while units < 3 {
            let low2 = bb as usize;
            let v0 = *lit8_ptr.add(low2 & 0xFF);
            let v1 = *lit8_ptr.add(256 + ((low2 >> 8) & 0xFF));
            let pair = v0 | v1;
            if pair < 0x1_0000 {
                (op_ptr as *mut u16).write_unaligned(pair as u16);
                op_ptr = op_ptr.add(2);
                bb >>= 16;
                used = used.wrapping_add(16);
                units += 1;
                continue;
            }
            if v0 < 0x1_0000 {
                *op_ptr = v0 as u8;
                op_ptr = op_ptr.add(1);
                bb >>= 8;
                used = used.wrapping_add(8);
                single = true;
            }
            need_event = true;
            break;
        }
        if !need_event {
            let v6 = *lit8_ptr.add((bb as usize) & 0xFF);
            if v6 < 0x1_0000 {
                *op_ptr = v6 as u8;
                op_ptr = op_ptr.add(1);
                bb >>= 8;
                used = used.wrapping_add(8);
                continue 'outer;
            }
            refill!();
        } else if units > 0 || single {
            refill!();
        }
        let mut entry = *litlen_ptr.add((bb as usize) & litlen_mask);
        if entry & (HUFFDEC_LITERAL | HUFFDEC_SUBTABLE_POINTER) == HUFFDEC_SUBTABLE_POINTER {
            let primary = (entry & 0xFF) as u32;
            bb >>= primary; used = used.wrapping_add(primary);
            let sub_bits = (entry >> 8) & 0x3F;
            let sub_idx = (entry >> 16) as usize + ((bb as usize) & ((1usize << sub_bits) - 1));
            entry = *litlen_ptr.add(sub_idx);
        }
        let saved = bb;
        let total = entry & 0xFF;
        bb >>= total; used = used.wrapping_add(total);
        if entry & HUFFDEC_LITERAL != 0 {
            *op_ptr = (entry >> 8) as u8; op_ptr = op_ptr.add(1); continue 'outer;
        }
        if entry & HUFFDEC_EXCEPTIONAL != 0 {
            if entry & HUFFDEC_INVALID != 0 { break 'outer FastExit::BadData; }
            break 'outer FastExit::EndOfBlock;
        }
        let length = ((entry >> 16) as usize) + (((saved & small_mask(total)) >> ((entry >> 8) & 0xF)) as usize);
        let offset_val = decode_offset!();
        let op = op_ptr.offset_from(out_base) as usize;
        if offset_val == 0 || offset_val > op { break 'outer FastExit::BadData; }
        copy_match_dispatch(out_base, op, offset_val, length);
        op_ptr = op_ptr.add(length);
        continue 'outer;
    };
    bits.in_pos = ip.offset_from(in_base) as usize;
    bits.buf = bb; bits.bitcnt = (!used) & 63;
    *out_pos = op_ptr.offset_from(out_base) as usize;
    exit
}

unsafe fn fast_dispatch(
    input: &[u8],
    output: &mut [u8],
    bits: &mut BitState,
    out_pos: &mut usize,
    tables: &Tables,
) -> FastExit {
    if tables.use_fast8 {
        return fast_loop_fast8(input, output, bits, out_pos, tables);
    }
    if !tables.step_ready {
        return fast_symbol_loop(input, output, bits, out_pos, tables);
    }
    if tables.step_copy == 32 {
        fast_loop_no_fast8::<32>(input, output, bits, out_pos, tables)
    } else if tables.step_copy == 64 {
        fast_loop_no_fast8::<64>(input, output, bits, out_pos, tables)
    } else {
        fast_loop_no_fast8::<16>(input, output, bits, out_pos, tables)
    }
}

#[inline(always)]
unsafe fn copy_match_258(out_ptr: *mut u8, pos: usize, offset: usize) {
    let s = out_ptr.add(pos - offset);
    let d = out_ptr.add(pos);
    macro_rules! copy64 {
        ($off:expr) => {{
            let a = (s.add($off) as *const u128).read_unaligned();
            let b = (s.add($off + 16) as *const u128).read_unaligned();
            let c = (s.add($off + 32) as *const u128).read_unaligned();
            let e = (s.add($off + 48) as *const u128).read_unaligned();
            (d.add($off) as *mut u128).write_unaligned(a);
            (d.add($off + 16) as *mut u128).write_unaligned(b);
            (d.add($off + 32) as *mut u128).write_unaligned(c);
            (d.add($off + 48) as *mut u128).write_unaligned(e);
        }};
    }
    copy64!(0); copy64!(64); copy64!(128); copy64!(192);
    let x = (s.add(256) as *const u16).read_unaligned();
    (d.add(256) as *mut u16).write_unaligned(x);
}
#[inline(always)]
unsafe fn copy_match_dispatch(out_ptr: *mut u8, pos: usize, offset: usize, length: usize) {
    if length == 258 && offset >= 258 { copy_match_258(out_ptr, pos, offset); }
    else { copy_match_fast(out_ptr, pos, offset, length); }
}

#[inline(never)]
unsafe fn copy_match_fast(out_ptr: *mut u8, pos: usize, offset: usize, length: usize) {
    let mut i = 0usize;
    if offset >= 8 {
        if offset >= 64 {
            while i < length {
                let s = out_ptr.add(pos - offset + i);
                let d = out_ptr.add(pos + i);
                let a = (s as *const u128).read_unaligned();
                let b = (s.add(16) as *const u128).read_unaligned();
                let c = (s.add(32) as *const u128).read_unaligned();
                let e = (s.add(48) as *const u128).read_unaligned();
                (d as *mut u128).write_unaligned(a);
                (d.add(16) as *mut u128).write_unaligned(b);
                (d.add(32) as *mut u128).write_unaligned(c);
                (d.add(48) as *mut u128).write_unaligned(e);
                i += 64;
            }
        } else if offset >= 32 {
            while i < length {
                let s = out_ptr.add(pos - offset + i);
                let d = out_ptr.add(pos + i);
                let a = (s as *const u128).read_unaligned();
                let b = (s.add(16) as *const u128).read_unaligned();
                (d as *mut u128).write_unaligned(a);
                (d.add(16) as *mut u128).write_unaligned(b);
                i += 32;
            }
        } else if offset >= 16 {
            while i < length {
                let x = (out_ptr.add(pos - offset + i) as *const u128).read_unaligned();
                (out_ptr.add(pos + i) as *mut u128).write_unaligned(x);
                i += 16;
            }
        } else {
            while i < length {
                let x = (out_ptr.add(pos - offset + i) as *const u64).read_unaligned();
                (out_ptr.add(pos + i) as *mut u64).write_unaligned(x);
                i += 8;
            }
        }
    } else if offset == 1 {
        let b = *out_ptr.add(pos - 1);
        let q = u64::from_ne_bytes([b; 8]);
        let pat = (q as u128) | ((q as u128) << 64);
        while i < length {
            let d = out_ptr.add(pos + i);
            (d as *mut u128).write_unaligned(pat);
            (d.add(16) as *mut u128).write_unaligned(pat);
            i += 32;
        }
    } else {
        const REPEAT: [u128; 8] = {
            let mut r = [0u128; 8];
            let mut p = 2;
            while p < 8 {
                let mut k = 0;
                while k < 16 {
                    r[p] |= 1u128 << (8 * k);
                    k += p;
                }
                p += 1;
            }
            r
        };
        const PATTERN_STEP: [u8; 8] = [16, 16, 16, 15, 16, 15, 12, 14];
        let v = (out_ptr.add(pos - offset) as *const u64).read_unaligned();
        let period = u128::from(v & (u64::MAX >> (64 - 8 * offset)));
        let pattern = period.wrapping_mul(REPEAT[offset & 7]);
        let step = PATTERN_STEP[offset & 7] as usize;
        while i < length {
            (out_ptr.add(pos + i) as *mut u128).write_unaligned(pattern);
            i += step;
        }
    }
}

/// Progress from one incremental decode call.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub consumed: usize,
    pub produced: usize,
    pub finished: bool,
}

/// Optional early-return point requested by the framing layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopMode {
    None,
    Block,
    Trees,
}

/// Where a call stopped when a stop mode was requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Boundary {
    None,
    /// Between deflate blocks, before reading the next block header.
    BlockEnd,
    /// Immediately after a block header or dynamic code tables.
    Header,
}

/// Internal progress from one raw decode call, including boundary stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawProgress {
    pub consumed: usize,
    pub produced: usize,
    pub finished: bool,
    pub boundary: Boundary,
}

struct DynState {
    stage: u8,
    final_block: bool,
    hlit: usize,
    hdist: usize,
    hclen: usize,
    precode_lens: [u8; NUM_PRECODE_SYMS],
    precode_idx: usize,
    lens: [u8; NUM_LITLEN_SYMS + NUM_OFFSET_SYMS],
    total_lens: usize,
    i: usize,
    prev: u8,
}

enum IncState {
    /// Positioned before a block header. `final_block` records whether the
    /// previous block was the final block (so the next step is stream end).
    BlockHeader { final_block: bool },
    Dynamic(Box<DynState>),
    Huffman { final_block: bool },
    HuffmanMatch { final_block: bool, offset: usize, left: usize },
    StoredHeader { final_block: bool, buf: [u8; 4], got: u8 },
    Stored { final_block: bool, left: usize },
    Finished,
}

/// Incremental raw DEFLATE decoder with an internal 32 KiB history window.
/// Mirrors ffzip-rs's `Decompressor::decode` semantics: consumes as much input
/// as possible into the caller's output buffer and reports both counts.
pub struct IncrementalDecoder {
    tables: Box<Tables>,
    bitbuf: u64,
    bitcount: u32,
    total_in: u64,
    total_out: u64,
    state: IncState,
    finished: bool,
    history: Box<[u8]>,
    hist_len: usize,
    hist_start: usize,
    scratch: Vec<u8>,
}

impl IncrementalDecoder {
    pub fn new() -> Self {
        Self {
            tables: Box::new(Tables::new()),
            bitbuf: 0,
            bitcount: 0,
            total_in: 0,
            total_out: 0,
            state: IncState::BlockHeader { final_block: false },
            finished: false,
            history: vec![0u8; WINDOW].into_boxed_slice(),
            hist_len: 0,
            hist_start: 0,
            scratch: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.bitbuf = 0;
        self.bitcount = 0;
        self.total_in = 0;
        self.total_out = 0;
        self.state = IncState::BlockHeader { final_block: false };
        self.finished = false;
        self.hist_len = 0;
        self.hist_start = 0;
    }

    #[allow(dead_code)]
    pub fn total_in(&self) -> u64 {
        self.total_in
    }

    fn fast_huffman_try(
        &mut self,
        input: &[u8],
        pos: &mut usize,
        output: &mut [u8],
        produced: &mut usize,
        hist_len_before: usize,
    ) -> Result<Option<bool>, Error> {
        let cap = output.len() - *produced;
        if cap <= OUT_MARGIN + 512
            || input.len() - *pos < IN_MARGIN
            || self.bitcount > 56
        {
            return Ok(None);
        }
        let input_rest = &input[*pos..];
        let mut fb = BitState {
            in_pos: 0,
            buf: self.bitbuf,
            bitcnt: self.bitcount,
            pad_bits: 0,
        };
        let exit;
        if *produced >= WINDOW {
            let mut opos = *produced;
            exit = unsafe { fast_dispatch(input_rest, output, &mut fb, &mut opos, &self.tables) };
            *produced = opos;
        } else {
            let stage_cap = cap.min(WINDOW - *produced + 2048);
            let total_avail = hist_len_before + *produced;
            let hlen = total_avail.min(WINDOW);
            let need = WINDOW + stage_cap + OUT_MARGIN;
            if self.scratch.len() < need {
                self.scratch.resize(need, 0);
            }
            let prefix_start = WINDOW - hlen;
            let need_hist = hlen - *produced;
            if need_hist > 0 {
                let off = self.hist_len - need_hist;
                let start = (self.hist_start + off) % WINDOW;
                let first = (WINDOW - start).min(need_hist);
                self.scratch[prefix_start..prefix_start + first]
                    .copy_from_slice(&self.history[start..start + first]);
                if first < need_hist {
                    self.scratch[prefix_start + first..prefix_start + need_hist]
                        .copy_from_slice(&self.history[..need_hist - first]);
                }
            }
            if *produced > 0 {
                self.scratch[prefix_start + need_hist..WINDOW]
                    .copy_from_slice(&output[..*produced]);
            }
            let mut opos = hlen;
            let out_slice_end = WINDOW + stage_cap + OUT_MARGIN - MAX_MATCH_LEN;
            let mut ex = {
                let out_slice = &mut self.scratch[prefix_start..out_slice_end];
                unsafe { fast_dispatch(input_rest, out_slice, &mut fb, &mut opos, &self.tables) }
            };
            let new_bytes = opos - hlen;
            debug_assert!(new_bytes <= stage_cap);
            if new_bytes > 0 {
                output[*produced..*produced + new_bytes]
                    .copy_from_slice(&self.scratch[WINDOW..WINDOW + new_bytes]);
                *produced += new_bytes;
            }
            if matches!(ex, FastExit::Margin) && *produced >= WINDOW {
                let mut opos = *produced;
                ex = unsafe {
                    fast_dispatch(input_rest, output, &mut fb, &mut opos, &self.tables)
                };
                *produced = opos;
            }
            exit = ex;
        }
        *pos += fb.in_pos;
        self.bitbuf = fb.buf & mask64(fb.bitcnt);
        self.bitcount = fb.bitcnt;
        match exit {
            FastExit::EndOfBlock => Ok(Some(true)),
            FastExit::BadData => Err(Error::BadData),
            FastExit::Margin => Ok(Some(false)),
        }
    }

    fn fill(&mut self, input: &[u8], pos: &mut usize) {
        while self.bitcount <= 48 && *pos < input.len() {
            self.bitbuf |= (input[*pos] as u64) << self.bitcount;
            *pos += 1;
            self.bitcount += 8;
        }
    }

    #[inline]
    fn next_byte(&mut self, input: &[u8], pos: &mut usize) -> Option<u8> {
        if self.bitcount >= 8 {
            let b = (self.bitbuf & 0xFF) as u8;
            self.bitbuf >>= 8;
            self.bitcount -= 8;
            Some(b)
        } else if *pos < input.len() {
            let b = input[*pos];
            *pos += 1;
            Some(b)
        } else {
            None
        }
    }

    fn update_history(&mut self, data: &[u8]) {
        let n = data.len();
        if n == 0 {
            return;
        }
        if n >= WINDOW {
            self.history.copy_from_slice(&data[n - WINDOW..]);
            self.hist_start = 0;
            self.hist_len = WINDOW;
            return;
        }
        if self.hist_len + n > WINDOW {
            let excess = self.hist_len + n - WINDOW;
            self.hist_start = (self.hist_start + excess) % WINDOW;
            self.hist_len -= excess;
        }
        let tail = (self.hist_start + self.hist_len) % WINDOW;
        let first = (WINDOW - tail).min(n);
        self.history[tail..tail + first].copy_from_slice(&data[..first]);
        if first < n {
            self.history[..n - first].copy_from_slice(&data[first..]);
        }
        self.hist_len += n;
    }

    #[inline]
    fn hist_byte(&self, offset_from_oldest: usize) -> u8 {
        self.history[(self.hist_start + offset_from_oldest) % WINDOW]
    }

    #[allow(dead_code)]
    pub fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error> {
        let p = self.decode_with_stop(input, output, StopMode::None, true)?;
        Ok(Progress {
            consumed: p.consumed,
            produced: p.produced,
            finished: p.finished,
        })
    }

    pub(crate) fn decode_with_stop(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        stop: StopMode,
        skip_start_boundary: bool,
    ) -> Result<RawProgress, Error> {
        if self.finished {
            return Err(Error::Finished);
        }
        let bits_consumed_before =
            (self.total_in as usize * 8).saturating_sub(self.bitcount as usize);
        if stop == StopMode::None
            && self.total_in == 0
            && self.total_out == 0
            && self.hist_len == 0
            && self.bitcount == 0
            && matches!(self.state, IncState::BlockHeader { final_block: false })
            && output.len() >= (1 << 20)
            && input.len() >= 1024
        {
            if let Ok(r) = decompress_raw_with_tables(&mut self.tables, input, output) {
                self.bitbuf = 0;
                self.bitcount = 0;
                self.finished = true;
                self.state = IncState::Finished;
                self.update_history(&output[..r.produced]);
                self.total_in = r.consumed as u64;
                self.total_out = r.produced as u64;
                return Ok(RawProgress {
                    consumed: r.consumed,
                    produced: r.produced,
                    finished: true,
                    boundary: Boundary::None,
                });
            }
        }
        let call_out_start = self.total_out;
        let hist_len_before = self.hist_len;
        let hist_start_global = call_out_start.saturating_sub(hist_len_before as u64);
        let mut pos = 0usize;
        let mut produced = 0usize;
        let mut state = std::mem::replace(
            &mut self.state,
            IncState::BlockHeader { final_block: false },
        );
        let mut finished = false;
        let mut boundary = Boundary::None;
        // Mirrors zlib's "skip check": a call that starts on a block boundary
        // consumes the next block rather than returning at that same boundary.
        let mut skip_boundary = skip_start_boundary
            && matches!(state, IncState::BlockHeader { .. })
            && matches!(stop, StopMode::Block | StopMode::Trees);

        'run: loop {
            let mut next: Option<IncState> = None;
            match &mut state {
                IncState::Finished => {
                    finished = true;
                    break 'run;
                }
                IncState::BlockHeader { final_block } => {
                    let fb = *final_block;
                    if matches!(stop, StopMode::Block | StopMode::Trees) && !skip_boundary {
                        boundary = Boundary::BlockEnd;
                        break 'run;
                    }
                    skip_boundary = false;
                    if fb {
                        next = Some(IncState::Finished);
                    } else {
                    self.fill(input, &mut pos);
                    if self.bitcount < 3 {
                        break 'run;
                    }
                    let header = (self.bitbuf & 7) as u8;
                    self.bitbuf >>= 3;
                    self.bitcount -= 3;
                    let final_block = header & 1 != 0;
                    match (header >> 1) & 3 {
                        0 => {
                            let pad = self.bitcount & 7;
                            self.bitbuf >>= pad;
                            self.bitcount -= pad;
                            next = Some(IncState::StoredHeader {
                                final_block,
                                buf: [0; 4],
                                got: 0,
                            });
                        }
                        1 => {
                            let use_steps = step_worth(&STATIC_LITLEN_LENS);
                            let want = if use_steps { 1 } else { 2 };
                            if self.tables.fixed_kind != want {
                                self.tables.use_fast8 = false;
                                self.tables
                                    .build_litlen(
                                        &STATIC_LITLEN_LENS,
                                        if use_steps { 8 } else { 11 },
                                    )
                                    .map_err(|_| Error::BadData)?;
                                self.tables
                                    .build_offset(&STATIC_OFFSET_LENS)
                                    .map_err(|_| Error::BadData)?;
                                if use_steps {
                                    self.tables
                                        .build_steps(&STATIC_LITLEN_LENS, &STATIC_OFFSET_LENS);
                                } else {
                                    self.tables.step_ready = false;
                                }
                                self.tables.fixed_kind = want;
                            }
                            if stop == StopMode::Trees {
                                state = IncState::Huffman { final_block };
                                boundary = Boundary::Header;
                                break 'run;
                            }
                            next = Some(IncState::Huffman { final_block });
                        }
                        2 => {
                            next = Some(IncState::Dynamic(Box::new(DynState {
                                stage: 0,
                                final_block,
                                hlit: 0,
                                hdist: 0,
                                hclen: 0,
                                precode_lens: [0; NUM_PRECODE_SYMS],
                                precode_idx: 0,
                                lens: [0; NUM_LITLEN_SYMS + NUM_OFFSET_SYMS],
                                total_lens: 0,
                                i: 0,
                                prev: 0,
                            })));
                        }
                        _ => return Err(Error::BadData),
                    }
                    }
                }
                IncState::Dynamic(d) => {
                    if d.stage == 0 {
                        self.fill(input, &mut pos);
                        if self.bitcount < 14 {
                            break 'run;
                        }
                        let hdr = self.bitbuf & 0x3FFF;
                        self.bitbuf >>= 14;
                        self.bitcount -= 14;
                        let hlit = (hdr & 31) as usize + 257;
                        let hdist = ((hdr >> 5) & 31) as usize + 1;
                        let hclen = ((hdr >> 10) & 15) as usize + 4;
                        if hlit > 286 || hdist > 30 {
                            return Err(Error::BadData);
                        }
                        d.hlit = hlit;
                        d.hdist = hdist;
                        d.hclen = hclen;
                        d.total_lens = hlit + hdist;
                        d.stage = 1;
                    }
                    if d.stage == 1 {
                        while d.precode_idx < d.hclen {
                            self.fill(input, &mut pos);
                            if self.bitcount < 3 {
                                break 'run;
                            }
                            let v = (self.bitbuf & 7) as u8;
                            self.bitbuf >>= 3;
                            self.bitcount -= 3;
                            let sym = PRECODE_LENS_PERMUTATION[d.precode_idx] as usize;
                            d.precode_lens[sym] = v;
                            d.precode_idx += 1;
                        }
                        self.tables
                            .build_precode(&d.precode_lens)
                            .map_err(|_| Error::BadData)?;
                        d.stage = 2;
                    }
                    while d.i < d.total_lens {
                        self.fill(input, &mut pos);
                        let bw = self.bitbuf;
                        let bc = self.bitcount;
                        let entry = self.tables.precode[(bw as usize) & 0x7F];
                        let code_len = ((entry >> 8) & 0xF) as u32;
                        let total = entry & 0xFF;
                        if total > bc {
                            break 'run;
                        }
                        let sym = (entry >> 16) as u8;
                        let extra = ((bw & mask64(total)) >> code_len) as usize;
                        self.bitbuf = bw >> total;
                        self.bitcount = bc - total;
                        if sym < 16 {
                            if d.i >= d.total_lens {
                                return Err(Error::BadData);
                            }
                            d.lens[d.i] = sym;
                            d.prev = sym;
                            d.i += 1;
                        } else {
                            let (val, run) = match sym {
                                16 => {
                                    if d.i == 0 {
                                        return Err(Error::BadData);
                                    }
                                    (d.prev, 3 + extra)
                                }
                                17 => (0, 3 + extra),
                                18 => (0, 11 + extra),
                                _ => return Err(Error::BadData),
                            };
                            if d.i + run > d.total_lens {
                                return Err(Error::BadData);
                            }
                            for _ in 0..run {
                                d.lens[d.i] = val;
                                d.i += 1;
                            }
                            d.prev = val;
                        }
                    }
                    if d.lens[256] == 0 {
                        return Err(Error::BadData);
                    }
                    let hlit = d.hlit;
                    let hdist = d.hdist;
                    let final_block = d.final_block;
                    self.tables.fixed_kind = 0;
                    let lit8_count =
                        d.lens[..hlit].iter().take(256).filter(|&&l| l == 8).count();
                    let use_fast8 = lit8_count >= 192;
                    let use_steps = !use_fast8 && step_worth(&d.lens[..hlit]);
                    self.tables.use_fast8 = use_fast8;
                    self.tables
                        .build_litlen(
                            &d.lens[..hlit],
                            if use_fast8 { 9 } else if use_steps { 8 } else { 11 },
                        )
                        .map_err(|_| Error::BadData)?;
                    self.tables
                        .build_offset(&d.lens[hlit..hlit + hdist])
                        .map_err(|_| Error::BadData)?;
                    if use_fast8 {
                        self.tables.build_lit8();
                        self.tables.step_ready = false;
                    } else if use_steps {
                        self.tables
                            .build_steps(&d.lens[..hlit], &d.lens[hlit..hlit + hdist]);
                    } else {
                        self.tables.step_ready = false;
                    }
                    if stop == StopMode::Trees {
                        state = IncState::Huffman { final_block };
                        boundary = Boundary::Header;
                        break 'run;
                    }
                    next = Some(IncState::Huffman { final_block });
                }
                IncState::Huffman { final_block } => {
                    let final_block = *final_block;
                    let mut fast_eob = false;
                    match self.fast_huffman_try(
                        input,
                        &mut pos,
                        output,
                        &mut produced,
                        hist_len_before,
                    )? {
                        Some(true) => {
                            next = Some(if final_block && stop == StopMode::None {
                                IncState::Finished
                            } else {
                                IncState::BlockHeader { final_block }
                            });
                            fast_eob = true;
                        }
                        _ => {}
                    }
                    if fast_eob {
                        // state transition handled after match arm
                    } else {
                    let litlen_ptr = self.tables.litlen.as_ptr();
                    let offset_ptr = self.tables.offset.as_ptr();
                    let litlen_mask = self.tables.litlen_mask;
                    loop {
                        self.fill(input, &mut pos);
                        let bw = self.bitbuf;
                        let bc = self.bitcount;
                        if bc == 0 {
                            break;
                        }
                        let mut entry = unsafe { *litlen_ptr.add((bw as usize) & litlen_mask) };
                        let mut prefix = 0u32;
                        if entry & (HUFFDEC_LITERAL | HUFFDEC_SUBTABLE_POINTER)
                            == HUFFDEC_SUBTABLE_POINTER
                        {
                            prefix = (entry & 0xFF) as u32;
                            let sub_bits = (entry >> 8) & 0x3F;
                            let sub_idx = (entry >> 16) as usize
                                + (((bw >> prefix) as usize) & ((1usize << sub_bits) - 1));
                            entry = unsafe { *litlen_ptr.add(sub_idx) };
                        }
                        let total = prefix + (entry & 0xFF) as u32;
                        if total > bc {
                            break;
                        }
                        if entry & HUFFDEC_LITERAL != 0 {
                            if produced >= output.len() {
                                break;
                            }
                            self.bitbuf = bw >> total;
                            self.bitcount = bc - total;
                            output[produced] = (entry >> 8) as u8;
                            produced += 1;
                            continue;
                        }
                        if entry & HUFFDEC_EXCEPTIONAL != 0 {
                            self.bitbuf = bw >> total;
                            self.bitcount = bc - total;
                            if entry & HUFFDEC_INVALID != 0 {
                                return Err(Error::BadData);
                            }
                            next = Some(if final_block && stop == StopMode::None {
                                IncState::Finished
                            } else {
                                IncState::BlockHeader { final_block }
                            });
                            break;
                        }
                        let lcode_len = ((entry >> 8) & 0xF) as u32;
                        let lrem = entry & 0xFF;
                        let all_len = bw >> prefix;
                        let length = ((entry >> 16) as usize)
                            + (((all_len & mask64(lrem)) >> lcode_len) as usize);
                        let after_len = bw >> total;
                        let avail_after = bc - total;
                        if avail_after == 0 && self.bitcount == 0 {
                            // Need more bits for the offset; leave state untouched.
                            break;
                        }
                        let mut oe = unsafe { *offset_ptr.add((after_len as usize) & 0xFF) };
                        let mut oprefix = 0u32;
                        if oe & HUFFDEC_SUBTABLE_POINTER != 0 {
                            oprefix = (oe & 0xFF) as u32;
                            let sub_bits = (oe >> 8) & 0x3F;
                            let sub_idx = (oe >> 16) as usize
                                + (((after_len >> oprefix) as usize)
                                    & ((1usize << sub_bits) - 1));
                            oe = unsafe { *offset_ptr.add(sub_idx) };
                        }
                        let ototal = oprefix + (oe & 0xFF) as u32;
                        if total + ototal > bc {
                            break;
                        }
                        let all_off = after_len >> oprefix;
                        let ocode_len = ((oe >> 8) & 0xF) as u32;
                        let orem = oe & 0xFF;
                        let offset = ((oe >> 16) as usize)
                            + (((all_off & mask64(orem)) >> ocode_len) as usize);
                        if offset == 0 || offset as u64 > call_out_start + produced as u64 {
                            return Err(Error::BadData);
                        }
                        self.bitbuf = bw >> (total + ototal);
                        self.bitcount = bc - total - ototal;
                        let mut left = length;
                        let mut src_global =
                            call_out_start + produced as u64 - offset as u64;
                        while left > 0 {
                            if produced >= output.len() {
                                break;
                            }
                            let b = if src_global >= call_out_start {
                                output[(src_global - call_out_start) as usize]
                            } else {
                                self.hist_byte((src_global - hist_start_global) as usize)
                            };
                            output[produced] = b;
                            produced += 1;
                            left -= 1;
                            src_global += 1;
                        }
                        if left > 0 {
                            next = Some(IncState::HuffmanMatch {
                                final_block,
                                offset,
                                left,
                            });
                            break;
                        }
                    }
                    }
                }
                IncState::HuffmanMatch {
                    final_block,
                    offset,
                    left,
                } => {
                    let fb = *final_block;
                    let off = *offset;
                    let mut rem = *left;
                    while rem > 0 {
                        if produced >= output.len() {
                            break;
                        }
                        let dest_global = call_out_start + produced as u64;
                        let src_global = dest_global - off as u64;
                        let b = if src_global >= call_out_start {
                            output[(src_global - call_out_start) as usize]
                        } else {
                            self.hist_byte((src_global - hist_start_global) as usize)
                        };
                        output[produced] = b;
                        produced += 1;
                        rem -= 1;
                    }
                    if rem == 0 {
                        next = Some(IncState::Huffman { final_block: fb });
                    } else {
                        *left = rem;
                    }
                }
                IncState::StoredHeader {
                    final_block,
                    buf,
                    got,
                } => {
                    let fb = *final_block;
                    let mut g = *got as usize;
                    while g < 4 {
                        let Some(b) = self.next_byte(input, &mut pos) else { break };
                        buf[g] = b;
                        g += 1;
                    }
                    *got = g as u8;
                    if g < 4 {
                        break 'run;
                    }
                    let len = u16::from_le_bytes([buf[0], buf[1]]);
                    let nlen = u16::from_le_bytes([buf[2], buf[3]]);
                    if len != !nlen {
                        return Err(Error::BadData);
                    }
                    let len = len as usize;
                    if stop == StopMode::Trees {
                        state = IncState::Stored {
                            final_block: fb,
                            left: len,
                        };
                        boundary = Boundary::Header;
                        break 'run;
                    }
                    next = Some(IncState::Stored {
                        final_block: fb,
                        left: len,
                    });
                }
                IncState::Stored { final_block, left } => {
                    let fb = *final_block;
                    let mut rem = *left;
                    while rem > 0 && produced < output.len() {
                        if self.bitcount >= 8 {
                            output[produced] = (self.bitbuf & 0xFF) as u8;
                            self.bitbuf >>= 8;
                            self.bitcount -= 8;
                            produced += 1;
                            rem -= 1;
                        } else if pos < input.len() {
                            let n = rem
                                .min(output.len() - produced)
                                .min(input.len() - pos);
                            output[produced..produced + n]
                                .copy_from_slice(&input[pos..pos + n]);
                            produced += n;
                            pos += n;
                            rem -= n;
                        } else {
                            break;
                        }
                    }
                    *left = rem;
                    if rem == 0 {
                        next = Some(if fb && stop == StopMode::None {
                            IncState::Finished
                        } else {
                            IncState::BlockHeader { final_block: fb }
                        });
                    }
                }
            }
            if let Some(ns) = next {
                state = ns;
                continue 'run;
            }
            break 'run;
        }

        self.state = state;
        // Return whole prefetched bytes to the caller when this call made
        // progress. A caller that frames this stream (zlib/gzip trailer, or
        // another message) must be able to see bytes loaded speculatively past
        // the current position. Leaving at most the partial bits of the
        // current byte buffered keeps the byte boundary exact across calls.
        // When no bits were consumed and no output was produced, keep the
        // buffered bytes instead so a byte-at-a-time caller always makes
        // progress.
        let consumed_bits =
            ((self.total_in as usize + pos) * 8).saturating_sub(self.bitcount as usize);
        if !finished && (consumed_bits != bits_consumed_before || produced > 0) {
            let partial = (8 - consumed_bits % 8) % 8;
            if self.bitcount as usize >= partial {
                let whole = ((self.bitcount as usize - partial) / 8).min(pos);
                if whole > 0 {
                    let keep_bits = self.bitcount as usize - whole * 8;
                    self.bitbuf &= mask64(keep_bits as u32);
                    self.bitcount = keep_bits as u32;
                    pos -= whole;
                }
            }
        }
        let total_before = self.total_in;
        if finished {
            let logical_bits = (total_before as usize + pos) * 8 - self.bitcount as usize;
            let aligned_total = (logical_bits + 7) / 8;
            let consumed = aligned_total.saturating_sub(total_before as usize);
            self.bitbuf = 0;
            self.bitcount = 0;
            self.finished = true;
            self.update_history(&output[..produced]);
            self.total_in = aligned_total as u64;
            self.total_out += produced as u64;
            Ok(RawProgress {
                consumed,
                produced,
                finished: true,
                boundary: Boundary::None,
            })
        } else {
            self.update_history(&output[..produced]);
            self.total_in += pos as u64;
            self.total_out += produced as u64;
            Ok(RawProgress {
                consumed: pos,
                produced,
                finished: false,
                boundary,
            })
        }
    }
}

impl Default for IncrementalDecoder {
    fn default() -> Self {
        Self::new()
    }
}
