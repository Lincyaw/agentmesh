# AgentMesh Share

`agentmesh share serve` starts a separate HTTP listener with an embedded Chinese web UI. It never starts the agent daemon and has no routes to sessions, commands or workspaces. The CLI and browser use the same HTTP API.

## Run it

```sh
cargo build --locked --profile compact
export PATH="$PWD/target/compact:$PATH"
agentmesh share serve
```

The default origin is `http://127.0.0.1:8799`. Use this address for a local trial or forward the same port over SSH. `127.0.0.1` on a phone means the phone, not the server.

On a **trusted network** bind to the actual LAN address, for example:

```sh
# Server
agentmesh share serve --bind 192.168.1.20:8799 --quota-mib 2048
# Another device
export AGENTMESH_SHARE_SERVER=http://192.168.1.20:8799
agentmesh share put photo.jpg --pickup
```

Everyone who can reach the listener can publish. There is no account system or global upload password. Use a VPN or put access control and TLS in front of it before allowing untrusted traffic. With an HTTPS reverse proxy, keep the listener on loopback, pass the original `Host`, allow 4 MiB request bodies, and set `--public-url https://share.example.org`. Serve at the origin root, not a path prefix. The public origin controls allowed hosts, browser origins and QR links. Use this same origin for CLI `--server` or `AGENTMESH_SHARE_SERVER`. Forwarded IP headers are ignored; clients behind one proxy share the failed-attempt limit.

## Send and receive

Paste text, a URL or a screenshot on the home page. Drop files or use the file picker. `Ctrl/Cmd+Enter` submits. The browser keeps management receipts and stars in site storage. Clearing site data loses those management credentials. The service does not provide a public index.

```sh
# Capture a command's output. Keep the receipt private.
git status --short --branch | agentmesh share put --expire 1h --pickup
agentmesh share put results.csv plot.png --expire 30m
agentmesh share url https://example.org/docs --slug handbook

# Use the ID or the six-digit code from a receipt.
agentmesh share info handbook
agentmesh share get 012345
agentmesh share get "$ID" -o ./downloads/
```

Creation writes JSON including `id`, `url`, `preview`, `expires` (Unix seconds), the private `owner` token and optional `code`. Send **only** `url` or `code`. A code works for up to ten minutes, never beyond the resource expiry. `get` writes raw UTF-8 or a single file to stdout. Specify a new file or an existing directory with `-o`. Multiple files require a directory, created if missing; colliding names are numbered, never overwritten. Diagnostics go to stderr. `info` reads metadata without spending a view.

Set `AGENTMESH_SHARE_PASSWORD` to require a password on creation or supply it when opening a protected share. For deletion or changing a redirect, set `AGENTMESH_SHARE_OWNER` to that item's owner token in the invoking process. Send credentials only to a trusted server. A password gates access; it does not encrypt the stored file or note.

```sh
printf 'https://example.org/new-docs\n' | agentmesh share update handbook
agentmesh share delete handbook
```

## Write together

```sh
printf '# Release notes\n' | agentmesh share put --kind note --title Release --slug release-notes
agentmesh share info release-notes
printf '# Release notes\n- Shipped\n' | agentmesh share update release-notes --revision 1
agentmesh share get release-notes > release.md

agentmesh share put --kind board --slug team-log </dev/null
printf 'Build complete' | agentmesh share append team-log
agentmesh share put --kind inbox --slug submissions
agentmesh share append submissions report.pdf
```

- `note` and `clipboard` replace the shared text on save. Clipboard actions are explicit; nothing monitors the system clipboard. The browser checks revisions every three seconds while visible. Saving a stale draft gets HTTP 409; compare the new text before saving again. This is revision-based editing, not character-level merging. The preview supports headings, lists, blockquotes and fenced code.
- `board` appends messages. `folder` is a shared file library; `inbox` accepts submissions but only its owner can list and download them. Treat links as write access unless you set a password.
- `info` reports both `instance` (changes on deleting and reusing a link) and `revision` (increments on each write). For deferred automation, set `AGENTMESH_SHARE_INSTANCE` to the saved instance when calling `update` or `append`. Use `update --revision` to avoid replacing newer edits. Independent appends can commit from the same starting revision.
- `/direct` connects two browsers using WebRTC on a reachable LAN. The server keeps connection descriptions in memory for up to five minutes. No STUN/TURN service or file relay is configured. Keep both pages open. One file at a time, up to 128 MiB in receiver memory.

## Limits and storage

The default lifetime is one day (`--expire 1m` to `30d`). `--once` or `--max-views N` applies to text, URLs and file bundles. A successful open or direct redirect spends one view. An open grants access to that revision's attachments until expiry, deletion or a server restart, so a multi-file download counts once. Opening the preview of a limited item requires confirmation. Automated link previews can follow direct redirects. Exhausting views prevents new opens; it is not physical erasure.

For a private one-time text use the browser's encrypted-message option on HTTPS or localhost. Web Crypto encrypts the body with a fresh AES-GCM key; the key lives in the link fragment and is not sent to the API. The title and other metadata remain visible to the server. Copy the complete link immediately. There is no pickup code, QR, recoverable key or CLI decryption for this mode.

The server stores metadata and attachment chunks in `<data-dir>/share/shares.sqlite3` with SQLite WAL. `--data-dir` defaults to the platform's AgentMesh data directory. Text is limited to 1 MiB, bundles to 256 files. `--quota-mib` defaults to 10 GiB of file content including staged uploads; allow additional space for SQLite, text and WAL. The server collects expired items and unfinished uploads older than 24 hours every minute. SQLite can reuse freed pages without shrinking the file.

## HTTP automation

```sh
curl --fail-with-body http://127.0.0.1:8799/api/items \
  -H 'Content-Type: application/json' \
  -d '{"kind":"text","content":"build complete","ttl":3600,"pickup":true}'
```

`GET /api/items/{id}` returns metadata. `POST /api/items/{id}/open` takes `{}` or a JSON `password` or `owner`; supply `instance` to pin the resource. `POST /api/pick` accepts a string `code` including leading zeros. Public unlimited text is readable at `/r/{id}`. For protected or limited content use the returned `access` value on `/r/{id}?access=…` or `/d/{id}/{file_id}?access=…`. Do not log these URLs.

`PATCH /api/items/{id}` requires `instance`, `revision` and `content` or `files`. For an append to a board, folder or inbox, also send `request_id` (32 random lowercase hex characters). Reuse that ID and the exact payload for a retry after a lost response. The server returns the original committed revision without adding a duplicate. A changed payload under the same ID, a replaced resource or a stale replacement write returns HTTP 409. `DELETE` requires `owner`.

To upload a file, choose a random 32-character lowercase hex ID. `PUT /api/blobs/{file_id}?offset=0` takes up to 4 MiB of raw bytes and returns the next `offset`. Repeat with that offset; send an empty PUT for an empty file. `GET /api/blobs/{file_id}` reports the staged offset. Bind completed uploads atomically with `POST /api/items` using `{"kind":"files","files":[{"id":"…","name":"report.pdf","size":123}]}`. The browser can resume after reselecting the same large file in the same tab with Web Crypto available; otherwise retry without reloading.
