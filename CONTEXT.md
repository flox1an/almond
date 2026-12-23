# Almond - Context Documentation

This document provides a comprehensive overview of the Almond project, compiled from all documentation files.

## Project Overview

**Almond** (Any Large Media ON Demand) is a temporary BLOSSOM file storage service with Nostr-based authorization and web of trust support.

### Key Characteristics
- 🌸 Implements Blossom API (BUD-1, BUD-2, BUD-4, BUD-7, BUD-10)
- 🌸 Temporary file storage with automatic cleanup (FIFO)
- 🌸 No ownership tracking, no manual delete (except via DELETE endpoint)
- 🌸 Filesystem-only storage, no database
- 🌸 Web of Trust authorization support
- 🌸 Upstream server fallback for caching edge scenarios

### Use Cases
1. **Personal server** locked to one or a few users (`ALMOND_ALLOWED_NPUBS`)
2. **Public upload server** with limited TTL (`ALMOND_UPLOAD_MAX_AGE`) or size (`ALMOND_STORAGE_MAX_SIZE`)
3. **Caching edge server** that serves content from upstream blossom servers (`ALMOND_UPSTREAM_SERVERS`)

## API Endpoints

### File Operations (Require Authentication)

#### `PUT /upload`
- **Purpose**: Upload a file (BUD-1)
- **Auth**: ✅ Required (Nostr Kind 24242)
- **Access Mode**: `ALMOND_UPLOAD_ACCESS` (default: `public`)
- **Whitelist**: Optional (if `ALMOND_ALLOWED_NPUBS` is set)

#### `PATCH /upload`
- **Purpose**: Chunked upload (BUD-2, BUD-10)
- **Auth**: ✅ Required (Nostr Kind 24242)
- **Access Mode**: `ALMOND_UPLOAD_ACCESS` (default: `public`)
- **Headers Required**:
  - `X-SHA-256`: SHA256 hash of final blob
  - `Upload-Type`: MIME type of final blob
  - `Upload-Length`: Total length of blob
  - `Upload-Offset`: Offset of chunk in blob
  - `Content-Type`: Must be `application/octet-stream`
- **Response**: `204 No Content` (chunk accepted) or `200 OK` (upload complete)

#### `PUT /mirror`
- **Purpose**: Mirror a file from another server (BUD-4)
- **Auth**: ✅ Required (Nostr Kind 24242)
- **Access Mode**: `ALMOND_MIRROR_ACCESS` (default: `public`)
- **Body**: JSON with `{"url": "https://..."}`
- **Security**: SSRF protection (HTTPS only, no private IPs)

#### `DELETE /:filename`
- **Purpose**: Delete a blob by SHA-256 hash
- **Auth**: ✅ Required (STRICT MODE - no WOT)
- **Whitelist**: ✅ **REQUIRED** (`ALMOND_ALLOWED_NPUBS` must be set)
- **Auth Event Requirements**:
  - `t` tag with value `"delete"`
  - `x` tag matching SHA-256 hash of blob
  - Pubkey must be in `ALMOND_ALLOWED_NPUBS` (WOT not allowed)
- **Response**: `204 No Content` on success

### File Operations (Public)

#### `GET /:filename` and `HEAD /:filename`
- **Purpose**: Download file by SHA256 hash
- **Auth**: ❌ Not required
- **Query Parameters**:
  - `?origin=<server>`: Custom upstream origin (requires `ALMOND_CUSTOM_ORIGIN_ACCESS` other than `off`)
  - `?xs=<server1>&xs=<server2>`: Multiple upstream servers (BUD-01)
  - `?as=<pubkey>`: Author pubkey for logging
- **Caching**: `ETag` is the quoted SHA-256; `If-None-Match` (tag lists, `W/` weak
  tags and `*`) yields `304 Not Modified`. `Cache-Control: public, max-age=31536000,
  immutable` plus a one-year `Expires`.
- **Ranges**: all RFC 9110 §14.1.1 forms including the suffix form `bytes=-N`;
  an end past EOF is clamped. Ranges outside the blob return `416` with
  `Content-Range: bytes */SIZE`. A stale `If-Range` falls back to `200`.
  Multi-range requests are served as a full `200` (no `multipart/byteranges`).
- **Features**: Upstream fallback

