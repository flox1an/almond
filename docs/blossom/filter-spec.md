# Blossom Binary Fuse Filter Specification

- **Status:** Draft / Proposed
- **Version:** 1
- **Scope:** Language-agnostic binary wire format, HTTP transport, operational semantics, design rationale, and deterministic evaluation algorithm for Blossom 16-bit Binary Fuse Filters (`GET /filter`).

---

## 1. Overview & Motivation

Standard Blossom blob existence checks use `HEAD /<sha256>`. While simple, checking a large local library against a server reveals the exact set of hashes a client is interested in and requires one HTTP round-trip per blob.

The `GET /filter` endpoint provides a **single-request, client-privacy-preserving alternative**: the server publishes a compact **16-bit Binary Fuse Filter** snapshot covering a defined set of blobs, and clients evaluate membership queries locally offline.

### Privacy Direction & Scope

The privacy guarantee is explicitly directional:

- **What it protects:** The server does not learn which individual blob hashes a client queries after downloading the filter.
- **What it exposes:** Any recipient of the filter can test arbitrary known SHA-256 hashes offline against the server's published inventory without further requests.

Therefore, the published snapshot is **public and caller-independent**: every client receives the same filter, without authorization. It MUST only include blobs whose existence is permitted to be publicly discoverable (never private, tenant-scoped, or access-restricted blobs).

### Membership Semantics

A 16-bit Binary Fuse Filter is an immutable probabilistic set-membership structure (~18 bits / ~2.25 bytes per blob, $O(1)$ lookup with 3 array reads + 2 XORs):

- **`false` — definitely absent** from the published snapshot (zero false negatives for a correctly built snapshot).
- **`true` — maybe present** in the published snapshot.

> **Statistical note (base-rate effect):** The per-query false positive rate of $1 / 2^{16} \approx 0.0015\%$ is the probability of a positive answer **given that the queried blob is absent**, not the probability that a blob is present given a positive answer. If a client tests 1,000,000 candidate hashes of which only 1 is actually on the server, it should expect ~15 false positives alongside the 1 true hit. For workflows where completeness matters (such as mirroring or backup verification), clients MUST confirm positive hits with `HEAD /<sha256>` rather than assuming presence.

Version 1 standardizes **16-bit fingerprints exclusively** (`fingerprint_bits = 16`). Every v1 client interoperates with every v1 server without negotiation or fallback.

---

## 2. Design Rationale & Trade-offs

Protocol specifications outlive individual server implementations. This section documents **why** each design choice was made and how it compares to alternatives.

### 2.1 Why Binary Instead of JSON or a Hash List?

The primary reason to serve a Binary Fuse Filter instead of a raw SHA-256 hash list is **payload size**. Text encodings undo that advantage:

| Representation (for 1,000,000 blobs) | Approximate Size | Overhead vs. Raw Binary | Notes |
| :--- | :--- | :--- | :--- |
| Raw SHA-256 list (32 B/hash) | ~32.0 MB | ~14.2× | Exact, no false positives, large |
| JSON array of hex SHA-256 strings | ~67.0 MB | ~29.8× | High bandwidth & parse cost |
| JSON array of integer fingerprints | ~6.6 MB | ~2.9× | Slow parsing, high memory |
| Base64-encoded Binary Fuse 16 in JSON | ~3.0 MB | +33% | Extra copy + decode in browsers |
| **Raw Binary Fuse 16 (this spec)** | **~2.25 MB** | **Baseline (1.0×)** | **Zero-copy capable, instant load** |

### 2.2 Why 16-Bit Fingerprints Only in v1?

For a server storing **1,000,000 blobs**, the trade-off across Binary Fuse bit widths looks like this:

| Variant | Snapshot Download Size | Expected False Positives (per 1M absent queries) |
| :--- | :--- | :--- |
| 8-bit | ~1.13 MB | ~3,906 |
| **16-bit (v1)** | **~2.25 MB** | **~15** |
| 32-bit | ~4.50 MB | ~0.00023 |

- **16-bit hits the sweet spot:** Compared to 8-bit, a 16-bit snapshot costs ~1.1 MB more to download but eliminates ~3,890 unnecessary `HEAD` confirmation requests across 1M absent candidates. Moving from 16-bit to 32-bit costs another ~2.25 MB to save only ~15 requests—and mirroring clients still need `HEAD` confirmation on positive hits regardless.
- **Guaranteed interoperability:** Allowing optional variants in v1 creates an interoperability gap where a conformant 8-bit-only server and a conformant 16-bit-only client cannot talk to each other. Fixing v1 to 16-bit guarantees that every v1 client works with every v1 server with zero negotiation and simpler decoders.
- **Room for future evolution:** The `fingerprint_bits` byte (`0x05`) is retained in the 32-byte header so a future specification version could introduce 8-bit (e.g., if real-world mobile clients show snapshot download size is a bottleneck) without changing the header layout.

### 2.3 Why a Custom 32-Byte Binary Format Instead of an Existing Encoding?

A 16-bit Binary Fuse Filter is not a nested document with optional fields—it is **five scalar parameters** followed by **one flat array of `u16` values** (`99.9%+` of the payload). General-purpose encodings trade compactness and simplicity for schema flexibility this format never needs:

