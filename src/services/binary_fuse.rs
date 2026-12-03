//! Language-agnostic 16-bit Binary Fuse Filter (`BFF\0` v1) wire encoder, decoder, and evaluator.
//!
//! Implements `docs/blossom/filter-spec.md`:
//! - Fixed 32-byte unsigned Little-Endian header (`magic`, `version = 1`, `fingerprint_bits = 16`,
//!   `flags = 0`, `seed`, `segment_length`, `segment_length_mask`, `segment_count_length`,
//!   `fingerprint_count`).
//! - Tightly packed raw Little-Endian `u16` fingerprints.
//! - Shared strict geometry and canonical empty-filter validation on both encode and decode.
//! - Deterministic `contains` evaluation using `u64_le(sha256[0..8])` and MurmurHash3 `fmix64`.

use std::fmt;

use xorf::BinaryFuse16;

/// ASCII `"BFF\0"` format magic bytes.
pub const MAGIC: [u8; 4] = *b"BFF\0";
/// Wire format version implemented by this module.
pub const VERSION: u8 = 1;
/// Fingerprint bit width mandated by v1 (`16` bits / `u16`).
pub const FINGERPRINT_BITS: u8 = 16;
/// Fixed header size in bytes (32-byte offset to payload).
pub const HEADER_LEN: usize = 32;

/// Errors produced when building, encoding, decoding, or querying a [`BinaryFuseFilter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinaryFuseError {
    BufferTooShort,
    InvalidMagic,
    UnsupportedVersion(u8),
    UnsupportedBits(u8),
    UnsupportedFlags(u16),
    LengthMismatch { expected: usize, actual: usize },
    PayloadOverflow,
    NonCanonicalEmptyFilter,
    InvalidSegmentLength,
    InvalidSegmentLengthMask,
    InvalidSegmentCountLength,
    InvalidHeaderBounds,
    InvalidSha256Hex,
    IndexOutOfBounds,
    CountExceedsU32,
    ConstructionFailed(&'static str),
}

impl fmt::Display for BinaryFuseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooShort => write!(f, "buffer smaller than 32-byte header"),
            Self::InvalidMagic => write!(f, "invalid BFF magic bytes"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported BFF version: {v}"),
            Self::UnsupportedBits(b) => {
                write!(f, "unsupported fingerprint_bits: {b} (v1 requires 16)")
            }
            Self::UnsupportedFlags(flags) => write!(f, "unsupported non-zero flags: {flags:#06x}"),
            Self::LengthMismatch { expected, actual } => {
                write!(
                    f,
                    "buffer length mismatch: expected {expected}, got {actual}"
                )
            }
            Self::PayloadOverflow => write!(f, "payload size overflow"),
            Self::NonCanonicalEmptyFilter => {
                write!(
                    f,
                    "empty filter (fingerprint_count == 0) must have seed and all geometry fields set to 0"
                )
            }
            Self::InvalidSegmentLength => {
                write!(f, "segment_length must be a non-zero power of two")
            }
            Self::InvalidSegmentLengthMask => {
                write!(f, "segment_length_mask must equal segment_length - 1")
            }
            Self::InvalidSegmentCountLength => {
                write!(
                    f,
                    "segment_count_length must be a non-zero multiple of segment_length"
                )
            }
            Self::InvalidHeaderBounds => {
                write!(
                    f,
                    "fingerprint_count must equal segment_count_length + 2 * segment_length"
                )
            }
            Self::InvalidSha256Hex => write!(f, "expected 64-character hex SHA-256 hash"),
            Self::IndexOutOfBounds => write!(f, "computed slot index out of bounds"),
            Self::CountExceedsU32 => write!(f, "fingerprint_count exceeds u32::MAX"),
            Self::ConstructionFailed(msg) => write!(f, "filter construction failed: {msg}"),
        }
    }
}

impl std::error::Error for BinaryFuseError {}

/// A decoded or ready-to-encode 16-bit Binary Fuse Filter conforming to `BFF\0` v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryFuseFilter {
    pub seed: u64,
    pub segment_length: u32,
    pub segment_length_mask: u32,
    pub segment_count_length: u32,
    pub fingerprints: Vec<u16>,
}

