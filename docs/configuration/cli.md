# Command-line flags

Every setting is also a flag, so a server needs no config file. `almond --help`
lists every flag with its environment name and default.

**Minimal server**: `127.0.0.1:3000`, blobs in `./files`, uploads open to any
valid Nostr signature:

```bash
almond
```

**Personal server**: only your npubs may upload, reachable from outside:

```bash
almond --bind-addr 0.0.0.0:3000 \
  --public-url https://blossom.example.com \
  --storage-path /var/lib/almond \
  --allowed-npubs npub1you...,npub1friend...
```

**Public temporary host**: anyone uploads, blobs expire after a week, storage capped:

```bash
almond --bind-addr 0.0.0.0:3000 \
  --public-url https://tmp.example.com \
  --upload-max-age 7d \
  --storage-max-size 50GiB \
  --blob-max-size 100MiB
```

**Community server**: uploads for you and your web of trust:

```bash
almond --upload-access wot --allowed-npubs npub1you...
```

**Caching edge**: no uploads, serves and caches blobs from upstream servers:

```bash
almond --upload-access off --mirror-access off \
  --upstream-servers https://cdn.satellite.earth,https://blossom.primal.net
```

**Local Blossom Cache** on the standard port:

```bash
almond --bind-addr 127.0.0.1:24242 --public-url http://127.0.0.1:24242 \
  --upload-access off --mirror-access off \
  --custom-origin-access public \
  --storage-max-size 5GiB --upstream-cache-ttl 30d
```

**HTTPS for local testing** with a generated self-signed certificate:

```bash
almond --tls-enabled --tls-self-signed
```

## Configuration diagnostics

Validate without starting the server or creating storage directories:

```bash
almond --check-config
```

Print the effective values and where each came from, with secrets masked:

```bash
almond --print-config
```

The source labels are `cli`, `environment`, `config file`, `managed` and
`default`. Validation errors print in clap style with exit code 2 and name both
the flag and the `ALMOND_*` environment variable. Without `--config`, `./.env`
in the current working directory is loaded when present.

## CLI syntax

- A bare `--tls-enabled` means true; `--list-enabled=false` disables a
  boolean flag.
- Durations use `<n><unit>` with `s`, `m`, `h`, `d` (`30s`, `5m`, `24h`, `7d`);
  bare `0` means "disabled" or "unlimited" where documented, while values such
  as `--cleanup-interval` and `--auth-max-ttl` reject zero.
- Sizes use `B`, `KiB`, `MiB`, `GiB`, `TiB` (IEC only; `MB`/`GB` are rejected);
  `0` means unlimited for storage limits and `--upstream-max-download-size`.
- List options accept comma-separated values and repeating the flag.
- Access modes:
  - `off` — disabled.
  - `public` — any valid Nostr signature; if `--allowed-npubs` is set, only
    those npubs (strict whitelist).
  - `wot` — allowlisted npubs plus their 2-hop follow graph, built from
    public relays.
  - `dvm` — allowlisted npubs plus Data Vending Machines announcing one of
    `--dvm-kinds`; supported for upload and mirror only. When `--dvm-relays`
    is empty, built-in seed relays are queried.

See [Configuration overview](/configuration/) for precedence between flags,
environment variables and the config file.