#### `GET /list` and `GET /list/:id`
- **Purpose**: List all stored files
- **Auth**: ❌ Not required (publicly accessible)
- **Feature Flag**: `ALMOND_LIST_ENABLED` (default: `true`)
- **Query Parameters**: `?since=` and `?until=` (unix timestamps for filtering)

### System Information (Public)

#### `GET /_stats`
- **Purpose**: Server statistics and performance metrics
- **Auth**: ❌ Not required
- **Response**: JSON with upload/download counts, throughput, storage usage

#### `GET /_upstream`
- **Purpose**: Get configured upstream servers information
- **Auth**: ❌ Not required
- **Response**: JSON with upstream server list and max download size

#### `GET /_bloom`
- **Purpose**: Get Bloom filter over all stored SHA-256 hashes
- **Auth**: ❌ Not required
- **Response**: Bloom filter data

#### `GET /` and `GET /index.html`
- **Purpose**: Homepage/landing page
- **Auth**: ❌ Not required
- **Feature Flag**: `ALMOND_HOMEPAGE_ENABLED` (default: `true`)

#### `GET /renew`
- **Purpose**: Page to pay for keeping a stored blob longer (uses `/retain/{sha256}`)
- **Auth**: ❌ Not required
- **Availability**: only while uploads are paid and the homepage is enabled

#### `OPTIONS /upload`
- **Purpose**: CORS preflight request
- **Auth**: ❌ Not required
- **Response**: `Allow: PUT, HEAD, OPTIONS, PATCH` header

## Authentication & Authorization

### Nostr Authentication

All write operations require a Nostr authorization event:

```
Authorization: Nostr <base64-encoded-event>
```