/// Derive a 64-bit Little-Endian key from the first 8 bytes of a 32-byte SHA-256 digest.
#[must_use]
pub fn sha256_to_key(digest: &[u8; 32]) -> u64 {
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

/// Derive a 64-bit Little-Endian key from a 64-character hex SHA-256 string.
pub fn sha256_hex_to_key(hex_hash: &str) -> Result<u64, BinaryFuseError> {
    if hex_hash.len() != 64 || !hex_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BinaryFuseError::InvalidSha256Hex);
    }
    let mut prefix = [0u8; 8];
    hex::decode_to_slice(&hex_hash[..16], &mut prefix)
        .map_err(|_| BinaryFuseError::InvalidSha256Hex)?;
    Ok(u64::from_le_bytes(prefix))
}

#[inline]
fn fmix64(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    h
}

impl BinaryFuseFilter {
    /// Construct a canonical empty 16-bit filter (32-byte wire encoding).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            seed: 0,
            segment_length: 0,
            segment_length_mask: 0,
            segment_count_length: 0,
            fingerprints: Vec::new(),
        }
    }

    /// Wrap a constructed [`xorf::BinaryFuse16`].
    #[must_use]
    pub fn from_xorf(filter: &BinaryFuse16) -> Self {
        Self {
            seed: filter.descriptor.seed,
            segment_length: filter.descriptor.segment_length,
            segment_length_mask: filter.descriptor.segment_length_mask,
            segment_count_length: filter.descriptor.segment_count_length,
            fingerprints: filter.fingerprints.to_vec(),
        }
    }

    /// Build a 16-bit filter from 64-character hex SHA-256 hashes.
    ///
    /// Derived 64-bit keys are deduplicated before construction so distinct SHA-256
    /// digests that share the same first 8 bytes are treated as a single key.
    /// An empty slice produces a canonical empty filter (32-byte wire encoding).
    pub fn build_from_hex_hashes(hashes: &[String]) -> Result<Self, BinaryFuseError> {
        if hashes.is_empty() {
            return Ok(Self::empty());
        }

        let mut keys = Vec::with_capacity(hashes.len());
        for h in hashes {
            keys.push(sha256_hex_to_key(h)?);
        }

        Self::build_from_keys(&keys)
    }

    /// Build a 16-bit filter from pre-derived 64-bit keys.
    ///
    /// Keys are sorted and deduplicated prior to peeling.
    pub fn build_from_keys(keys: &[u64]) -> Result<Self, BinaryFuseError> {
        if keys.is_empty() {
            return Ok(Self::empty());
        }

        let mut unique = keys.to_vec();
        unique.sort_unstable();
        unique.dedup();

        BinaryFuse16::try_from(&unique)
            .map(|f| Self::from_xorf(&f))
            .map_err(BinaryFuseError::ConstructionFailed)
    }

    /// Validate header geometry and canonical empty-filter invariants.
    pub fn validate(&self) -> Result<(), BinaryFuseError> {
        let count =
            u32::try_from(self.fingerprints.len()).map_err(|_| BinaryFuseError::CountExceedsU32)?;
        if count == 0 {
            if self.seed != 0
                || self.segment_length != 0
                || self.segment_length_mask != 0
                || self.segment_count_length != 0
            {
                return Err(BinaryFuseError::NonCanonicalEmptyFilter);
            }
            return Ok(());
        }

        if self.segment_length == 0 || !self.segment_length.is_power_of_two() {
            return Err(BinaryFuseError::InvalidSegmentLength);
        }
        if self.segment_length_mask != self.segment_length - 1 {
            return Err(BinaryFuseError::InvalidSegmentLengthMask);
        }
        if self.segment_count_length == 0
            || !self
                .segment_count_length
                .is_multiple_of(self.segment_length)
        {
            return Err(BinaryFuseError::InvalidSegmentCountLength);
        }
        let expected_slots = u64::from(self.segment_count_length)
            .checked_add(u64::from(self.segment_length).saturating_mul(2))
            .ok_or(BinaryFuseError::InvalidHeaderBounds)?;
        if expected_slots != u64::from(count) {
            return Err(BinaryFuseError::InvalidHeaderBounds);
        }
        Ok(())
    }

    /// Encode into the `BFF\0` v1 binary wire format after validating all invariants.
    pub fn to_bytes(&self) -> Result<Vec<u8>, BinaryFuseError> {
        self.validate()?;
        let count =
            u32::try_from(self.fingerprints.len()).map_err(|_| BinaryFuseError::CountExceedsU32)?;
        let total = self
            .fingerprints
            .len()
            .checked_mul(2)
            .and_then(|n| n.checked_add(HEADER_LEN))
            .ok_or(BinaryFuseError::PayloadOverflow)?;

        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.push(FINGERPRINT_BITS);
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&self.seed.to_le_bytes());
        out.extend_from_slice(&self.segment_length.to_le_bytes());
        out.extend_from_slice(&self.segment_length_mask.to_le_bytes());
        out.extend_from_slice(&self.segment_count_length.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());

        for &fp in &self.fingerprints {
            out.extend_from_slice(&fp.to_le_bytes());
        }

        Ok(out)
    }

    /// Validate and decode a `BFF\0` v1 binary payload.
    pub fn from_bytes(buf: &[u8]) -> Result<Self, BinaryFuseError> {
        if buf.len() < HEADER_LEN {
            return Err(BinaryFuseError::BufferTooShort);
        }
        if buf[0..4] != MAGIC {
            return Err(BinaryFuseError::InvalidMagic);
        }
        if buf[4] != VERSION {
            return Err(BinaryFuseError::UnsupportedVersion(buf[4]));
        }
        if buf[5] != FINGERPRINT_BITS {
            return Err(BinaryFuseError::UnsupportedBits(buf[5]));
        }
        let flags = u16::from_le_bytes([buf[6], buf[7]]);
        if flags != 0 {
            return Err(BinaryFuseError::UnsupportedFlags(flags));
        }

        let seed = u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        let segment_length = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let segment_length_mask = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
        let segment_count_length = u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]);
        let fingerprint_count = u32::from_le_bytes([buf[28], buf[29], buf[30], buf[31]]) as usize;

        let expected = fingerprint_count
            .checked_mul(2)
            .and_then(|n| n.checked_add(HEADER_LEN))
            .ok_or(BinaryFuseError::PayloadOverflow)?;
        if buf.len() != expected {
            return Err(BinaryFuseError::LengthMismatch {
                expected,
                actual: buf.len(),
            });
        }

        let fingerprints = buf[HEADER_LEN..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();

        let filter = Self {
            seed,
            segment_length,
            segment_length_mask,
            segment_count_length,
            fingerprints,
        };
        filter.validate()?;
        Ok(filter)
    }

    /// Test whether a 64-bit key is in the filter.
    #[allow(clippy::cast_possible_truncation)]
    pub fn contains_key(&self, key: u64) -> Result<bool, BinaryFuseError> {
        if self.fingerprints.is_empty() {
            return Ok(false);
        }

        let h = fmix64(key.wrapping_add(self.seed));
        let fp = ((h ^ (h >> 32)) & 0xffff) as u16;

        let h0 = ((u128::from(h) * u128::from(self.segment_count_length)) >> 64) as u32;
        let h1 =
            h0.wrapping_add(self.segment_length) ^ (((h >> 18) as u32) & self.segment_length_mask);
        let h2 = h0.wrapping_add(self.segment_length.wrapping_mul(2))
            ^ ((h as u32) & self.segment_length_mask);

        let v0 = *self
            .fingerprints
            .get(h0 as usize)
            .ok_or(BinaryFuseError::IndexOutOfBounds)?;
        let v1 = *self
            .fingerprints
            .get(h1 as usize)
            .ok_or(BinaryFuseError::IndexOutOfBounds)?;
        let v2 = *self
            .fingerprints
            .get(h2 as usize)
            .ok_or(BinaryFuseError::IndexOutOfBounds)?;

        Ok((v0 ^ v1 ^ v2) == fp)
    }

    /// Test whether a 32-byte SHA-256 blob digest is in the filter.
    pub fn contains_digest(&self, digest: &[u8; 32]) -> Result<bool, BinaryFuseError> {
        self.contains_key(sha256_to_key(digest))
    }

    /// Test whether a 64-character hex SHA-256 blob hash is in the filter.
    pub fn contains_hex(&self, hex_hash: &str) -> Result<bool, BinaryFuseError> {
        self.contains_key(sha256_hex_to_key(hex_hash)?)
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    use xorf::Filter;

    use super::*;

    const HASH_EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const HASH_HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    const HASH_WORLD: &str = "486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7";

    #[test]
    fn golden_vector_1_empty_filter() {
        let expected = hex::decode(
            "42464600011000000000000000000000\
             00000000000000000000000000000000",
        )
        .unwrap();

        let empty = BinaryFuseFilter::empty();
        let encoded = empty.to_bytes().unwrap();
        assert_eq!(encoded, expected);

        let decoded = BinaryFuseFilter::from_bytes(&expected).unwrap();
        assert_eq!(decoded, empty);
        assert!(!decoded.contains_hex(HASH_EMPTY).unwrap());
    }

    #[test]
    fn golden_vector_2_two_element_filter() {
        let wire = hex::decode(
            "4246460001100000efcdab8967452301\
             0400000003000000040000000c000000\
             341200002ecc00000000000078560000\
             118a000000000000",
        )
        .unwrap();

        let decoded = BinaryFuseFilter::from_bytes(&wire).unwrap();
        assert_eq!(decoded.seed, 0x0123_4567_89ab_cdef);
        assert_eq!(decoded.segment_length, 4);
        assert_eq!(decoded.segment_length_mask, 3);
        assert_eq!(decoded.segment_count_length, 4);
        assert_eq!(decoded.fingerprints.len(), 12);
        assert_eq!(decoded.to_bytes().unwrap(), wire);

        assert!(decoded.contains_hex(HASH_EMPTY).unwrap());
        assert!(decoded.contains_hex(HASH_HELLO).unwrap());
        assert!(!decoded.contains_hex(HASH_WORLD).unwrap());
    }

    #[test]
    fn golden_vector_3_xorf_built_filter() {
        let wire = hex::decode(
            "4246460001100000c15c0289ec2d0a91\
             0400000003000000040000000c000000\
             99404886925748c090a45b7db3333c82\
             8b424f2228e776ca",
        )
        .unwrap();

        let decoded = BinaryFuseFilter::from_bytes(&wire).unwrap();
        assert!(decoded.contains_hex(HASH_EMPTY).unwrap());
        assert!(decoded.contains_hex(HASH_HELLO).unwrap());
        assert!(!decoded.contains_hex(HASH_WORLD).unwrap());
    }

    #[test]
    fn deduplicates_identical_64bit_prefix_keys() {
        let h1 = "e3b0c44298fc1c14000000000000000000000000000000000000000000000001".to_string();
        let h2 = "e3b0c44298fc1c14ffffffffffffffffffffffffffffffffffffffffffffffff".to_string();
        let filter = BinaryFuseFilter::build_from_hex_hashes(&[h1.clone(), h2.clone()])
            .expect("duplicate 64-bit prefix keys must deduplicate cleanly");
        assert!(filter.contains_hex(&h1).unwrap());
        assert!(filter.contains_hex(&h2).unwrap());
    }

    #[test]
    fn xorf_roundtrip_matches_exactly() {
        let present: Vec<String> = (0u32..500)
            .map(|i| hex::encode(Sha256::digest(format!("present-{i}").as_bytes())))
            .collect();
        let absent: Vec<String> = (0u32..200)
            .map(|i| hex::encode(Sha256::digest(format!("absent-{i}").as_bytes())))
            .collect();
        let present_keys: Vec<u64> = present
            .iter()
            .map(|h| sha256_hex_to_key(h).unwrap())
            .collect();

        let built = BinaryFuseFilter::build_from_hex_hashes(&present).unwrap();
        let wire = built.to_bytes().unwrap();
        let decoded = BinaryFuseFilter::from_bytes(&wire).unwrap();
        assert_eq!(decoded, built);

        for hash in &present {
            assert!(decoded.contains_hex(hash).unwrap());
        }

        let xf = BinaryFuse16::try_from(&present_keys).unwrap();
        let w = BinaryFuseFilter::from_xorf(&xf).to_bytes().unwrap();
        let d = BinaryFuseFilter::from_bytes(&w).unwrap();
        for h in &absent {
            let k = sha256_hex_to_key(h).unwrap();
            assert_eq!(d.contains_key(k).unwrap(), xf.contains(&k));
        }
    }

    #[test]
    fn rejects_malformed_buffers() {
        fn raw_wire(
            bits: u8,
            seed: u64,
            seg_len: u32,
            seg_mask: u32,
            seg_cnt_len: u32,
            fp_count: u32,
        ) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&MAGIC);
            out.push(VERSION);
            out.push(bits);
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&seed.to_le_bytes());
            out.extend_from_slice(&seg_len.to_le_bytes());
            out.extend_from_slice(&seg_mask.to_le_bytes());
            out.extend_from_slice(&seg_cnt_len.to_le_bytes());
            out.extend_from_slice(&fp_count.to_le_bytes());
            out.resize(HEADER_LEN + (fp_count as usize) * 2, 0);
            out
        }

        let valid = BinaryFuseFilter::empty().to_bytes().unwrap();

        assert_eq!(
            BinaryFuseFilter::from_bytes(&valid[..31]),
            Err(BinaryFuseError::BufferTooShort)
        );

        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        assert_eq!(
            BinaryFuseFilter::from_bytes(&bad_magic),
            Err(BinaryFuseError::InvalidMagic)
        );

        let mut bad_ver = valid.clone();
        bad_ver[4] = 2;
        assert_eq!(
            BinaryFuseFilter::from_bytes(&bad_ver),
            Err(BinaryFuseError::UnsupportedVersion(2))
        );

        // v1 rejects any fingerprint_bits != 16 (including 8 and 32)
        for unsupported in [8u8, 24, 32] {
            let mut bad_bits = valid.clone();
            bad_bits[5] = unsupported;
            assert_eq!(
                BinaryFuseFilter::from_bytes(&bad_bits),
                Err(BinaryFuseError::UnsupportedBits(unsupported))
            );
        }

        let mut bad_flags = valid.clone();
        bad_flags[6] = 1;
        assert_eq!(
            BinaryFuseFilter::from_bytes(&bad_flags),
            Err(BinaryFuseError::UnsupportedFlags(1))
        );

        let mut non_canonical_empty = valid.clone();
        non_canonical_empty[8] = 1;
        assert_eq!(
            BinaryFuseFilter::from_bytes(&non_canonical_empty),
            Err(BinaryFuseError::NonCanonicalEmptyFilter)
        );

        let mut extra = valid;
        extra.push(0);
        assert_eq!(
            BinaryFuseFilter::from_bytes(&extra),
            Err(BinaryFuseError::LengthMismatch {
                expected: 32,
                actual: 33
            })
        );

        assert_eq!(
            BinaryFuseFilter {
                seed: 1,
                segment_length: 0,
                segment_length_mask: 0,
                segment_count_length: 0,
                fingerprints: Vec::new(),
            }
            .to_bytes(),
            Err(BinaryFuseError::NonCanonicalEmptyFilter)
        );

        assert_eq!(
            BinaryFuseFilter::from_bytes(&raw_wire(16, 1, 3, 2, 3, 9)),
            Err(BinaryFuseError::InvalidSegmentLength)
        );
        assert_eq!(
            BinaryFuseFilter::from_bytes(&raw_wire(16, 1, 4, 2, 4, 12)),
            Err(BinaryFuseError::InvalidSegmentLengthMask)
        );
        assert_eq!(
            BinaryFuseFilter::from_bytes(&raw_wire(16, 1, 4, 3, 5, 13)),
            Err(BinaryFuseError::InvalidSegmentCountLength)
        );
        assert_eq!(
            BinaryFuseFilter::from_bytes(&raw_wire(16, 1, 4, 3, 8, 12)),
            Err(BinaryFuseError::InvalidHeaderBounds)
        );
        assert_eq!(
            BinaryFuseFilter::from_bytes(&raw_wire(16, 1, 4, 3, 4, 16)),
            Err(BinaryFuseError::InvalidHeaderBounds)
        );
    }
}
