//! Adler-32 checksum (RFC 1950).
//!
//! Uses `adler32furious`, which selects the fastest implementation available
//! on the current CPU at runtime and falls back to a portable implementation
//! on every target.

/// Computes the Adler-32 checksum of `data`, continuing from `adler`.
#[inline]
pub(crate) fn adler32(adler: u32, data: &[u8]) -> u32 {
    let mut state = adler32furious::Adler32::from_checksum(adler);
    state.update(data);
    state.checksum()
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