| Encoding | Size Overhead on `u16` Array | JS `u64` Handling | Client Dependencies | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| **JSON** | ~190% (decimal text) | Loses precision $> 2^{53}$ | None | Far too large |
| **MessagePack** | Up to **+50%** (1-byte type tag per `u16`) | Often decoded as `Number` (loses bits $> 2^{53}$) | External library | Defeats Fuse compactness; fragile `u64` |
| **CBOR** | Up to +50% unless RFC 8746 Typed Arrays are used | Depends on parser | External library | Typed Array support is inconsistent |
| **Protobuf / FlatBuffers** | Varint overhead on random `u16`s (Protobuf) | Often strings in JS | Runtime + `.proto` codegen | Heavy toolchain for 5 ints + 1 array |
| **Rust `bincode`** | Minimal | Manual `DataView` | Tied to Rust crate layout | Not cross-language; breaks on crate updates |
| **Custom 32-Byte Header (this spec)** | **0%** (32 B fixed) | Exact `DataView.getBigUint64` (`BigInt`) | **Zero** | **Smallest, simplest, zero-dependency** |

Crucially, **an existing serializer would not avoid writing a specification**. Even with Protobuf or CBOR, a client only receives `{ seed, segment_length, ..., fingerprints }`—the spec would *still* have to define how SHA-256 maps to `u64`, the exact mixing constants, and the `h0`/`h1`/`h2` formulas. Specifying a fixed 32-byte header adds five lines to the spec and removes every external dependency from every client.

### 2.4 Why Little-Endian Instead of Big-Endian (Network Byte Order)?

All multi-byte integers in this specification are **unsigned Little-Endian (LE)**:

- Practically all modern client and server architectures (x86_64, ARM64 / Apple Silicon, Android/iOS devices, WebAssembly) are Little-Endian.
- Because the header is exactly **32 bytes** (`0x20`, a multiple of 2, 4, and 8), the fingerprint array starts at a 32-byte offset relative to the beginning of the filter. Little-Endian hosts can map a typed array (`Uint16Array`, `&[u16]`) directly over the payload with **zero copying and zero byte-swapping** whenever the underlying buffer's start address (or `byteOffset`) is also suitably aligned.
- Portable code using `DataView.getUint16(off, true)`, `u16::from_le_bytes`, or `struct.unpack_from("<H", ...)` works identically on both Little-Endian and Big-Endian CPUs and at arbitrary buffer offsets.

### 2.5 Why MurmurHash3 (`fmix64`) + `seed` Instead of Slicing SHA-256 Directly?

Blossom blobs are already identified by cryptographic SHA-256 digests, so it is natural to ask why we do not slice `h0`, `h1`, `h2`, and `fp` straight out of the SHA-256 bytes.

1. **Construction retries on peeling stalls:** Building a Binary Fuse Filter runs a linear-time peeling algorithm over the 3-hypergraph defined by `(h0, h1, h2)` for all keys. For some key sets, the induced 3-hypergraph contains a non-empty 2-core (a cycle where every remaining vertex has degree $\ge 2$), causing peeling to stall even if the underlying linear system might otherwise be solvable. When peeling stalls, the builder chooses a different `seed` to produce a new slot assignment and retries until peeling succeeds. If slot positions were derived directly from immutable SHA-256 bits, a server whose blob set triggers a peeling stall could **never** build a filter.
2. **Why `fmix64` instead of `SHA-256(seed || digest)`?**
   - **Speed:** `fmix64` uses 3 shifts, 3 XORs, and 2 multiplications (~1–2 ns per lookup), whereas SHA-256 takes hundreds of operations.
   - **Avalanche independence:** Adding `key + seed` alone only perturbs low bits unless mixed. `fmix64` provides full 64-bit avalanche so changing `seed` independently redistributes `fp` (low 16 bits), `h2` (low bits), `h1` (middle bits from bit 18), and `h0` (high bits via 128-bit multiply-high).
   - **Ecosystem alignment:** `fmix64` is the exact mixer used by the Binary Fuse Filter paper (Graf & Lemire, 2022) and standard reference libraries (`xorf`, `FastFilter/xor_singleheader`, `FastFilter/xorfilter`).
3. **Note on seed predictability:** The primary purpose of `seed` is enabling construction retries, not cryptographic unpredictability. For example, Rust's `xorf` crate starts its candidate seed sequence deterministically (`rng = 1` via `splitmix64`). Servers SHOULD initialize their builder's seed search from a cryptographically random seed rather than a fixed constant, so crafted SHA-256 prefixes cannot force repeated peeling stalls (adversarial hash-flooding).

Because only the builder knows which `seed` succeeded during construction, the server writes that `seed` into the 32-byte header (bytes `0x08..0x10`). Clients read `seed` from the header and pass it to `mix(key, seed)` to reproduce the exact same `(h0, h1, h2, fp)` values.

### 2.6 Why No HTTP Compression (`gzip`, `br`, `zstd`)?