The token is decoded leniently: base64url and standard Base64, each with or
without `=` padding (BUD-11 mandates unpadded base64url, but most deployed
clients send standard padded Base64; see hzrd149/blossom#113).

### Event Requirements

1. **Kind**: Must be `24242`
2. **Signature**: Must be valid (`event.verify()`)
3. **Expiration**: Must not be expired (check `expiration` tag)
4. **Pubkey Authorization**: 
   - If `ALMOND_ALLOWED_NPUBS` is set: Pubkey must be in whitelist OR in `trusted_pubkeys` (WOT)
   - If `ALMOND_ALLOWED_NPUBS` is empty: Any authenticated pubkey is accepted

### Auth Modes

#### Standard Mode (Uploads, Mirror)
- ✅ Allows Web of Trust (`trusted_pubkeys`)
- ✅ Falls back to WOT if pubkey not in whitelist
- ⚠️ Requires `ALMOND_ALLOWED_NPUBS` only if whitelist is desired

#### Strict Mode (Delete)
- ❌ **NO Web of Trust** - WOT is disabled
- ✅ **REQUIRES** `ALMOND_ALLOWED_NPUBS` to be set
- ✅ Only explicitly whitelisted pubkeys can delete
- Returns `403 Forbidden` if `ALMOND_ALLOWED_NPUBS` is not configured

### Web of Trust (WOT)

- Automatically enabled when any feature is set to `wot` mode
- Uses Nostr follower graphs to determine trusted pubkeys
- Built from `ALMOND_ALLOWED_NPUBS` using a 2-hop graph from Nostr relays
- Only applies to upload/mirror operations (not delete)
- `trusted_pubkeys` are refreshed every 4 hours via `refresh_trust_network()`

## Cashu Payments (BUD-07)

When paid features are enabled, the server implements the BUD-07/NUT-24 payment flow.

### Two Payment Flows Supported

**1. Reactive Flow (402 round-trip):**
1. Client makes request without payment
2. Server returns `HTTP 402 Payment Required` with `X-Cashu` header
3. Client obtains Cashu token from accepted mint
4. Client retries request with `X-Cashu: cashuB...` header
5. Server verifies token, receives it into wallet, proceeds

**2. Preemptive Flow (single request):**
1. Client calculates expected price (size_mb * ALMOND_CASHU_PRICE_PER_MIB)
2. Client includes `X-Cashu: cashuB...` header with first request
3. Server validates amount is sufficient for actual size
4. If sufficient: receives token, proceeds with operation
5. If insufficient: returns 402 with remaining amount needed

### Price Discovery (HEAD /upload)

Clients can query pricing before uploading:
```
HEAD /upload
```
Response headers (when paid uploads enabled):
- `X-Price-Per-MB`: Price in sats per megabyte
- `X-Price-Unit`: Currency unit (always "sat")
- `X-Accepted-Mints`: Comma-separated list of accepted mint URLs

### Payment Request Format (X-Cashu header on 402 response)
```json
{
  "a": 10,           // Amount in sats
  "u": "sat",        // Unit
  "m": ["https://mint.example.com"]  // Accepted mints
}
```

### Payment Proof Format (X-Cashu header on request)
Standard Cashu token string starting with `cashuA` or `cashuB`.

## Configuration

### Environment Variables

Every variable can also be passed as a CLI flag (`ALMOND_UPLOAD_ACCESS` ↔
`--upload-access`) or loaded from a dotenv file with `--config`; see `docs/configuration/`.

#### Server Configuration
- `ALMOND_BIND_ADDR`: Address to bind server (default: `"127.0.0.1:3000"`)
- `ALMOND_PUBLIC_URL`: Public URL for service (default: `"http://127.0.0.1:3000"`)

#### Admin Console (`docs/configuration/admin.md`)
- `ALMOND_ADMIN_ENABLED`: Serve `/admin/` and its API (default: `true`); `false` is headless mode: no `/admin` routes, `config.json` ignored
- `ALMOND_ADMIN_NPUBS`: Root administrators set by the deployment
- `ALMOND_MANAGED_CONFIG`: Settings file written by the console (default: `<storage path>/config.json`, `none` disables it)
- **Setup token**: One-time token logged while no root administrator exists; whoever presents it with a NIP-98 signature becomes root
- **Live reload**: Saving settings rebuilds the server in-process; if the new configuration cannot start, the previous settings are restored

#### Storage Configuration
- `ALMOND_STORAGE_PATH`: Path where files are stored (default: `"./files"`)
- `ALMOND_STORAGE_MAX_SIZE`: Maximum total storage size, 0 = unlimited (default: `0`)
- `ALMOND_STORAGE_MAX_FILES`: Maximum number of files, 0 = unlimited (default: `0`)
- `ALMOND_CLEANUP_INTERVAL`: Interval for cleanup checks (default: `30s`)
- `ALMOND_UPLOAD_MAX_AGE`: Maximum age of files, 0 for no limit (default: `0`)

#### Upstream Configuration
- `ALMOND_UPSTREAM_SERVERS`: Comma-separated list of upstream servers for file fallback
- `ALMOND_UPSTREAM_MODE`: How to handle upstream requests - `proxy`, `redirect`, or `redirect-and-cache` (default: `proxy`)
  - `proxy`: One full background fetch per blob and source-selection context; clients independently read the growing local file. Far and suffix ranges wait for missing bytes instead of opening another fetch.
  - `redirect`: Issue a `307` redirect to upstream, no local caching.
  - `redirect-and-cache`: Issue a `307` redirect and fill the cache in the background; redirected clients still contact upstream themselves.
- `ALMOND_UPSTREAM_MAX_DOWNLOAD_SIZE`: Maximum shared cache fill (default: `100MiB`), also capped by `ALMOND_BLOB_MAX_SIZE` (default: `500MiB`).
  Raise both limits to cache a 1 GiB video. A larger known-length blob is streamed without caching; the response may ignore a client range and return the complete `200` representation without a second fetch.
  Cache fills remain subject to disk admission, capacity eviction and `ALMOND_UPSTREAM_CACHE_TTL`; they are not permanent uploads.

#### Chunked Upload Configuration
- `ALMOND_CHUNK_MAX_SIZE`: Maximum size for individual chunks (default: `100MiB`)
- `ALMOND_CHUNK_SESSION_TIMEOUT`: Timeout for cleaning up abandoned chunked uploads (default: `30m`)

#### Authorization Configuration
- `ALMOND_ALLOWED_NPUBS`: Comma-separated list of allowed Nostr pubkeys
  - Used as whitelist with WOT as fallback for uploads/mirrors
  - **Required** for delete operations
  - Used as seed for WOT 2-hop graph when WOT mode is enabled

#### Cashu Payment Configuration (BUD-07)
- `ALMOND_CASHU_PAID`: Comma-separated paid operations - `upload`, `mirror`, `download` (default: none)
- `ALMOND_CASHU_PRICE_PER_MIB`: Price per MiB in satoshis (default: `1`)
- `ALMOND_CASHU_MINT`: Accepted Cashu mint URL, exactly one (required if `ALMOND_CASHU_PAID` is set)
- `ALMOND_CASHU_WALLET_PATH`: Path to SQLite wallet database (default: `./cashu_wallet.db`)

#### Feature Flags
- `ALMOND_UPLOAD_ACCESS`: Upload endpoint mode - `off`, `wot`, `dvm`, or `public` (default: `public`)
- `ALMOND_MIRROR_ACCESS`: Mirror endpoint mode - `off`, `wot`, `dvm`, or `public` (default: `public`)
- `ALMOND_LIST_ENABLED`: Enable list endpoint (default: `true`)
- `ALMOND_CUSTOM_ORIGIN_ACCESS`: Custom upstream origin mode - `off`, `wot`, `dvm`, or `public` (default: `off`)
  - Controls `?origin=`, `?xs=`, and `?as=` URL parameters
  - In `wot` mode, validates `?as=` author pubkey against Web of Trust
- `ALMOND_HOMEPAGE_ENABLED`: Enable homepage/landing page (default: `true`)

## Architecture & Code Structure

### Library and standalone entry points

- `src/lib.rs` initializes state (`build_state`), builds Blossom routes
  (`create_app`), provides optional Almond pages/diagnostics
  (`standalone_extras`), and owns periodic jobs through the returned
  `spawn_background_tasks` `JoinSet`.
- `src/main.rs` retains CLI/env/dotenv loading, tracing, allocator, rustls
  provider selection, TLS certificates, signals and the listener. It merges
  both routers, preserving the standalone HTTP surface and default features.
- Library configuration starts at `Config::defaults()` without reading argv
  or environment. `build_state` checks it before touching storage. WoT/DVM
  access and custom-origin author discovery require a rustls `CryptoProvider`
  chosen and installed by the host.
- The `cashu` Cargo feature is enabled by default. Disabling default features
  omits payment dependencies and rejects paid-operation configuration.
- Embedding setup and lifecycle: [Rust library](docs/library.md).

### Service Layer Architecture

The codebase has been refactored to use a service layer pattern:

#### `src/error.rs`
- Custom `AppError` enum with typed error variants
- Automatic conversion to HTTP `StatusCode`
- Implements `IntoResponse` for Axum compatibility

#### `src/services/auth.rs`
- Authentication and authorization logic
- Functions: `parse_auth_header`, `verify_event`, `check_pubkey_authorization`
- Two auth modes: `Standard` (with WoT) and `Strict` (whitelist only)
- Hash extraction from events

#### `src/services/file_storage.rs`
- File operations: `get_nested_path`, `move_file`, `delete_file`
- Index management: `add_to_index`, `remove_from_index`, `get_file_metadata`
- Helper functions: `ensure_temp_dir`, `create_temp_path`
- Validation: `validate_sha256_format`, `extract_sha256_from_filename`

#### `src/services/upload.rs`
- SSRF protection: `validate_url_for_ssrf`, `is_private_ip`
- HTTP client: `create_hardened_http_client`
- Streaming: `stream_to_temp_file`, `stream_response_to_temp_file`
- Upload finalization: `finalize_upload`
- Network operations: `fetch_from_url`, `check_size_limit`

#### `src/services/download.rs`
- Download state tracking: `prepare_download_state`
- State management: `remove_from_ongoing_downloads`, `is_download_in_progress`
- Failed lookup caching: `mark_failed_lookup`, `is_recently_failed`

### File Storage Structure

Files are stored in a two-level directory hierarchy based on SHA-256 hash:

```
./files/<first_char>/<second_char>/<hash>[.<ext>]
```

Example:
```
./files/5/3/53860ca3a463ad7170fe1f1e5b08bf4b66422c72b594a329e001a69e07f2e50e.mp4
```

### Code Quality Improvements

#### Refactoring Metrics
- `mirror_blob`: 234 lines → 110 lines (-53%)
- `upload_file`: 139 lines → ~60 lines (-57%)
- Average function size: 50 lines → 20 lines (-60%)
- Code duplication: ~200 lines → 0 lines (-100%)

#### Benefits
- ✅ Separation of concerns (handlers focus on HTTP, services on business logic)
- ✅ Code reusability across handlers
- ✅ Better testability (each layer can be tested independently)
- ✅ Type-safe error handling with `AppError`
- ✅ Consistent patterns throughout codebase

## Performance Characteristics

Tuning decisions on the hot serve path, and why they are what they are.

### Disk streaming

`ReaderStream`'s default read buffer is 4 KiB, and every read on a
`tokio::fs::File` is a dispatch to the blocking pool — a 100 MB blob cost ~25.6k
round trips and as many `BytesMut` allocations. Blobs are streamed with a
128 KiB buffer (`FILE_STREAM_BUFFER_SIZE`), sized down to the response length for
small ranges with an 8 KiB floor (`FILE_STREAM_MIN_BUFFER_SIZE`). Measured ~4x
throughput on 3 MB blobs over loopback.

### Upstream connections

A single connection-pooled `reqwest::Client` (`create_upstream_client`) lives in
`AppState.upstream_client` and is cloned per request; the handle is an `Arc`.
Building a client per request discarded the pool, so every cache miss paid for a
fresh TCP + TLS handshake. The client sets `read_timeout` (inactivity) rather
than a total request `timeout`, because upstream blobs can legitimately stream
for minutes.

### The blob index

`services/blob_index.rs` owns the catalogue rather than exposing a bare
`RwLock<HashMap<..>>`. Two invariants are maintained on mutation instead of
being recomputed by scanning:

- **`total_bytes`** — `/metrics` and the P2P store used to sum every entry on
  each scrape.
- **`generation`** — a monotonic mutation counter that makes derived artefacts
  cacheable in O(1).

Values are `Arc<FileMetadata>`, so a lookup on the serve path is a refcount
bump rather than a clone of a `PathBuf` and two `String`s. The serve-files
index (`ALMOND_SERVE_FILES_PATH`) is `Arc`-valued for the same reason.

### Filter caching

`/filter` used to rebuild a Bloom or BinaryFuse filter over every hash, base64
it and JSON-encode it *on every request*, while holding the index read lock. It
is now rendered once per index generation and served from `AppState::filter_cache`.
Measured at 2002 blobs: a rebuild costs ~5.4 ms of CPU, a cache hit is
indistinguishable from a trivial endpoint (~0.10 ms vs a 0.11 ms harness
baseline). Two consequences worth knowing:

- The `timestamp` field is the *render* time, not the request time. That is what
  makes the body byte-stable, which is what makes the `ETag` meaningful.
- The `ETag` is now a SHA-256 of the rendered body. The previous one summed an
  arbitrary ten entries of a `HashMap` iteration, so it churned without the
  content changing and collided when it did.

### Per-request allocations on the serve path

Removed, in rough order of cost: the `HeaderMap` clone, the `PathBuf` clone out
of the index, `mime_guess` re-deriving a MIME type the index already holds, a
`chrono` format + `HeaderValue` allocation for `Expires` (now cached for a
minute — the value is a year out), and a regex capture allocating a `String` for
the SHA-256 in every request path.

### Counters

`files_uploaded` / `files_downloaded` were kept twice: as `Arc<RwLock<u64>>` in
`AppState` and as Prometheus `IntCounter`s, with the former copied into the
latter on each scrape. The locks are gone; the counters are incremented at the
point of the event. `upload_throughput_data` was write-only — a locked 1000-entry
ring nothing ever read — and was deleted.

### Build profile

`[profile.release]` uses `lto = "fat"` and `codegen-units = 1`; the hot path
spans axum → hyper → tokio-util → tokio, so cross-crate inlining pays. `mimalloc`
is the global allocator — glibc malloc degrades badly with one `BytesMut` per
chunk per concurrent stream. `panic = "abort"` is deliberately *not* set:
handlers are not wrapped in `CatchPanicLayer`, so aborting would turn a single
bad request into a full node outage.

## Security Considerations

### Implemented Security Features

1. **SSRF Protection** (for `/mirror` endpoint)
   - HTTPS only (no HTTP)
   - Private IP blocking (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16)
   - DNS resolution and IP validation
   - Hardened HTTP client with timeouts and redirect limits

2. **Nostr Authentication**
   - Signature verification
   - Event expiration checking
   - Pubkey whitelist support
   - Web of Trust support (for uploads)

3. **Upload Size Limits**
   - Global body limit via `DefaultBodyLimit`
   - Per-upload size limits
   - Streaming to disk (prevents memory exhaustion)

4. **Chunked Upload Security**
   - Chunk validation and ordering
   - SHA256 verification of final blob
   - Temporary file cleanup for abandoned uploads

### Security TODOs (High Priority)

1. **Harden `mirror_blob`**
   - ✅ Already implemented: HTTPS only, private IP blocking, streaming
   - ⚠️ TODO: Optional domain allowlist via `MIRROR_ALLOWLIST` ENV

2. **Restrict CORS**
   - ⚠️ TODO: Implement `ALLOWED_ORIGINS` ENV variable
   - ⚠️ TODO: Return origin-specific `Access-Control-Allow-Origin`
   - ⚠️ TODO: Add `Vary: Origin` header

3. **Upload Stream Limits**
   - ⚠️ TODO: Add `MAX_SINGLE_UPLOAD_MB` ENV variable
   - ⚠️ TODO: Enforce during streaming (abort on limit)

4. **Protect `/list` Endpoint**
   - ⚠️ TODO: Add `PUBLIC_LIST=false` flag
   - ⚠️ TODO: Optional Nostr auth requirement
   - ⚠️ TODO: Rate limiting

5. **Security Headers**
   - ⚠️ TODO: Add `X-Content-Type-Options: nosniff`
   - ⚠️ TODO: Add `Referrer-Policy: no-referrer`
   - ⚠️ TODO: Add `Permissions-Policy` header
   - ⚠️ TODO: Strict CSP for index page

6. **Upstream Proxying**
   - ✅ Already robust with size limits
   - ⚠️ TODO: Filter hop-by-hop headers (Connection, Transfer-Encoding, etc.)

7. **Rate Limiting**
   - ⚠️ TODO: Per-IP rate limiting
   - ⚠️ TODO: Per-pubkey rate limiting

8. **Disk Space Checks**
   - ⚠️ TODO: Preflight free-space checks before accepting uploads

## Development

### Prerequisites
- Rust 1.76 or later
- OpenSSL development libraries

### Building
```bash
cargo build --release
```

### Running
```bash
cargo run --release
```

### Docker

#### Building
```bash
docker build -t almond .
```

#### Running
```bash
docker run -p 3000:3000 \
  -v /path/to/files:/app/files \
  -e ALMOND_STORAGE_PATH=/app/files \
  -e ALMOND_PUBLIC_URL=https://your-domain.com \
  -e ALMOND_UPLOAD_ACCESS=wot \
  -e ALMOND_MIRROR_ACCESS=wot \
  -e ALMOND_ALLOWED_NPUBS=npub1... \
  -e ALMOND_STORAGE_MAX_SIZE=1000MiB \
  -e ALMOND_UPLOAD_MAX_AGE=7d \
  -e ALMOND_UPSTREAM_SERVERS=https://backup1.com,https://backup2.com \
  ghcr.io/flox1an/almond
```

#### FIPS-enabled image

GitHub Actions publishes a second image at `ghcr.io/flox1an/almond-fips`.
It runs FIPS, dnsmasq, and Almond in one container. With `FIPS_RUN_ALMOND=false`
it runs only FIPS as a sidecar: `docker-compose.fips.yml` puts it in a pod with a
`pause` container (owns the network namespace) and the standard Almond image.
Almond can be reachable at the same time via normal Docker HTTP publishing
(`-p 3000:3000`) and via the FIPS mesh (`http://<node-npub>.fips:3000`) when
`ALMOND_BIND_ADDR=[::]:3000` (`fips0` carries IPv6 only).

The container needs `NET_ADMIN`, `/dev/net/tun`, and IPv6 enabled:

```bash
docker run \
  --cap-add NET_ADMIN \
  --device /dev/net/tun:/dev/net/tun \
  --sysctl net.ipv6.conf.all.disable_ipv6=0 \
  -p 3000:3000 \
  -p 2121:2121/udp \
  -e FIPS_NSEC=nsec1... \
  -e FIPS_PEER_NPUB=npub1... \
  -e FIPS_PEER_ADDR=203.0.113.10:2121 \
  -e ALMOND_UPSTREAM_SERVERS=https://npub1upstream....fips \
  ghcr.io/flox1an/almond-fips:main
```

`FIPS_REWRITE_DNS=true` installs container DNS for `.fips` upstream names.
`FIPS_REWRITE_DNS=false` leaves DNS alone while still running the FIPS service.
`FIPS_HOSTS` can provide newline-separated `/etc/fips/hosts` aliases, e.g.
`my-upstream npub1...` for `https://my-upstream.fips`.

### Docker Build Optimization

The Dockerfile uses BuildKit cache mounts for faster builds:
- Cargo registry cache (`/usr/local/cargo/registry`)
- Target directory cache (`/usr/src/app/target`)
- Dependency layer caching (rebuilds only when `Cargo.toml`/`Cargo.lock` changes)

Expected build times:
- First build: ~5 minutes
- Source changes only: ~1-2 minutes
- No changes: ~30 seconds

## Chunked Upload (BUD-10)

### Implementation Details

1. **Chunk Storage**: Chunks are streamed directly to temporary files (prevents memory exhaustion)
2. **Chunk Validation**: Headers and chunk data are validated
3. **Reconstruction**: When upload is complete, chunks are sorted by offset and read from files
4. **Verification**: Final blob SHA256 is verified against expected hash
5. **Persistence**: Reconstructed blob is saved to final location and indexed
6. **Cleanup**: Temporary chunk files are automatically cleaned up

### Data Structures
- `ChunkUpload`: Tracks ongoing chunked uploads
- `ChunkInfo`: Stores individual chunk metadata and file paths

### Error Handling
- Invalid headers: `400 Bad Request`
- Missing/invalid authorization: `401 Unauthorized`
- Chunk size mismatches: `400 Bad Request`
- SHA256 verification failures: `500 Internal Server Error`
- Gaps in chunk coverage: `500 Internal Server Error`

## Upstream Server Fallback

### Features
- Automatic fallback to upstream servers when file not found locally
- Failed lookup caching (1 hour TTL) for confirmed absence only; overload, storage and origin failures are not cached as missing blobs.
- Support for custom origin via `?origin=` and upstream hints via `?xs=` (BUD-01); unverified downloads with different source-selection contexts do not share a session.
- Full GET, single ranges and suffix ranges share one cacheable sequential transfer. Each reader waits on published disk progress; a slow or disconnected reader does not throttle or cancel the writer.
- Unknown-length ranges wait for the completed length. A seek beyond the downloaded prefix, including an MP4 `moov` atom at the end, can stall until that offset arrives.
- Length and SHA-256 are checked before cache publication. Unverified streaming responses use `private, no-store`; bytes already streamed cannot be retroactively authenticated by a whole-file hash.

### Upstream Modes
- **proxy** (default): Share a background fetch through the growing local file, then serve the verified cache. Oversized uncached streams are the explicit exception to sharing.
- **redirect**: Issue a `307` redirect to upstream. No local caching; the client downloads from upstream.
- **redirect-and-cache**: Issue a `307` redirect and start a shared server-side cache fill. The client's upstream transfer is separate from that fill.

### Configuration
- `ALMOND_UPSTREAM_SERVERS`: Comma-separated list of upstream servers
- `ALMOND_UPSTREAM_MODE`: How to handle upstream requests (`proxy`, `redirect`, `redirect-and-cache`)
- `ALMOND_UPSTREAM_MAX_DOWNLOAD_SIZE`: Maximum size for upstream downloads
- `ALMOND_CUSTOM_ORIGIN_ACCESS`: Enable custom origin parameter

## File Cleanup

### Automatic Cleanup
- **Expiration-based**: Files with an `X-Expiration` header (Almond extension, can only shorten) are deleted when expired
- **Age-based**: Files older than `ALMOND_UPLOAD_MAX_AGE` are deleted
- **Size-based**: Oldest files deleted when `ALMOND_STORAGE_MAX_SIZE` or `ALMOND_STORAGE_MAX_FILES` exceeded
- **Empty directories**: Automatically removed after file deletion

### Cleanup Process
1. Runs periodically based on `ALMOND_CLEANUP_INTERVAL`
2. Sorts files by creation date (oldest first)
3. Deletes expired/aged files first
4. Then enforces storage limits
5. Finally cleans up empty directories

## License

MIT




