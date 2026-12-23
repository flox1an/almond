# Admin console

The standalone server has a web console at `/admin/`: storage statistics, a blob
browser, report review, settings and the Cashu wallet. Sign in with a Nostr key,
either through a browser extension (NIP-07) or a remote signer (NIP-46). There
are no passwords, and every request is signed (NIP-98).

::: warning Enabled by default
If no administrator is configured, Almond logs a setup token at every start until
someone uses it. Anyone who can read the log and reach `/admin/` can become root
administrator. Claim the server right after the first start, set
`ALMOND_ADMIN_NPUBS`, or [switch the console off](#headless-mode).
:::

## First start

1. Start `almond` and look for these lines in the log:

   ```text
   🔑 First-run admin setup required
   🔑 Open http://127.0.0.1:3000/admin/ and claim admin access with token: …
   ```

2. Open that address, paste the token and sign with your Nostr key.

Your key is now root administrator and is stored in `config.json`; the token stops
working. A token that was not used changes with every restart. If
`ALMOND_ADMIN_NPUBS` is set, there is no token and those keys are root. A key that
claimed the server earlier stays root as well until you remove it from `config.json`.

Signatures are tied to `ALMOND_PUBLIC_URL`, so the console only works at that exact
address. `http://localhost:3000` is not the same as `http://127.0.0.1:3000`. Set
`ALMOND_PUBLIC_URL` before the first start if you use a domain. The bind address and
the URL must be reachable from your browser; signing needs HTTPS or a local address.

## Settings

Pick a starting point under **Basics**, such as *My own files* or *Open to everyone*,
or change single settings. Optional parts (cloud storage, other servers, payments,
monitoring) have a switch; their fields appear once it is on. Rarely needed settings
are under **Advanced**. Point at a setting's name to see its `ALMOND_*` variable.
Sizes are shown in MB and GB and stored as `MiB` and `GiB`.

Changes are collected until you select **Save changes**. Almond checks them,
writes `config.json` and reloads once. The process keeps running, but:

- open transfers get 5 seconds to finish and are then cut off
- new connections are refused during that time and while the storage index is rebuilt
- background mirrors and cache downloads are stopped
- unfinished chunked uploads have to start again

If the server cannot start with the new settings, for example because a certificate
is missing, it returns to the previous ones and restores them in `config.json`. The
log contains the reason.

Command-line flags, environment variables and the dotenv file take precedence over
`config.json`. Settings defined there are shown as read-only. These can never be
changed in the browser: `ALMOND_ADMIN_ENABLED`, `ALMOND_ADMIN_NPUBS`,
`ALMOND_BIND_ADDR`, `ALMOND_CASHU_WALLET_PATH`, `ALMOND_CONFIG`,
`ALMOND_MANAGED_CONFIG`, `ALMOND_SERVE_FILES_MANIFEST_DIR`,
`ALMOND_SERVE_FILES_PATH`, `ALMOND_STORAGE_PATH`, `ALMOND_TLS_CERT` and
`ALMOND_TLS_KEY`.

The Docker image sets `ALMOND_PUBLIC_URL` (`http://localhost:3000`),
`ALMOND_STORAGE_MAX_FILES` and `ALMOND_CLEANUP_INTERVAL` as environment variables, so
these are read-only in a container; change them with `-e`.

## config.json

The file is at `<storage path>/config.json` unless `ALMOND_MANAGED_CONFIG` names
another one. Keep it on persistent storage. It can contain S3 keys and the metrics
token and is created readable only by its owner.

```json
{
  "version": 1,
  "settings": { "upload_max_age": "30d" },
  "root_admins": ["<hex public key>"],
  "collaborators": []
}
```

Only one Almond instance may use the file. Stop Almond before editing it by hand. To
appoint a new root administrator, remove the entries in `root_admins` and restart;
the log then shows a new setup token.

Collaborators have the same access to the console as root administrators. Manage them
under **Access**; changes apply immediately.

## Headless mode

```bash
ALMOND_ADMIN_ENABLED=false
```

No `/admin` route exists then (`404`), no setup token is created and `config.json` is
ignored, including settings saved earlier. Configure the server with flags,
environment variables or the dotenv file.

To keep the console but not let it save anything, set `ALMOND_MANAGED_CONFIG=none`
and list the administrators in `ALMOND_ADMIN_NPUBS`.