Fingerprints in a Binary Fuse Filter are uniformly distributed with near-maximum entropy. Applying `gzip`, `brotli`, or `zstd` typically reduces size by `< 1%` while spending CPU on both server and client. Servers SHOULD serve `/filter` uncompressed, without a `Content-Encoding` header.

### 2.7 Why a Binary Fuse Filter Instead of a Bloom Filter?

A Bloom filter at the commonly targeted 1% false-positive rate is smaller (~1.2 MB for 1,000,000 blobs), but it produces ~10,000 false positives per 1,000,000 absent queries, ~650× more than Binary Fuse 16 (~15), and every one of them costs a confirming `HEAD` request. Matching the ~0.0015% rate of Binary Fuse 16 would require ~23 bits per blob in a Bloom filter (~2.9 MB), so Binary Fuse 16 is both more accurate at a given size and smaller at a given accuracy, with a fixed 3-read lookup instead of a tunable number of hash probes.

---

## 3. HTTP Transport & Snapshot Semantics

### 3.1 Snapshot Guarantees

A published filter represents a **consistent point-in-time snapshot** of the server's scoped blob index at the time it was built—not a live transactional view. Blobs uploaded after the snapshot timestamp may return `false`, and blobs deleted after the snapshot timestamp may still return `true` until the next rebuild.

- Servers MUST construct a new filter completely before publishing it atomically.
- **Failure handling:** If filter construction fails, a server MUST NOT emit a valid empty 32-byte filter as a fallback. It MUST either continue serving the last valid snapshot or respond with an HTTP error (`500 Internal Server Error` or `503 Service Unavailable`).

### 3.2 Request & Response

Unconditional fetch:

```http
GET /filter HTTP/1.1
Host: blossom.example.com
Accept: application/octet-stream
```

```http
HTTP/1.1 200 OK
Content-Type: application/octet-stream
Content-Length: 2261024
ETag: "9f86d081884c7d659a2feaa0c55ad015"
Last-Modified: Thu, 03 Dec 2026 13:25:00 GMT
Cache-Control: public, max-age=60

<binary BFF\0 payload>
```

Conditional revalidation:

```http
GET /filter HTTP/1.1
Host: blossom.example.com
Accept: application/octet-stream
If-None-Match: "9f86d081884c7d659a2feaa0c55ad015"
```

```http
HTTP/1.1 304 Not Modified
ETag: "9f86d081884c7d659a2feaa0c55ad015"
Last-Modified: Thu, 03 Dec 2026 13:25:00 GMT
Cache-Control: public, max-age=60
```

- **`Content-Type`:** MUST be `application/octet-stream`.
- **`ETag`:** Servers MUST include a content-derived `ETag` and SHOULD support `If-None-Match` conditional requests returning `304 Not Modified`.
- **`Last-Modified`:** Servers SHOULD include an RFC 9110 `Last-Modified` HTTP-date recording when the underlying snapshot was built, allowing clients to judge snapshot staleness without enlarging the binary header.
- **`Cache-Control`:** The snapshot is identical for every caller, so `Cache-Control: public, max-age=<seconds>` is appropriate.
- **Compression:** Servers SHOULD NOT apply `gzip`, `br`, or `zstd` content-encoding to `/filter`.

### 3.3 Access & Errors

- `/filter` requires no authorization. Servers MUST NOT vary the snapshot by caller, `Authorization` header, or any other request credential.
- If the server does not support `/filter`, it MUST respond with `404 Not Found`.

---

## 4. Wire Format (Byte Layout)

All multi-byte integers in both the header and the payload **MUST** be encoded as **unsigned Little-Endian (LE)**.

### 4.1 Header Structure (32 Bytes Fixed)

| Offset | Size | Type | Field | Description |
| :--- | :--- | :--- | :--- | :--- |
| `0x00` | 4 B | `[u8; 4]` | `magic` | ASCII `"BFF\0"` (`0x42 0x46 0x46 0x00`). Identifies the format. |
| `0x04` | 1 B | `u8` | `version` | Wire format version. MUST be `1` (`0x01`). |
| `0x05` | 1 B | `u8` | `fingerprint_bits` | Bit width per fingerprint. MUST be `16` (`0x10`) in v1. |
| `0x06` | 2 B | `u16 LE` | `flags` | Reserved bitfield for future extensions. MUST be `0` (`0x0000`). |
| `0x08` | 8 B | `u64 LE` | `seed` | 64-bit seed chosen by the builder during filter construction. |
| `0x10` | 4 B | `u32 LE` | `segment_length` | Length of one segment (power of two when non-empty). |
| `0x14` | 4 B | `u32 LE` | `segment_length_mask` | Bitmask equal to `segment_length - 1` (when non-empty). |
| `0x18` | 4 B | `u32 LE` | `segment_count_length` | `segment_count * segment_length`, used as the multiplier for `h0`. |
| `0x1C` | 4 B | `u32 LE` | `fingerprint_count` | Number of elements ($N$) in the `fingerprints` array. |

### 4.2 Payload Structure

| Offset | Size | Type | Field | Description |
| :--- | :--- | :--- | :--- | :--- |
| `0x20` | $N \times 2$ B | `[u16 LE; N]` | `fingerprints` | Tightly packed array of `fingerprint_count` unsigned 16-bit Little-Endian integers, with no per-element framing or padding. |

