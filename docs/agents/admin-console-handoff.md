# Handoff: Admin console, headless mode, first-run setup, live reload

Status: implemented on 2026-12-23. User documentation: `docs/configuration/admin.md`.

## Goal

Almond should support two ways of running, side by side:

1. **Fire and forget (CLI/env):** start with one command (Docker, systemd, local) and configure everything through CLI flags, `ALMOND_*` env vars or a `.env` file. On public servers the admin UI and admin API can be **switched off completely** (headless mode).
2. **Configured in the browser:** a user just starts `almond` and from then on configures everything in a web UI under `/admin/`. This is modelled on the Nostube server: save settings in the UI and the server reloads itself.

Constraints the user decided on:

- **No database.** State stays in memory (`BlobIndex`) plus files: `config.json` and the existing JSON record directories.
- **Nostr-only auth** (NIP-07 browser extension, NIP-46 bunker; requests signed with NIP-98). **No passwords.**
- **First run:** the server prints a one-time setup token to the log. Whoever presents the token and signs with a Nostr key becomes root admin.
- **No historical stats** (Prometheus `/metrics` already covers that; aggregating over time is not Almond's job).
- **No uploader/ownership tracking** (Almond has no concept of an owner; there is only a whitelist of who may upload).
- Config precedence: **CLI > env > .env > managed `config.json` (UI) > defaults.** Values set by CLI/env are read-only in the UI.
- `config.json` lives in `<storage_path>/config.json` by default.
- Reload is automatic, but the UI must **stage** changes: the user changes several settings, saves once, and that triggers a single reload.
- The UI needs plenty of **index stats** (breakdown by media type, origin, backend) and a **blob browser** with filters (MIME type, size, origin, moderation) and sorting (newest, oldest, largest, smallest, hash). A few thousand blobs are fine to filter live in memory.

## Design direction for the UI (from the user)

- **Do not** reuse the old look (bright pink `#ff4985`, Courier). It should look more professional.
- It should still be **unique, stylish and unusual**, not a generic SaaS or Bootstrap dashboard. It should keep a "hacker" vibe without being a fake terminal, because that scares newcomers off.
- Layout: **sidebar on the left** with sections, content on the right, a dashboard page, and config forms a newcomer can use.
- The direction picked: dark obsidian/charcoal, fine hairline borders, a **blossom-rose** accent (`#ff3d68`, made more intense on request) used sparingly, mint for live/OK status, amber for warnings. Monospace **only** for data (hashes, bytes, MIME types, keys, uptime). Segmented switches for access modes (`off | wot | dvm | public`), toggles for booleans, and a floating "N changes staged — Save & reload" bar.
- Avoid: numbered section headings, eyebrow/kicker labels, gradient text, decorative glass, emoji used as icons (use inline SVG with a consistent stroke).

## Decisions made while finishing

- HTTP and TLS are both served through `axum_server`: a reload cuts open transfers after 5 seconds. Work detached from requests (HLS mirrors, upstream fills) is stopped through `AppState::shutdown`.
- If a reload cannot start, `main.rs` returns to the last good config and writes its settings back to `config.json`.
- `public_url` saved in the UI must be a plain http(s) origin, because admin signatures are bound to it.
- Blob previews load only on request; the content may be what was reported.

- The admin UI stays on by default. Deployments without `ALMOND_ADMIN_NPUBS` log a claimable setup token.
- Settings from flags, env and dotenv are copied to `config.json` after every successful start. They stay read-only while set outside; deleting them there is the only step an operator needs to manage them in the UI.
- Docker image defaults are `ALMOND_DEFAULT_<NAME>`: they rank below `config.json`.
- Signing in opens an 8-hour, read-only session (`POST /admin/api/session`). The token is kept in `sessionStorage`, not in a cookie, because blobs share the origin; HTML, SVG and XML blobs are served with a CSP sandbox for the same reason. Changes and withdrawal lookups are always signed.
- Saving asks for confirmation when a shorter upload age or a lower storage limit would delete stored files.

## Open

- The replay cache in `verify_nip98` is filled before the key is authorized: a flood of validly signed events from strangers can block admin writes for about a minute.
- The Docker image keeps the Cashu wallet in `/app/state`, which is lost without a volume.
- `GET /admin/api/activity` pages by record id, not by time; the UI sorts only within a page.
- Quarantined blobs have no list of their own; restore them from Reports, Activity or by searching the full hash.
- `status` and `blobs` take a full index snapshot per call. For very large instances, cache by index `generation`.
