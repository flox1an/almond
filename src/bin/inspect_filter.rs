/// Binary to inspect the `BFF\0` v1 wire format of a 16-bit Binary Fuse filter.
/// Usage: `cargo run --bin inspect_filter`
use almond::services::binary_fuse::{sha256_hex_to_key, BinaryFuseFilter, FINGERPRINT_BITS};

fn main() {
    let test_hashes = vec![
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string(),
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_string(),
    ];

    println!("Input SHA-256 keys (first 8 bytes, Little-Endian u64):");
    for (i, hash) in test_hashes.iter().enumerate() {
        let key = sha256_hex_to_key(hash).expect("valid sha256");
        println!("  [{i}] {hash} -> 0x{key:016x}");
    }

    let filter =
        BinaryFuseFilter::build_from_hex_hashes(&test_hashes).expect("Failed to build filter");
    let wire = filter.to_bytes().expect("Failed to encode filter");
    let decoded = BinaryFuseFilter::from_bytes(&wire).expect("Failed to decode filter");

    println!("\nHeader (BFF\\0 v1):");
    println!("  fingerprint_bits:     {FINGERPRINT_BITS}");
    println!("  seed:                 0x{:016x}", decoded.seed);
    println!("  segment_length:       {}", decoded.segment_length);
    println!("  segment_length_mask:  {}", decoded.segment_length_mask);
    println!("  segment_count_length: {}", decoded.segment_count_length);
    println!("  fingerprint_count:    {}", decoded.fingerprints.len());

    println!("\nWire payload ({} bytes):", wire.len());
    for (i, chunk) in wire.chunks(16).take(8).enumerate() {
        print!("  {:04x}: ", i * 16);
        for byte in chunk {
            print!("{byte:02x} ");
        }
        println!();
    }

    println!("\nRound-trip contains checks:");
    for hash in &test_hashes {
        println!(
            "  {hash}: {}",
            decoded.contains_hex(hash).expect("contains")
        );
    }
    let absent = "486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7";
    println!(
        "  {absent} (absent): {}",
        decoded.contains_hex(absent).expect("contains")
    );
}