> **Relative alignment:** The 32-byte header (`0x20`) places `fingerprints` at a 32-byte offset relative to the start of the filter. Zero-copy typed-array views (`Uint16Array`, `&[u16]`) are valid when the buffer's start address (or `byteOffset`) is also suitably aligned; `DataView` and byte-slice decoders work regardless of buffer alignment.

### 4.3 Validation Rules & Canonical Empty Filters

> **Size limit:** `fingerprint_count` is a `u32`, so a header can announce a payload of up to ~8 GiB. Clients SHOULD enforce a maximum accepted response size (checking `Content-Length` and the header's `fingerprint_count`, and aborting while streaming) before allocating buffers.

Before accepting a filter or evaluating any lookup, a decoder **MUST** validate the received buffer `buf` using overflow-safe arithmetic (at least 64-bit unsigned integer width):

1. `buf.len() >= 32`
2. `buf[0..4] == [0x42, 0x46, 0x46, 0x00]` (`"BFF\0"`)
3. `version == 1`
4. `fingerprint_bits == 16` (v1 decoders MUST reject all other values, including `8` and `32`)
5. `flags == 0` (v1 decoders MUST reject unknown non-zero flags)
6. `buf.len() == 32 + (fingerprint_count * 2)`
7. **If `fingerprint_count == 0` (canonical empty filter):**
   - `seed == 0`
   - `segment_length == 0`
   - `segment_length_mask == 0`
   - `segment_count_length == 0`
   - Decoders MUST reject buffers with `fingerprint_count == 0` and any non-zero geometry field or seed.
8. **If `fingerprint_count > 0` (non-empty filter):**
   - `segment_length > 0` and `(segment_length & (segment_length - 1)) == 0` (power of two)
   - `segment_length_mask == segment_length - 1`
   - `segment_count_length > 0`
   - `segment_count_length % segment_length == 0` (ensures every segment is complete so XOR perturbation with `segment_length_mask` cannot cross past the final segment)
   - `fingerprint_count == segment_count_length + 2 * segment_length` (exact full-segment layout; guarantees $0 \le h_0, h_1, h_2 < \text{fingerprint\_count}$ for all 64-bit hashes)

**Empty filter representation:** When a server's snapshot contains 0 blobs, it MUST emit the canonical **32-byte header** with `fingerprint_bits = 16`, `fingerprint_count = 0`, `seed = 0`, `segment_length = 0`, `segment_length_mask = 0`, `segment_count_length = 0`, and 0 payload bytes. Clients MUST return `false` for all `contains()` calls on an empty filter.

---

## 5. Evaluation Algorithm (`contains`)

All operations below use **unsigned wrapping integer arithmetic** (`mod 2^64` for 64-bit, `mod 2^32` for 32-bit). `>>` denotes unsigned (logical) right shift.

### Step 1: SHA-256 Digest to 64-Bit Key

Given a blob's 32-byte SHA-256 digest `digest[0..32]` (decoded from its 64-character hex Blossom ID):

```text
key = u64_le(digest[0..8])
```

That is, the first 8 bytes of the raw SHA-256 digest interpreted as an unsigned 64-bit **Little-Endian** integer.

> **64-bit prefix collisions:** Two distinct SHA-256 digests that share the same first 8 bytes map to the same `u64` key under every `seed`. Builders MUST deduplicate derived `u64` keys before filter construction so colliding prefixes are treated as a single key. The full 32-byte SHA-256 digest remains authoritative for blob identity.

### Step 2: Hash Mixing (`mix`)

Combine `key` with the header's `seed` and apply the MurmurHash3 64-bit finalizer (`fmix64`):

```text
h = (key + seed) mod 2^64
h = h ^ (h >> 33)
h = (h * 0xff51afd7ed558ccd) mod 2^64
h = h ^ (h >> 33)
h = (h * 0xc4ceb9fe1a85ec53) mod 2^64
h = h ^ (h >> 33)
```

### Step 3: Expected 16-Bit Fingerprint (`fp`)

Fold the upper and lower 32-bit halves of `h` and take the low 16 bits:

```text
fp = ((h ^ (h >> 32)) & 0xffff) as u16
```

### Step 4: Three Slot Indices (`h0`, `h1`, `h2`)

Compute the three array indices:

```text
// High 64 bits of the 128-bit unsigned product (h * segment_count_length)
h0 = ((u128(h) * u128(segment_count_length)) >> 64) as u32

// Adjacent segments with XOR perturbation
h1 = ((h0 + segment_length) ^ (((h >> 18) as u32) & segment_length_mask)) mod 2^32
h2 = ((h0 + 2 * segment_length) ^ ((h as u32) & segment_length_mask)) mod 2^32
```

### Step 5: Bounds Check & XOR Lookup

1. If `fingerprint_count == 0`, return `false`.
2. Verify `h0 < fingerprint_count`, `h1 < fingerprint_count`, and `h2 < fingerprint_count` (guaranteed by §4.3 validation, retained as defense-in-depth).
3. Read `v0 = fingerprints[h0]`, `v1 = fingerprints[h1]`, `v2 = fingerprints[h2]` as unsigned 16-bit Little-Endian integers.
4. Return:

```text
(v0 ^ v1 ^ v2) == fp
```

---

## 6. Reference Implementations

All three implementations below enforce every §4.3 validation rule **at decode time**, require exact 32-byte SHA-256 digests, and have zero external dependencies.

### 6.1 Rust (Server: Writing & Client: Reading)

```rust
pub const MAGIC: [u8; 4] = *b"BFF\0";
pub const VERSION: u8 = 1;
pub const FINGERPRINT_BITS: u8 = 16;
pub const HEADER_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryFuseFilter {
    pub seed: u64,
    pub segment_length: u32,
    pub segment_length_mask: u32,
    pub segment_count_length: u32,
    pub fingerprints: Vec<u16>,
}

/// Convert a 32-byte SHA-256 digest to a 64-bit Little-Endian key.
pub fn sha256_to_key(digest: &[u8; 32]) -> u64 {
    u64::from_le_bytes(digest[0..8].try_into().unwrap())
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
    /// Create a canonical empty 16-bit filter.
    pub fn empty() -> Self {
        Self {
            seed: 0,
            segment_length: 0,
            segment_length_mask: 0,
            segment_count_length: 0,
            fingerprints: Vec::new(),
        }
    }

    /// Validate header geometry and canonical empty-filter invariants.
    pub fn validate(&self) -> Result<(), &'static str> {
        let count = u32::try_from(self.fingerprints.len())
            .map_err(|_| "fingerprint_count exceeds u32::MAX")?;
        if count == 0 {
            if self.seed != 0
                || self.segment_length != 0
                || self.segment_length_mask != 0
                || self.segment_count_length != 0
            {
                return Err("empty filter must have seed and all geometry fields set to 0");
            }
            return Ok(());
        }

        if self.segment_length == 0 || !self.segment_length.is_power_of_two() {
            return Err("segment_length must be a power of two");
        }
        if self.segment_length_mask != self.segment_length - 1 {
            return Err("segment_length_mask must equal segment_length - 1");
        }
        if self.segment_count_length == 0
            || self.segment_count_length % self.segment_length != 0
        {
            return Err("segment_count_length must be a non-zero multiple of segment_length");
        }
        let expected_slots = u64::from(self.segment_count_length)
            .checked_add(u64::from(self.segment_length).saturating_mul(2))
            .ok_or("geometry overflow")?;
        if expected_slots != u64::from(count) {
            return Err("fingerprint_count must equal segment_count_length + 2 * segment_length");
        }
        Ok(())
    }

    /// Server-side: validate and encode into the 32-byte header + raw LE u16 wire format.
    pub fn to_bytes(&self) -> Result<Vec<u8>, &'static str> {
        self.validate()?;
        let count = u32::try_from(self.fingerprints.len())
            .map_err(|_| "fingerprint_count exceeds u32::MAX")?;
        let mut out = Vec::with_capacity(HEADER_LEN + self.fingerprints.len() * 2);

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

    /// Client-side: validate and decode from the binary wire format.
    pub fn from_bytes(buf: &[u8]) -> Result<Self, &'static str> {
        if buf.len() < HEADER_LEN {
            return Err("buffer smaller than 32-byte header");
        }
        if buf[0..4] != MAGIC {
            return Err("invalid magic bytes");
        }
        if buf[4] != VERSION {
            return Err("unsupported version");
        }
        if buf[5] != FINGERPRINT_BITS {
            return Err("unsupported fingerprint_bits (v1 requires 16)");
        }
        if u16::from_le_bytes(buf[6..8].try_into().unwrap()) != 0 {
            return Err("unsupported non-zero flags");
        }

        let seed = u64::from_le_bytes(buf[8..16].try_into().unwrap());
        let segment_length = u32::from_le_bytes(buf[16..20].try_into().unwrap());
        let segment_length_mask = u32::from_le_bytes(buf[20..24].try_into().unwrap());
        let segment_count_length = u32::from_le_bytes(buf[24..28].try_into().unwrap());
        let fingerprint_count = u32::from_le_bytes(buf[28..32].try_into().unwrap()) as usize;

        let expected_len = fingerprint_count
            .checked_mul(2)
            .and_then(|n| n.checked_add(HEADER_LEN))
            .ok_or("payload size overflow")?;
        if buf.len() != expected_len {
            return Err("buffer length does not match header");
        }

        let fingerprints = buf[HEADER_LEN..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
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

    /// Client-side: test whether a 32-byte SHA-256 blob digest is in the filter.
    pub fn contains_digest(&self, digest: &[u8; 32]) -> Result<bool, &'static str> {
        if self.fingerprints.is_empty() {
            return Ok(false);
        }

        let key = sha256_to_key(digest);
        let h = fmix64(key.wrapping_add(self.seed));
        let fp = ((h ^ (h >> 32)) & 0xffff) as u16;

        let h0 = ((u128::from(h) * u128::from(self.segment_count_length)) >> 64) as u32;
        let h1 = h0
            .wrapping_add(self.segment_length)
            ^ (((h >> 18) as u32) & self.segment_length_mask);
        let h2 = h0
            .wrapping_add(self.segment_length.wrapping_mul(2))
            ^ ((h as u32) & self.segment_length_mask);

        let v0 = *self.fingerprints.get(h0 as usize).ok_or("h0 out of bounds")?;
        let v1 = *self.fingerprints.get(h1 as usize).ok_or("h1 out of bounds")?;
        let v2 = *self.fingerprints.get(h2 as usize).ok_or("h2 out of bounds")?;

        Ok((v0 ^ v1 ^ v2) == fp)
    }
}
```

> **Server note when building with `xorf`:** Sort and deduplicate derived `u64` keys (`keys.sort_unstable(); keys.dedup();`) before calling `xorf::BinaryFuse16::try_from(&keys)` so distinct SHA-256 hashes sharing the same 8-byte prefix are collapsed into a single key.

---

### 6.2 TypeScript (Browser & Node.js, Zero Dependencies)

Removing the type annotations yields equivalent plain JavaScript (ES2020+, requires `BigInt`).

```ts
const MASK_64 = 0xffffffffffffffffn;

export function hexToSha256Bytes(hex: string): Uint8Array {
  if (hex.length !== 64 || !/^[0-9a-f]{64}$/i.test(hex)) {
    throw new Error("Expected 64-character hex SHA-256 string");
  }
  const out = new Uint8Array(32);
  for (let i = 0; i < 32; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

export class BinaryFuseFilter {
  readonly seed: bigint;
  readonly segmentLength: number;
  readonly segmentLengthMask: number;
  readonly segmentCountLength: number;
  readonly fingerprintCount: number;

  private readonly view: DataView;

  constructor(input: ArrayBuffer | Uint8Array) {
    const bytes = input instanceof Uint8Array ? input : new Uint8Array(input);
    if (bytes.byteLength < 32) {
      throw new Error("Invalid BFF: buffer smaller than 32-byte header");
    }

    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    if (
      view.getUint8(0) !== 0x42 ||
      view.getUint8(1) !== 0x46 ||
      view.getUint8(2) !== 0x46 ||
      view.getUint8(3) !== 0x00
    ) {
      throw new Error("Invalid BFF: bad magic bytes");
    }
    if (view.getUint8(4) !== 1) {
      throw new Error(`Unsupported BFF version: ${view.getUint8(4)}`);
    }
    if (view.getUint8(5) !== 16) {
      throw new Error(`Unsupported fingerprint_bits: ${view.getUint8(5)} (v1 requires 16)`);
    }
    if (view.getUint16(6, true) !== 0) {
      throw new Error("Unsupported non-zero flags");
    }

    this.seed = view.getBigUint64(8, true);
    this.segmentLength = view.getUint32(16, true);
    this.segmentLengthMask = view.getUint32(20, true);
    this.segmentCountLength = view.getUint32(24, true);
    this.fingerprintCount = view.getUint32(28, true);

    const expectedBytes = 32n + BigInt(this.fingerprintCount) * 2n;
    if (BigInt(bytes.byteLength) !== expectedBytes) {
      throw new Error(
        `Invalid BFF: expected ${expectedBytes} bytes, got ${bytes.byteLength}`
      );
    }

    if (this.fingerprintCount === 0) {
      if (
        this.seed !== 0n ||
        this.segmentLength !== 0 ||
        this.segmentLengthMask !== 0 ||
        this.segmentCountLength !== 0
      ) {
        throw new Error(
          "Invalid BFF: empty filter must have seed and all geometry fields set to 0"
        );
      }
    } else {
      if (
        this.segmentLength === 0 ||
        (this.segmentLength & (this.segmentLength - 1)) !== 0
      ) {
        throw new Error("Invalid BFF: segment_length must be a power of two");
      }
      if (this.segmentLengthMask !== this.segmentLength - 1) {
        throw new Error("Invalid BFF: segment_length_mask mismatch");
      }
      if (
        this.segmentCountLength === 0 ||
        this.segmentCountLength % this.segmentLength !== 0
      ) {
        throw new Error(
          "Invalid BFF: segment_count_length must be a non-zero multiple of segment_length"
        );
      }
      if (
        BigInt(this.segmentCountLength) + 2n * BigInt(this.segmentLength) !==
        BigInt(this.fingerprintCount)
      ) {
        throw new Error(
          "Invalid BFF: fingerprint_count must equal segment_count_length + 2 * segment_length"
        );
      }
    }

    this.view = view;
  }

  contains(sha256: Uint8Array | string): boolean {
    if (this.fingerprintCount === 0) return false;

    const digest = typeof sha256 === "string" ? hexToSha256Bytes(sha256) : sha256;
    if (digest.byteLength !== 32) {
      throw new Error("SHA-256 digest must be exactly 32 bytes");
    }

    const key = new DataView(digest.buffer, digest.byteOffset, 8).getBigUint64(0, true);

    let h = (key + this.seed) & MASK_64;
    h ^= h >> 33n;
    h = (h * 0xff51afd7ed558ccdn) & MASK_64;
    h ^= h >> 33n;
    h = (h * 0xc4ceb9fe1a85ec53n) & MASK_64;
    h ^= h >> 33n;

    const fp = Number((h ^ (h >> 32n)) & 0xffffn);
    const h0 = Number((h * BigInt(this.segmentCountLength)) >> 64n);
    const h1 =
      ((h0 + this.segmentLength) ^
        (Number((h >> 18n) & 0xffffffffn) & this.segmentLengthMask)) >>>
      0;
    const h2 =
      ((h0 + 2 * this.segmentLength) ^
        (Number(h & 0xffffffffn) & this.segmentLengthMask)) >>>
      0;

    if (
      h0 >= this.fingerprintCount ||
      h1 >= this.fingerprintCount ||
      h2 >= this.fingerprintCount
    ) {
      throw new Error("Corrupt BFF: computed index out of bounds");
    }

    const v0 = this.view.getUint16(32 + h0 * 2, true);
    const v1 = this.view.getUint16(32 + h1 * 2, true);
    const v2 = this.view.getUint16(32 + h2 * 2, true);

    return (v0 ^ v1 ^ v2) === fp;
  }
}
```

---

### 6.3 Python 3 (Standard Library Only)

```python
import struct
from typing import Union

MAGIC = b"BFF\x00"
HEADER_FMT = "<4sBBHQIIII"
HEADER_LEN = 32
MASK_64 = (1 << 64) - 1
MASK_32 = (1 << 32) - 1


def _fmix64(h: int) -> int:
    h &= MASK_64
    h ^= h >> 33
    h = (h * 0xFF51AFD7ED558CCD) & MASK_64
    h ^= h >> 33
    h = (h * 0xC4CEB9FE1A85EC53) & MASK_64
    h ^= h >> 33
    return h


class BinaryFuseFilter:
    def __init__(self, data: bytes) -> None:
        if len(data) < HEADER_LEN:
            raise ValueError("Invalid BFF: buffer smaller than 32-byte header")

        (
            magic,
            version,
            bits,
            flags,
            seed,
            segment_length,
            segment_length_mask,
            segment_count_length,
            fingerprint_count,
        ) = struct.unpack_from(HEADER_FMT, data, 0)

        if magic != MAGIC:
            raise ValueError("Invalid BFF: bad magic bytes")
        if version != 1:
            raise ValueError(f"Unsupported BFF version: {version}")
        if bits != 16:
            raise ValueError(f"Unsupported fingerprint_bits: {bits} (v1 requires 16)")
        if flags != 0:
            raise ValueError(f"Unsupported non-zero flags: {flags}")

        expected_len = HEADER_LEN + fingerprint_count * 2
        if len(data) != expected_len:
            raise ValueError(
                f"Invalid BFF: expected {expected_len} bytes, got {len(data)}"
            )

        if fingerprint_count == 0:
            if (
                seed != 0
                or segment_length != 0
                or segment_length_mask != 0
                or segment_count_length != 0
            ):
                raise ValueError(
                    "Invalid BFF: empty filter must have seed and all geometry fields set to 0"
                )
        else:
            if segment_length == 0 or (segment_length & (segment_length - 1)) != 0:
                raise ValueError("Invalid BFF: segment_length must be a power of two")
            if segment_length_mask != segment_length - 1:
                raise ValueError("Invalid BFF: segment_length_mask mismatch")
            if segment_count_length == 0 or (segment_count_length % segment_length) != 0:
                raise ValueError(
                    "Invalid BFF: segment_count_length must be a non-zero multiple of segment_length"
                )
            if segment_count_length + 2 * segment_length != fingerprint_count:
                raise ValueError(
                    "Invalid BFF: fingerprint_count must equal segment_count_length + 2 * segment_length"
                )

        self.seed = seed
        self.segment_length = segment_length
        self.segment_length_mask = segment_length_mask
        self.segment_count_length = segment_count_length
        self.fingerprint_count = fingerprint_count
        self._buf = memoryview(data)

    def _read_fp(self, index: int) -> int:
        return struct.unpack_from("<H", self._buf, HEADER_LEN + index * 2)[0]

    def contains(self, sha256: Union[bytes, str]) -> bool:
        if self.fingerprint_count == 0:
            return False

        digest = bytes.fromhex(sha256) if isinstance(sha256, str) else sha256
        if len(digest) != 32:
            raise ValueError("SHA-256 digest must be exactly 32 bytes")

        (key,) = struct.unpack_from("<Q", digest, 0)
        h = _fmix64((key + self.seed) & MASK_64)
        fp = (h ^ (h >> 32)) & 0xFFFF

        h0 = (h * self.segment_count_length) >> 64
        h1 = (
            (h0 + self.segment_length)
            ^ (((h >> 18) & MASK_32) & self.segment_length_mask)
        ) & MASK_32
        h2 = (
            (h0 + 2 * self.segment_length)
            ^ ((h & MASK_32) & self.segment_length_mask)
        ) & MASK_32

        if (
            h0 >= self.fingerprint_count
            or h1 >= self.fingerprint_count
            or h2 >= self.fingerprint_count
        ):
            raise ValueError("Corrupt BFF: computed index out of bounds")

        return (self._read_fp(h0) ^ self._read_fp(h1) ^ self._read_fp(h2)) == fp
```

---

## 7. Golden Test Vectors

Every v1 implementation MUST pass all positive, builder-to-client, and malformed decode test vectors below.

Common test hashes:
- `SHA-256("")` = `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` (`key = 0x141cfc9842c4b0e3`)
- `SHA-256("hello")` = `2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824` (`key = 0x0ea3b05fba4df22c`)
- `SHA-256("world")` = `486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7` (`key = 0x4fbbd12462a46e48`)

### Test Vector 1: Canonical Empty Binary Fuse 16 Filter (32 Bytes)

```text
42 46 46 00 01 10 00 00  00 00 00 00 00 00 00 00
00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00
```

- Decode MUST succeed; `contains(SHA-256(""))` MUST return **`false`**.

---

### Test Vector 2: Synthetic Binary Fuse 16 Filter with Math Trace (56 Bytes)

Contains `SHA-256("")` and `SHA-256("hello")`; does not contain `SHA-256("world")`.

**Header:** `seed = 0x0123456789abcdef`, `segment_length = 4`, `segment_length_mask = 3`, `segment_count_length = 4`, `fingerprint_count = 12`.

```text
42 46 46 00 01 10 00 00  ef cd ab 89 67 45 23 01
04 00 00 00 03 00 00 00  04 00 00 00 0c 00 00 00
34 12 00 00 2e cc 00 00  00 00 00 00 78 56 00 00
11 8a 00 00 00 00 00 00
```

- **Case 2A (`SHA-256("")`):** `h = 0x2132118debe9dfd0`, `fp = 0xce5d`, `(h0, h1, h2) = (0, 6, 8)`, `0x1234 ^ 0x5678 ^ 0x8a11 = 0xce5d` → **`true`**
- **Case 2B (`SHA-256("hello")`):** `h = 0x98aec13d5f860d13`, `fp = 0xcc2e`, `(h0, h1, h2) = (2, 7, 9)`, `0xcc2e ^ 0x0000 ^ 0x0000 = 0xcc2e` → **`true`**
- **Case 2C (`SHA-256("world")`, slot collision with 2A):** `h = 0x148c83550f5beca8`, `fp = 0x6ffd`, `(h0, h1, h2) = (0, 6, 8)`, `0x1234 ^ 0x5678 ^ 0x8a11 = 0xce5d != 0x6ffd` → **`false`**

---

### Test Vector 3: Real `xorf`-Built Binary Fuse 16 Filter (56 Bytes)

Constructed by `xorf 0.13` from `[SHA-256(""), SHA-256("hello")]`. With `xorf`'s default `uniform-random` feature, slots not used by any key are filled randomly, so a rebuild yields the same header but different payload bytes; decoders MUST still produce the results below for this exact buffer.

```text
42 46 46 00 01 10 00 00  c1 5c 02 89 ec 2d 0a 91
04 00 00 00 03 00 00 00  04 00 00 00 0c 00 00 00
99 40 48 86 92 57 48 c0  90 a4 5b 7d b3 33 3c 82
8b 42 4f 22 28 e7 76 ca
```

- `contains(SHA-256(""))` MUST return **`true`**.
- `contains(SHA-256("hello"))` MUST return **`true`**.
- `contains(SHA-256("world"))` MUST return **`false`**.

---

### Test Vector 4: Malformed Negative Vectors (MUST Fail at Decode Time)

Decoders MUST reject each buffer below before any `contains()` call:

#### Vector 4A: Non-Canonical Empty Filter (`fingerprint_count = 0`, `seed = 1`) — 32 Bytes

```text
42 46 46 00 01 10 00 00  01 00 00 00 00 00 00 00
00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00
```

#### Vector 4B: `segment_count_length` Not a Multiple of `segment_length` (`5 % 4 != 0`, `fingerprint_count = 13`) — 58 Bytes

```text
42 46 46 00 01 10 00 00  01 00 00 00 00 00 00 00
04 00 00 00 03 00 00 00  05 00 00 00 0d 00 00 00
00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00
00 00 00 00 00 00 00 00  00 00
```

#### Vector 4C: Extra Trailing Slots (`segment_count_length + 2 * segment_length = 12 != 16`) — 64 Bytes

```text
42 46 46 00 01 10 00 00  01 00 00 00 00 00 00 00
04 00 00 00 03 00 00 00  04 00 00 00 10 00 00 00
00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00
00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00
```

#### Vector 4D: Unsupported `fingerprint_bits = 8` in v1 — 44 Bytes

```text
42 46 46 00 01 08 00 00  c1 5c 02 89 ec 2d 0a 91
04 00 00 00 03 00 00 00  04 00 00 00 0c 00 00 00
d8 a6 c0 45 7a 38 da 66  3c 21 ff 21
```

---

## 8. References

- **Binary Fuse Filters:** Thomas Mueller Graf & Daniel Lemire, *"Binary Fuse Filters: Fast and Smaller Than Xor Filters"* (ACM JEA, 2022) — https://arxiv.org/abs/2201.01174
- **Reference C implementation:** https://github.com/FastFilter/xor_singleheader
- **Rust `xorf` crate:** https://github.com/ayazhafiz/xorf
- **MurmurHash3:** https://github.com/aappleby/smhasher
