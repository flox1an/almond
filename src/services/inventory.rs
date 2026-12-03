//! BUD-14 `GET /inventory`: Bloom filter profile `BLMF` v1, algorithm 1
//! (domain-separated SHA-256 double hashing). Reference implementation of
//! <https://github.com/hzrd149/blossom/pull/120> for comparison with the
//! Binary Fuse `/filter` endpoint.

use sha2::{Digest, Sha256};

pub const MAGIC: [u8; 4] = *b"BLMF";
pub const HEADER_LEN: usize = 32;
const DOMAIN: &[u8] = b"blossom/inventory/v1\0";
/// Target false-positive probability (the BUD recommends 1% or lower).
const TARGET_FP: f64 = 0.01;

/// Bit positions for `hash`: `h1 + i*h2 mod m`, computed exactly in u128.
fn positions(hash: &[u8; 32], m: u64, k: u8) -> impl Iterator<Item = u64> {
    let d = Sha256::new()
        .chain_update(DOMAIN)
        .chain_update(hash)
        .finalize();
    let h1 = u64::from_le_bytes(d[0..8].try_into().expect("8 bytes"));
    let h2 = u64::from_le_bytes(d[8..16].try_into().expect("8 bytes")) | 1;
    let m = u128::from(m);
    let step = u128::from(h2) % m;
    let mut pos = u128::from(h1) % m;
    (0..k).map(move |_| {
        let current = pos;
        pos = (pos + step) % m;
        current as u64
    })
}

/// `(m, k)` for `n` hashes per the BUD's sizing formulas; `n = 0` is the
/// mandated `(8, 1)`.
fn size(n: usize) -> (u64, u8) {
    if n == 0 {
        return (8, 1);
    }
    let ln2 = std::f64::consts::LN_2;
    let n = n as f64;
    let bits = (-n * TARGET_FP.ln() / (ln2 * ln2)).ceil();
    let m = ((bits / 8.0).ceil() as u64 * 8).max(256);
    let k = ((m as f64 / n * ln2 + 0.5).floor() as u8).clamp(1, 32);
    (m, k)
}

/// Serialize the filter for distinct `hashes` using explicit parameters.
fn build_with(hashes: &[[u8; 32]], snapshot_at: u64, m: u64, k: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + (m / 8) as usize);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[1, 1, k, 0]);
    out.extend_from_slice(&snapshot_at.to_le_bytes());
    out.extend_from_slice(&(hashes.len() as u64).to_le_bytes());
    out.extend_from_slice(&m.to_le_bytes());
    out.resize(HEADER_LEN + (m / 8) as usize, 0);
    for hash in hashes {
        for pos in positions(hash, m, k) {
            out[HEADER_LEN + (pos / 8) as usize] |= 1 << (pos % 8);
        }
    }
    out
}

/// Serialize the inventory for `hashes`, which MUST be distinct.
#[must_use]
pub fn build(hashes: &[[u8; 32]], snapshot_at: u64) -> Vec<u8> {
    let (m, k) = size(hashes.len());
    build_with(hashes, snapshot_at, m, k)
}

/// Client side: `Ok(true)` = possibly present, `Ok(false)` = absent from the
/// snapshot, `Err` = the body is not a valid v1 inventory.
pub fn contains(body: &[u8], hash: &[u8; 32]) -> Result<bool, &'static str> {
    if body.len() < HEADER_LEN || body[0..4] != MAGIC {
        return Err("bad magic or truncated header");
    }
    if body[4] != 1 || body[5] != 1 || body[7] != 0 {
        return Err("unsupported version, algorithm or reserved byte");
    }
    let k = body[6];
    let m = u64::from_le_bytes(body[24..32].try_into().expect("8 bytes"));
    if !(1..=32).contains(&k) || m == 0 || m % 8 != 0 {
        return Err("invalid parameters");
    }
    if u64::try_from(body.len()).ok() != (m / 8).checked_add(HEADER_LEN as u64) {
        return Err("length does not match header");
    }
    Ok(positions(hash, m, k)
        .all(|pos| body[HEADER_LEN + (pos / 8) as usize] & (1 << (pos % 8)) != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> [u8; 32] {
        hex::decode(s).unwrap().try_into().unwrap()
    }

    const A: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const B: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    const ABSENT: &str = "486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7";

    // BUD-14 test vectors.
    #[test]
    fn two_hash_vector() {
        let body = build_with(&[h(A), h(B)], 1_700_000_000, 64, 3);
        assert_eq!(
            hex::encode(&body),
            "424c4d460101030000f1536500000000020000000000000040000000000000000820044002800000"
        );
        assert!(contains(&body, &h(A)).unwrap());
        assert!(contains(&body, &h(B)).unwrap());
        assert!(!contains(&body, &h(ABSENT)).unwrap());
    }

    #[test]
    fn non_power_of_two_bitmap_does_not_wrap_at_64_bits() {
        let body = build_with(&[h(A), h(B)], 1_700_000_000, 72, 3);
        assert_eq!(hex::encode(&body[HEADER_LEN..]), "884020020000040000");
    }

    #[test]
    fn empty_inventory_vector() {
        let body = build(&[], 1_700_000_000);
        assert_eq!(
            hex::encode(&body),
            "424c4d460101010000f15365000000000000000000000000080000000000000000"
        );
        assert!(!contains(&body, &h(A)).unwrap());
    }

    #[test]
    fn sized_filter_has_no_false_negatives_and_low_false_positives() {
        let hashes: Vec<[u8; 32]> = (0u32..5000)
            .map(|i| Sha256::digest(i.to_le_bytes()).into())
            .collect();
        let body = build(&hashes, 1);
        assert!(hashes.iter().all(|x| contains(&body, x).unwrap()));
        let fps = (5000u32..15000)
            .filter(|i| contains(&body, &Sha256::digest(i.to_le_bytes()).into()).unwrap())
            .count();
        assert!(fps < 300, "{fps} false positives in 10000 absent queries");
    }

    #[test]
    fn rejects_malformed_bodies() {
        let mut body = build(&[h(A)], 1);
        body.pop();
        assert!(contains(&body, &h(A)).is_err());
    }
}
