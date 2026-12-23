# Configuration overview

Settings resolve from these sources, highest precedence first:

1. command-line flag (`--upload-access wot`)
2. process environment (`ALMOND_UPLOAD_ACCESS=wot`)
3. config file (dotenv format, same `ALMOND_*` names)
4. `config.json`, written by the [admin console](/configuration/admin)
5. built-in default

```bash
almond --config /etc/almond/almond.env --bind-addr 0.0.0.0:3000
```

- **Config file:** `--config <FILE>` (or `ALMOND_CONFIG`) loads a dotenv file;
  without it, `./.env` in the current working directory is loaded when present.
  Values in the file never override real environment variables.
  [`.env.example`](https://github.com/flox1an/almond/blob/main/.env.example)
  documents every setting and is a good starting point.
- **Admin console:** settings saved in the browser go to
  `<storage path>/config.json` and apply without a restart. Switch the console
  off with `ALMOND_ADMIN_ENABLED=false`. See [Admin console](/configuration/admin).
- **Validate before starting:** `almond --check-config` parses and validates the
  effective configuration and exits; `almond --print-config` prints every
  effective value with its source (`cli`, `environment`, `config file`,
  `managed`, `default`) and masks secrets. Neither action creates storage
  directories or binds a listener. Cross-field errors use clap-style output
  (exit code 2) and name both the flag and its `ALMOND_*` variable.
- **Name mapping:** env name = `ALMOND_` + flag name upper-cased with `-` → `_`
  (`--chunk-max-sessions-per-pubkey` ↔ `ALMOND_CHUNK_MAX_SESSIONS_PER_PUBKEY`),
  so flags and environment variables can never drift apart.
- An empty value (`ALMOND_X=`) behaves exactly like an unset one.
- **Secrets** (S3 keys, metrics token) belong in the environment or config file:
  command-line arguments are visible to other users in `ps`.
- **Strict parsing:** unknown enum values, invalid booleans, invalid npubs and
  bad durations or sizes stop startup instead of falling back to a default.
- `--public-url` defaults to `http://127.0.0.1:3000` (or `https://` with
  `ALMOND_TLS_ENABLED=true`) and does **not** follow `--bind-addr`; set it
  explicitly to the address clients use.
- `almond --help` lists every flag with its env name and default, including
  access-mode meanings and diagnostic actions; `almond --version` prints the
  version.
- **Logging:** `RUST_LOG` (e.g. `warn`, `almond=debug`; default `info`), also
  honored in the config file.

Where to next:

- [Admin console](/configuration/admin) — first-run setup, browser settings and
  headless mode
- [Command-line flags](/configuration/cli) — examples and CLI-specific syntax
- [Environment variables](/configuration/environment) — value formats, full
  reference and the pre-0.5 migration table
- [FIPS mesh variables](/configuration/environment#fips-mesh) — `FIPS_*`
  settings of the `almond-fips` image
