//! Portable Adler-32 checksum (RFC 1950).
//!
//! Uses SWAR (SIMD within a register) on `usize` words with no architecture
//! specific intrinsics or target-feature requirements. The same source runs
//! on every target and produces the same checksum.

const DIVISOR: u32 = 65521;
const MAX_CHUNK_LEN: usize = 5552;

type Word = usize;
const WORD_BYTES: usize = size_of::<Word>();
/// `1` in every 16-bit lane.
const LANE_ONES: Word = Word::MAX / 0xFFFF;
/// The low byte of every 16-bit lane.
const LOW_BYTES: Word = LANE_ONES * 0xFF;
/// Maximum words whose byte sums fit in 16-bit lanes without overflow.
const MAX_BLOCK_WORDS: usize = 0xFFFF / 0xFF;

/// Computes the Adler-32 checksum of `data`, continuing from `adler`.
#[inline]
pub(crate) fn adler32(adler: u32, data: &[u8]) -> u32 {
    let mut s1 = (adler & 0xFFFF) % DIVISOR;
    let mut s2 = (adler >> 16) % DIVISOR;
    let chunk_len = MAX_CHUNK_LEN & !(WORD_BYTES - 1);
    for chunk in data.chunks(chunk_len) {
        update_chunk(&mut s1, &mut s2, chunk);
    }
    (s2 << 16) | s1
}

/// Adds `chunk` to the sums and reduces them modulo `DIVISOR`.
///
/// The caller guarantees the chunk is at most `MAX_CHUNK_LEN` bytes, so
/// neither sum can overflow.
#[inline]
fn update_chunk(s1: &mut u32, s2: &mut u32, chunk: &[u8]) {
    let (words, rest) = chunk.as_chunks::<WORD_BYTES>();
    for block in words.chunks(MAX_BLOCK_WORDS) {
        let mut s1_sums = 0u32;
        let mut even_sums = 0usize;
        let mut odd_sums = 0usize;
        for &word in block {
            let word = Word::from_le_bytes(word);
            let even = word & LOW_BYTES;
            let odd = (word >> 8) & LOW_BYTES;
            even_sums += even;
            odd_sums += odd;
            s1_sums += *s1;
            *s1 += lane_sum(even + odd);
        }
        *s2 += WORD_BYTES as u32 * s1_sums + weighted_sum(even_sums, odd_sums);
    }
    for &byte in rest {
        *s1 += u32::from(byte);
        *s2 += *s1;
    }
    *s1 %= DIVISOR;
    *s2 %= DIVISOR;
}

/// Sums the 16-bit lanes of `value`, which must fit in a 16-bit lane.
#[inline(always)]
fn lane_sum(value: Word) -> u32 {
    (value.wrapping_mul(LANE_ONES) >> (Word::BITS - 16)) as u32
}

/// Returns each byte position's sum multiplied by its weight in a word:
/// `WORD_BYTES` for the first byte down to `1` for the last.
#[inline(always)]
fn weighted_sum(even_sums: Word, odd_sums: Word) -> u32 {
    let mut sum = 0u32;
    for lane in 0..WORD_BYTES / 2 {
        let even = ((even_sums >> (16 * lane)) as u32) & 0xFFFF;
        let odd = ((odd_sums >> (16 * lane)) as u32) & 0xFFFF;
        let weight = (WORD_BYTES - 2 * lane) as u32;
        sum += weight * even + (weight - 1) * odd;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::adler32;

    #[test]
    fn matches_known_values() {
        assert_eq!(adler32(1, b""), 1);
        assert_eq!(adler32(1, b"Wikipedia"), 0x11E6_0398);
        assert_eq!(adler32(1, b"123456789"), 0x091E_01DE);
        let bytes: Vec<u8> = (0..100_000).map(|i| (i * 31 % 251) as u8).collect();
        // Incremental update must match one-shot.
        let split = 43_217;
        let first = adler32(1, &bytes[..split]);
        assert_eq!(adler32(first, &bytes[split..]), adler32(1, &bytes));
    }
}
