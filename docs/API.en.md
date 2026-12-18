# Jineterr HTTP API

[Español](API.md) · **English**

Error messages and other texts returned by the server are in Spanish; this document quotes them verbatim.

Reference for the HTTP API of the Jineterr server, written from the source code (`src/main.rs` and the modules that register routes: `h78.rs`, `h3.rs` and `h10.rs`), not from the README. It describes version 1.3.7 of the code; the running version is given by `GET /api/status`.

- **Base URL:** `http://HOST:9192` (default port 9192; `--port` changes it). With `--hdhr-port N` the server also listens on that port with a minimal set of routes (see [HDHomeRun](#hdhomerun)).
- **Format:** JSON, unless the endpoint says otherwise (HTML, M3U, XMLTV, MPEG-TS, MP4, binaries or text).
- **Dates and times:** integers in Unix seconds (UTC).
- **Identifiers:** `{id}` is the numeric identifier of the channel, account, source, rule, user, recording or webhook, depending on the route.
- **Routes:** there are 114 combinations of method and path (107 on the main port and 7 on the `--hdhr-port` port). The [final table](#route-table) lists all of them.

## Conventions and errors

Errors carry the HTTP code and, unless "no body" is indicated, a plain-text message in Spanish with the reason.

| Code | When |
|---|---|
| `400` | Invalid value (the text says which). |
| `401` | `no autenticado` on protected routes; on the rest, each route's own text. |
| `403` | `solo para administradores` (plain text) on administrator routes |
| `404` | The item does not exist (or the user cannot see it). Many `DELETE` and `PATCH` routes respond `404` with no body. |
| `409` | Conflict: duplicate, business rule or a state that does not allow it. |
| `429` | Too many login attempts. |
| `500` | Database write failure or internal error (see below). |
| `502` | A download or the upstream of a channel fails. |
| `503` | Stream limit reached. |

- **Malformed body.** If a JSON body does not have the expected shape, a required field is missing or a type is wrong, the axum extractor responds; the code does not fix its status or its text. On administrator routes this check happens before the permission check.
- **Database errors.** Writes on most routes (users, channels, accounts, guides, sources, groups, stream settings, backups, webhooks, recordings) distinguish two cases: `409` with `ya existe un elemento con esos datos` if a constraint is violated (a duplicate), and `500` with a message in Spanish if the write fails (`no hay espacio en disco para guardar los cambios`, `la base de datos es de solo lectura`, `la base de datos está dañada: restaura una copia de seguridad`, `la base de datos está ocupada, inténtalo de nuevo` or `error de base de datos`). Creating a user with a repeated name responds `409` with `el usuario ya existe`.
- **Internal error.** Any panic in a handler responds `500` with the text `error interno`; the method and path (without the query) are logged and the server keeps serving. The routes for import rules, recording rules, DVR settings, group ranges, bulk editing, `/api/hdhr` and `POST /api/xtream` do not use the mapping above: a write failure there ends in this `500 error interno`.
- **Nonexistent routes.** They respond `404` with no body. With the open HDHomeRun active, the server logs the unhandled requests that do not start with `/api/` (except `/favicon.ico`), with the source IP.

## Authentication

Protected routes go through a middleware that accepts three ways of identifying, tried in this order; the first one that matches a valid user wins:

1. **Session cookie** `ck_session=<valor>`. It is set by `POST /api/login` and `POST /api/setup`. It lasts 30 days; it is `HttpOnly`, `SameSite=Strict`, `Path=/` and carries `Secure` if the request arrived over HTTPS (according to `X-Forwarded-Proto`).
2. **Header** `Authorization: Bearer TOKEN`.
3. **Query parameter** `?token=TOKEN`.

In forms 2 and 3, `TOKEN` is the user's personal token (`api_token`) or a session token. If none of the forms resolves to a user, the response is `401` with `no autenticado`. An expired account does not get in by any of the three: all of its sessions and tokens stop being valid.

### Personal token

Each user has an `api_token`, which lets them use the API without a cookie (for example, in a player's playlist). It is obtained with `GET /api/me` and replaced with `POST /api/me/token`; the previous one stops working.

### Open HDHomeRun token

When the administrator enables the open HDHomeRun, the server has its own token. It works only on `/stream/{id}` and `/xmltv.xml`, and only as `?token=`; on any other route it does not authenticate. No JSON response shows it: it appears inside the URLs of the root `/lineup.json`. It is regenerated with `POST /api/hdhr` and `regenerate_token: true`. Whoever enters with it is a client without an account (`HDHomeRun (abierto)`): it is not an administrator, sees all groups and has no stream limit of its own.

### Roles

- **Public:** no authentication.
- **User:** any user with a valid session or token.
- **Administrator:** a user with `admin = true`.

### Group visibility

A non-administrator user can have a list of visible groups (`groups`; empty = all). It applies to the channel list, groups, guide, `playlist.m3u`, `xmltv.xml`, HDHomeRun, `/stream`, `/play`, `/timeshift`, `/catchup`, recordings and active sessions. A channel outside the list responds `404` (its existence is not revealed). Administrators see everything.

### Proxy headers

To build the URLs returned to the client (playlist, HDHomeRun lineup, `address`, Xtream), the server uses `X-Forwarded-Proto` and `X-Forwarded-Host` if present and, otherwise, the `Host` header. A client's IP is always that of the TCP connection: the server does not look at `X-Forwarded-For`.

---

## Status and session

### GET /

Web interface (HTML embedded in the binary). Access: public. Response `text/html`.

### GET /api/status

Access: public.

```json
{ "setup_needed": false, "version": "1.3.7" }
```

`setup_needed` is `true` while no user exists.

### POST /api/setup

Creates the first user, who is an administrator, and logs in. It only works while there are no users. Access: public (no users).

| Field | Type | Required | Meaning |
|---|---|---|---|
| `username` | string | yes | 1 to 64 bytes: letters, numbers or `. _ - @`. |
| `password` | string | yes | At least 6 characters and at most 256 bytes. |

Response `200` with the `ck_session` cookie and `{ "username": "admin", "admin": true }`.

Errors: `409` `ya hay usuarios configurados`; `400` `usuario no válido (letras, números, . _ - @)` or `la contraseña debe tener al menos 6 caracteres` (this text also appears if it exceeds 256 bytes); `500` if the database fails.

### POST /api/login

Logs in. Access: public. Body: `username` and `password` (strings, required). Response `200` with the `ck_session` cookie and `{ "username": "juan", "admin": true }`.

Errors:

- `401` `usuario o contraseña incorrectos`. A failure takes 600 ms to respond. If the name does not have a valid format the response is the same, but that attempt does not count toward the limit.
- An expired account responds the same as a wrong password (`401`) and counts as a failed attempt.
- `429` `demasiados intentos, espera unos minutos`. The limit is per IP + user pair (name in lowercase): after 10 failures, and for 300 s from the first one in the window, that pair receives `429` without the password being checked. A success clears the counter. If the attempt log is full (4096 entries) and there are no expired entries, new pairs are not recorded. Xtream logins share this log.

Each failure emits the `user.login.failed` webhook (at most one per IP and minute).

### POST /api/logout

Deletes the cookie's session, if there is one, and expires the cookie. It does not require a session. Access: public. Response `204` no body with `Set-Cookie: ck_session=; Max-Age=0`.

---

## Own account

### GET /api/me

Access: user.

```json
{ "id": 1, "username": "juan", "admin": true, "api_token": "TOKEN", "timeshift_minutes": 60,
  "max_streams": 0, "expires_at": null, "groups": [] }
```

`timeshift_minutes` is the window the server started with (`--timeshift-minutes`; `0` = disabled). The other fields are those of the account (see [Users](#users)).

### POST /api/me/token

Generates a new `api_token` and invalidates the previous one. Access: user. Response `{ "api_token": "NUEVO_TOKEN" }`.

### POST /api/me/password

Changes the user's own password. Access: user. Body: `old` (current password) and `new` (new one, same rules as in `/api/setup`). Response `204` no body.

Changing a password **deletes all of that user's sessions**, including the current one: you have to log in again. Personal tokens do not change.

Errors: `401` `contraseña actual incorrecta`; `400` if the new one does not meet the rules.

---

## Users

All routes in this section are administrator routes.

Fields of a user:

- `id`, `username`, `admin`.
- `max_streams`: simultaneous streams allowed (0 = no limit). Live streams, timeshift and catch-up count; when exceeded, playback responds `503` with `límite de N streams simultáneos para el usuario «x» alcanzado`.
- `expires_at`: Unix seconds from which the account stops being valid (`null` = never).
- `groups`: visible channel groups (empty = all).

The password hash and the personal token are never returned. There is no route to change the role (`admin`) or the name of an existing user.

### GET /api/users

```json
[
  { "id": 1, "username": "juan", "admin": true, "max_streams": 0, "expires_at": null, "groups": [] },
  { "id": 2, "username": "ana", "admin": false, "max_streams": 2, "expires_at": 1798761599, "groups": ["Cine"] }
]
```

### POST /api/users

| Field | Type | Required | Meaning |
|---|---|---|---|
| `username` | string | yes | Same rules as in `/api/setup`. |
| `password` | string | yes | Same rules as in `/api/setup`. |
| `admin` | boolean | no | Defaults to `false`. |
| `max_streams` | integer | no | 0 to 1000. Defaults to 0. |
| `expires_at` | integer | no | Unix seconds. Defaults to no expiry. |
| `groups` | string[] | no | Visible groups; spaces are trimmed and duplicates are removed ignoring case. Defaults to all. |

Response `{ "id": 3 }`.

Errors: `400` invalid username or password, `máximo de streams: de 0 (sin límite) a 1000` or `lista de grupos no válida` (more than 1000 groups or any of more than 200 characters); `409` `el usuario ya existe`; `500` if the database fails.

### PATCH /api/users/{id}

Changes a user's limits. Each field is optional: a missing one is left untouched.

| Field | Type | Meaning |
|---|---|---|
| `max_streams` | integer | 0 to 1000 (0 = no limit). |
| `expires_at` | integer or `null` | Unix seconds; `null` removes the expiry. |
| `groups` | string[] | Visible groups; `[]` = all. |

Response `204` no body. Errors: `400` out-of-range values; `404` `usuario no encontrado`; `409` `no se puede caducar al último administrador activo` (an attempt is made to expire an administrator with a past or present date and no other non-expired administrator remains); `500`.

### DELETE /api/users/{id}

Deletes the user and their sessions. Response `204` no body. Errors: `400` `no puedes borrarte a ti mismo`; `404` no body; `500`.

### POST /api/users/{id}/password

Changes the password of any user and deletes all their sessions. Body: `password` (string, required; same length rules). Response `204` no body. Errors: `400` `la contraseña debe tener al menos 6 caracteres`; `404` no body if the user does not exist; `500`.

---

## Channels and sources

Each channel belongs to an account (M3U playlist) and is identified there by playlist name and URL. Channels merged into another one (see [Merge duplicates](#post-apichannelsmerge-duplicates)) do not appear in the lists.

### GET /api/channels

Lists the channels, including disabled ones, in `position` order. Access: user (only those in their groups). For a non-administrator, `url` arrives empty (it is the source URL, which may carry the operator's credentials).

```json
[
  {
    "id": 12,
    "account_id": 1,
    "name": "La 1 HD",
    "group": "Generalistas",
    "logo": "https://logos.example/la1.png",
    "tvg_id": "la1.es",
    "tvg_name": "La 1",
    "url": "https://origen.example/la1.mpd",
    "has_key": true,
    "number": 1,
    "enabled": true,
    "position": 0,
    "epg_id": "la1.es",
    "catchup_days": 7,
    "has_catchup": true,
    "extra_sources": 1,
    "profile": "copy"
  }
]
```

- `has_key`: the primary channel has a ClearKey key. The key is never exposed.
- `epg_id`: manual link to the guide (`null` if there is none). If missing, `tvg_id` is used.
- `catchup_days`: catch-up days declared by the playlist (`null` if it does not declare them). `has_catchup`: whether the channel has a catch-up template (the template is not exposed).
- `extra_sources`: alternative sources (manual and merged).
- `profile`: stream profile (`copy`, `audio` or `transcode`; see [Stream profiles](#stream-profiles)).

### PATCH /api/channels/{id}

Changes a channel. Only the fields sent are modified. Access: administrator (`403` `solo para administradores` for everyone else).

| Field | Type | Meaning |
|---|---|---|
| `name` | string | Name. It is marked as edited and survives playlist refreshes. |
| `group` | string | Group. Same as `name`. |
| `logo` | string | Logo URL; only `http://` or `https://`, up to 2048 characters, without spaces or `"`, `<`, `>`. It is marked as edited. Empty removes it and the channel goes back to the playlist's logo. |
| `number` | integer | Channel number. `0` or negative removes it. |
| `enabled` | boolean | Enabled or not. |
| `epg_id` | string | Identifier in the guide. Empty removes it. |
| `profile` | string | `copy`, `audio` or `transcode`. Any other value is rejected by the extractor. |

Response `204` no body. Errors: `400` `el logo debe ser una URL http:// o https:// de hasta 2048 caracteres, sin espacios`; `404` no body if the channel does not exist; `500`.

#### Stream profiles

| Profile | Effect |
|---|---|
| `copy` | Copies video and audio without re-encoding (default value). |
| `audio` | Copies the video and re-encodes the audio to AAC 128 kbps (fixes AC3/EAC3). |
| `transcode` | H.264 video (`libx264`, `veryfast`) and AAC 128 kbps audio. |

The profile applies to `/stream`, `/play`, `/live` (Xtream), timeshift, recordings and catch-up. In addition, on the direct path (source without ClearKey) the MP4 output always re-encodes the audio to AAC, even if the profile is `copy`, because the audio of a copied MPEG-TS or HLS does not fit as is into fragmented MP4.

### POST /api/channels/reorder

The ids given take the first positions, in that order. Access: administrator. Body: array of ids, for example `[12, 3, 7]`. Response `204`.

### POST /api/channels/bulk

Bulk editing, in a single transaction. Access: administrator.

| Field | Type | Meaning |
|---|---|---|
| `ids` | integer[] | Up to 5000 ids (duplicates are ignored). Required and non-empty. |
| `action` | string | `enable`, `disable`, `set_group` or `renumber`. |
| `group` | string | With `set_group`: target group (up to 200 characters). It marks the group as edited. |
| `start` | integer | With `renumber`: first number. |

`renumber` assigns consecutive numbers from `start` following the current order of the list. If any number would overwrite that of another channel, nothing is changed and it responds `409` with the groups that collide. Response `{ "changed": 12 }` (existing channels among those given). There is no deletion of individual channels.

Errors: `400` `no hay canales seleccionados`, `máximo 5000 canales por operación`, `falta el grupo`, `falta el número inicial`, `el nombre del grupo es demasiado largo`, `acción no válida (enable, disable, set_group o renumber)` or the range of `start`; `409` on the numbering collision.

### POST /api/channels/merge-duplicates

Merges enabled channels with the same normalized name (in any group or account). The first one (by position and id) stays as the primary and the others become hidden alternative sources. Access: administrator.

```json
{ "merged": 4, "groups": ["La 1 HD (3 fuentes)", "Eurosport 1 (2 fuentes)"] }
```

### POST /api/channels/{id}/unmerge

Separates the channels merged into the given one. Access: administrator. Response `{ "separados": 2 }` (0 if there were none).

### GET /api/channels/{id}/sources

Sources of the channel in priority order: the primary, the merged ones and the manual ones. Access: administrator.

```json
[
  { "id": null, "kind": "primary", "label": "Principal", "host": "origen.example", "has_key": true },
  { "id": 7, "kind": "manual", "label": "Respaldo", "host": "otro.example", "has_key": false }
]
```

`kind` is `primary`, `merged` or `manual`; `id` exists only on manual ones. `host` is only the host of the URL: neither the full URL nor the key is shown.

### POST /api/channels/{id}/sources

Adds a manual alternative source. Access: administrator.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `url` | string | yes | Must start with `http://` or `https://`. |
| `key` | string | no | ClearKey key (see [Key formats](#clearkey-key-formats)). Empty is equivalent to not sending it. |
| `label` | string | no | Label. Defaults to empty. |

Response `{ "id": 7 }`. Errors: `400` `la URL debe empezar por http:// o https://` or `clave ClearKey no válida (KID:KEY)`; `404` `canal no encontrado`; `500`.

### DELETE /api/sources/{id}

Deletes a manual source (primary and merged ones do not have this `id`). Access: administrator. `204`, or `404` no body.

### POST /api/sources/{id}/promote

Swaps a manual source with the channel's primary (URL and key). Access: administrator. `204`, or `404` no body.

### ClearKey key formats

The ClearKey key is read from the M3U playlist (`#KODIPROP` of `inputstream.adaptive`, including the `drm_legacy` and `drm` forms of Kodi 21) or is sent in `key` when adding a source. More than one `KID:KEY` pair is supported (up to 32). Accepted forms:

- `KID:KEY`.
- Several pairs separated by commas: `KID:KEY,KID:KEY`.
- `{KID:KEY}` (braces without quotes) and `{"KID":"KEY"}`.
- The inputstream.adaptive JSON: `{"keys":[{"kid":"…","k":"…"}]}`.
- The JSON `{"org.w3.clearkey":{"license":{"keyids":{"KID":"KEY"}}}}`.

Quotes, spaces, `;` and leftovers such as a trailing `\` are tolerated. The KID is accepted as 32-digit hexadecimal, as a UUID with hyphens or as 16-byte base64url; the key, as 32-, 48- or 64-digit hexadecimal or as 16-byte base64url. If a playlist declares `license_type`, it must contain `clearkey`. When stored, the key is normalized to lowercase hexadecimal, without repeated KIDs and sorted by KID: `KID:KEY` if it is a single one or `KID:KEY,KID:KEY`. Any piece that does not comply invalidates the whole key.

### GET /api/groups

Channel groups (not counting merged ones), with the total of channels and the enabled ones, sorted by name ignoring case. Access: user (sees only their groups).

```json
[ { "name": "Deportes", "total": 34, "enabled": 30 } ]
```

### POST /api/groups

Enables or disables all the channels of a group. The state is remembered: new channels of that group arriving in future imports are born with it. Access: administrator. Body: `name` (string) and `enabled` (boolean), both required. Response `{ "canales": 34 }` (channels affected).

### Group numbering

Access: administrator. The numbers are the same `number` that `tvg-chno` uses in `/playlist.m3u` and `GuideNumber` in the HDHomeRun lineup.

| Method | Path | Meaning |
|---|---|---|
| GET | `/api/groups/ranges` | `[ { "group": "Cine", "start": 100 } ]`, sorted by `start`. |
| POST | `/api/groups/ranges` | Body `{ "group": "Cine", "start": 100 }`. `start` between 1 and 1 000 000; `null`, absent or 0 or less removes it. It does not renumber. `400` if it exceeds 1 000 000. `204`. |
| POST | `/api/groups/renumber` | Body `{}` or `{ "group": "Cine" }`. Assigns consecutive numbers within each group with a range (or only in the given one), from its start and in the current order, in one transaction. Response `{ "groups": 2, "channels": 40 }`. `409` if two ranges (or a channel with its own number from another group) collide, with the detail and without changing anything, or if no group (or the given one) has a start number. |

---

## M3U playlists (accounts)

An account groups the channels of an M3U playlist. If it has a URL and `refresh_hours` greater than 0, the server downloads it again when that interval expires (expirations are checked every 15 minutes). A pasted-text account has no URL and is only updated with `POST /api/accounts/{id}/text`. Downloads are capped at 64 MB.

Synchronization adds the new channels, updates the existing ones (keeping the name, group and logo edited by hand, and preserving number, status and `epg_id`) and deletes those that are no longer in the playlist. A channel is identified by account, playlist name and URL. It accepts `http`, `rtsp`, `rtp` and `udp` URLs.

All routes in this section are administrator routes.

### GET /api/accounts

```json
[
  {
    "id": 1,
    "name": "Operador X",
    "url": "https://operador.example/lista.m3u",
    "refresh_hours": 12,
    "last_refresh": 1796630000,
    "channels": 245,
    "max_streams": 2,
    "user_agent": null,
    "in_use": 1
  }
]
```

- `url` is `null` on pasted-text accounts.
- `max_streams`: maximum number of simultaneous connections to the account's upstream (0 = no limit). Only shared sessions count (live, timeshift and recordings); catch-up does not.
- `user_agent`: User-Agent used to download the playlist and open its sources (`null` = the default browser one).
- `in_use`: connections the account currently has open to its upstream.

### POST /api/accounts

Creates an account and synchronizes its channels.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `name` | string | yes | Name. |
| `url` | string | no | Playlist URL; it is stored so the playlist can be refreshed. |
| `text` | string | no | M3U content already downloaded. If both `text` and `url` are sent, `text` is imported and the URL is stored. |
| `refresh_hours` | integer | no | Hours between automatic refreshes. Defaults to 0 (no refresh). |
| `max_streams` | integer | no | 0 to 1000. Defaults to 0. |
| `user_agent` | string | no | Up to 256 characters, no control characters. Empty = none. |

Response `{ "id": 3, "result": { "added": 120, "updated": 0, "removed": 0 } }`.

Errors: `400` `indica url o text`; `400` `la URL debe empezar por http:// o https://` (checked when downloading, that is, when `text` is not sent); `400` `no se encontraron canales en la lista`; `400` for an invalid limit or User-Agent (`el límite de streams debe estar entre 0 y 1000 (0 = sin límite)`, `el User-Agent no puede pasar de 256 caracteres`, `el User-Agent no puede llevar caracteres de control`); `502` if the download fails (the network error, or `la descarga supera el máximo de 64 MB`); `409`/`500`.

### PUT /api/accounts/{id}

Edits an account. Although the method is `PUT`, only the fields sent are changed.

| Field | Type | Meaning |
|---|---|---|
| `name` | string | Cannot be left empty. |
| `refresh_hours` | integer | Non-negative. |
| `max_streams` | integer | 0 to 1000. |
| `user_agent` | string | Empty removes it. |

Response `204`. Errors: `400` `el nombre no puede estar vacío`, `las horas de refresco no pueden ser negativas` or those of `POST`; `404` `cuenta no encontrada`; `500`.

### DELETE /api/accounts/{id}

Deletes the account and, in cascade, its channels and import rules. `204`, or `404` with no body.

### POST /api/accounts/{id}/refresh

Downloads the account's URL again and synchronizes. Response `{ "added": 2, "updated": 240, "removed": 0 }`. Emits the `account.refresh.ok` or `account.refresh.failed` webhook.

Errors: `404` `cuenta no encontrada`; `400` `la cuenta no tiene URL (lista pegada)` or `no se encontraron canales en la lista`; `502` if the download fails.

### POST /api/accounts/{id}/text

Synchronizes a pasted-text account with a new playlist. The body is the raw M3U text, not JSON; maximum size 32 MiB. Response: the same as `refresh`. Errors: `404` `cuenta no encontrada`; `400` `la cuenta tiene URL: usa «Refrescar»` or `no se encontraron canales en la lista`.

### POST /api/m3u/text

Compatibility route: pastes an M3U playlist (raw body) into the «Manual» account, which is created if it does not exist. It sets no limit of its own, so the default axum limit (2 MiB) applies; for large playlists, use `POST /api/accounts/{id}/text`. Response:

```json
{ "channels": 120, "result": { "added": 120, "updated": 0, "removed": 0 } }
```

`channels` is `added + updated`. Error: `400` `no se encontraron canales en la lista`.

### Import rules

Ordered rules per account that apply **only to new channels** during synchronization (never to existing ones or to what the administrator edits afterwards). Each rule has:

- `field`: `group` or `name` (the one from the playlist).
- `mode`: `contains`, `equals` or `prefix` (case-insensitive, no regular expressions).
- `value`: text to search for, 1 to 200 characters.
- `action`: `disable` (the channel is created disabled), `set_group` (with `arg` = target group, up to 200 characters; it is marked as edited and survives refreshes) or `skip` (it is not imported and stops the remaining rules).

Of several `set_group` rules, the first one that matches wins. Maximum 200 rules per account. All routes are administrator routes and validation errors are `400` with the reason.

| Method | Path | Meaning |
|---|---|---|
| GET | `/api/accounts/{id}/rules` | Lists the rules in order: `{ "id", "account_id", "position", "field", "mode", "value", "action", "arg" }`. |
| POST | `/api/accounts/{id}/rules` | Adds a rule at the end. Body: `field`, `mode`, `value`, `action` and `arg` (optional). Response `{ "id": 7 }`. `400` also if the account does not exist (`cuenta no encontrada`) or the maximum is reached (`máximo 200 reglas por cuenta`). |
| PUT | `/api/import-rules/{id}` | Replaces a rule (same body). `204`, or `404`. |
| DELETE | `/api/import-rules/{id}` | Deletes a rule. `204`, or `404`. |
| POST | `/api/accounts/{id}/rules/reorder` | Body: array of rule ids; they move to the front in that order and the rest keep their order after them. `204`. |
| GET | `/api/accounts/{id}/rules/preview` | How many current channels of the account each rule would match: `{ "total": 120, "rules": [ { "id": 7, "matches": 31 } ] }`. |

---

## Guide (EPG)

Guides are XMLTV sources, raw or gzip-compressed. Each channel is linked to a guide by its `epg_id` (or, if it has none, its `tvg_id`). When a guide is imported, the server automatically links the channels that do not have a link yet and re-checks the recording rules. Downloads are capped at 256 MB (compressed).

### GET /api/channels/{id}/guide

Programmes of a channel from `back` hours ago to `hours` hours ahead, counted from now. Access: user. When a guide is refreshed, what was already broadcast is kept for 7 days (sources usually only carry today onwards), so there is at most a week going back.

| Parameter | Type | Meaning |
|---|---|---|
| `hours` | integer | Hours ahead. Defaults to 24, clamped to 1–168. |
| `back` | integer | Hours back. Defaults to 0, clamped to 0–168. |

```json
[ { "channel": "la1.es", "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "Resumen de la jornada." } ]
```

`channel` is the channel's guide key, not its id. `desc` is not truncated. If the channel has no guide key, the response is `[]`. Error: `404` `canal no encontrado` (also if the user cannot see it).

### GET /api/epg/now

Current and next programme of each visible channel that has a guide (including disabled ones). Access: user. Response: an object keyed by channel id.

```json
{ "12": { "now":  { "channel": "la1.es", "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "" },
          "next": { "channel": "la1.es", "start": 1796643600, "stop": 1796645400, "title": "El tiempo", "desc": "" } } }
```

`now` or `next` are `null` if there is no programme. The next programme is searched for within the next 12 hours.

### GET /api/guide

Schedule of all visible channels (including disabled ones) in a window. Access: user.

| Parameter | Type | Meaning |
|---|---|---|
| `from` | integer | Start of the window. Defaults to one hour before now. |
| `to` | integer | End. Defaults to `from + 6 h`; clamped to at most `from + 24 h` and at least `from + 60 s`. |

```json
{ "12": [ { "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "Resumen de la jornada." } ] }
```

Only channels with programmes in the window appear. `desc` is truncated to 400 characters.

### POST /api/epg/automap

Links the channels without `epg_id` to the guide, by matching the identifier or the normalized name. It does not touch links made by hand. Access: administrator.

```json
{ "matched": 40, "already": 85, "approx": ["Canal X → canal.x"], "unmatched": ["Canal Y"] }
```

`approx` are links by similarity (not exact), to be reviewed; `unmatched`, the channels that could not be linked.

### GET /api/epg/sources

Lists the guide sources. Access: administrator (URLs may carry credentials).

```json
[ { "id": 1, "name": "Guía España", "url": "https://guia.example/epg.xml.gz", "refresh_hours": 12, "last_refresh": 1796630000, "programmes": 18234 } ]
```

`url` is `null` on pasted-text guides.

### POST /api/epg/sources

Creates a source and imports its content; if the import fails, the source is not kept. Access: administrator.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `name` | string | yes | Name. |
| `url` | string | no | Guide URL; it is stored so the guide can be refreshed. |
| `text` | string | no | Raw XMLTV. If sent, it is used instead of downloading. |
| `refresh_hours` | integer | no | Hours between automatic refreshes. Defaults to 0. |

Response `{ "id": 2, "programmes": 18234 }`. Errors: `400` `indica url o text`, `la URL debe empezar por http:// o https://` (only when downloading), `el XMLTV no contiene programas` or the XML read error; `502` if the download fails (including `la descarga supera el máximo de 256 MB`).

### DELETE /api/epg/sources/{id}

Deletes the source and, in cascade, its programmes and guide channels. Access: administrator. `204`, or `404` with no body.

### POST /api/epg/sources/{id}/refresh

Downloads the guide again and replaces its programmes. Access: administrator. Response `{ "programmes": 18200 }`. Emits `epg.refresh.ok` or `epg.refresh.failed`. Errors: `404` `fuente no encontrada`; `400` `la fuente no tiene URL` or XML read error; `502`.

---

## Live playback

Streams are served through a hub that shares a single upstream session among all viewers of the same channel and format (one `ffmpeg` per channel and format). When the last viewer leaves, the session closes after 8 seconds. All channels go through the proxy, with or without ClearKey, with these exceptions:

- **Direct redirect.** If the `direct_play` setting is enabled (off by default, see [Settings](#settings)) and no source of the channel has a key, `/stream/{id}` and `/play/{id}` respond `307` with `Location` equal to the channel's upstream URL. The client then goes straight to the upstream: no shared connection, failover, stream limit, timeshift or statistics.
- With ClearKey (any source with a key) the channel always goes through the proxy.

**Sources and failover.** The hub tries the channel's sources in priority order (main, merged, manual). One that fails is set aside for 90 seconds (it goes to the end of the queue) and the `source.failover` webhook is emitted the first time. Sources of an account that is already at its connection limit are skipped without penalizing them.

**Limits.** There are three: the global one (`max_streams` in [Settings](#settings)), the per-user one and the per-account one. The global limit counts the hub sessions plus individual streams (catch-up, `/timeshift/{id}/play` and `/recordings/{id}/play`). A viewer who joins an already open session does not count against the global limit.

A disabled or nonexistent channel, or one outside the user's groups, responds `404` `canal no encontrado`.

### GET /stream/{id}

Emits the channel live as MPEG-TS (`video/mp2t`). Access: user; the open HDHomeRun token with `?token=` also works. It is the URL that `/playlist.m3u` carries.

Errors:

- `404` `canal no encontrado`.
- `307` with `Location` pointing to the upstream (see above).
- `503` `límite de N streams simultáneos para el usuario «x» alcanzado` (user limit), `límite de N streams simultáneos alcanzado` (global limit) or `límite de conexiones de la cuenta alcanzado: todas las fuentes del canal están en su máximo`.
- `502` with the upstream error if no source opens (for example, `no se pudo lanzar ffmpeg` or `esquema de URL no admitido: «…»`).

### GET /play/{id}

Same as `/stream/{id}`, but as fragmented MP4 (`video/mp4`), for playback in the browser. It does not accept the open HDHomeRun token. Access: user. Same errors. On the direct path (source without ClearKey) the audio is always re-encoded to AAC.

---

## Timeshift and catch-up

### GET /api/timeshift/{id}

Timeshift status of a channel. Access: user.

```json
{ "window": 3600, "available": 1234 }
```

- `window`: configured window, in seconds (`--timeshift-minutes` × 60). `0` if disabled.
- `available`: seconds available backwards in the channel's buffer. `0` if the channel does not currently have an open MPEG-TS session.

Error: `404` `canal no encontrado`.

### GET /timeshift/{id}

Emits the channel as MPEG-TS starting `back` seconds ago and then following live. Access: user. It works with any channel, with or without ClearKey, as long as the server was started with `--timeshift-minutes N`. The buffer (on disk, per channel) only exists while the channel has an open MPEG-TS session: if there is none, one is opened and it starts live; if `back` exceeds what is stored, it starts from the oldest data available.

| Parameter | Type | Meaning |
|---|---|---|
| `back` | integer | Seconds back. Defaults to 0; clamped to `[0, window]`. |

Errors: `404` `el timeshift está desactivado (arranca con --timeshift-minutes N)`; `404` `canal no encontrado`; `503` stream limit (user, global or account); `502` if the upstream fails.

### GET /timeshift/{id}/play

Same as `/timeshift/{id}`, but remuxed to fragmented MP4 with `ffmpeg` (it must be in the `PATH`) for the browser. It also takes one extra global slot. Same parameters and errors, plus `500` if `ffmpeg` cannot be launched (the text is the system error). The global-slot `503` can occur before the `404` for disabled timeshift.

### GET /catchup/{id}

Emits a past segment as MPEG-TS. It works with any channel that has a catch-up template (the playlist's `catchup-source` attribute), with or without ClearKey. It does not use the hub: each request launches its own `ffmpeg` on the channel's main source (no failover or account connection limit; it does count against the global limit and the user's). The account's User-Agent and the channel's profile are applied. Access: user.

The template supports the placeholders `{start_iso}`, `{end_iso}`, `{utc}`, `{start}`, `{utcend}`, `{end}` and `{duration}`.

| Parameter | Type | Required | Meaning |
|---|---|---|---|
| `start` | integer | yes | Start of the segment. |
| `end` | integer | yes | End of the segment. |
| `offset` | integer | no | Seconds skipped from `start` (negative values are taken as 0). |

Validation: the end is trimmed to "now minus 30 s"; the duration cannot exceed 6 hours; the start cannot be earlier than "now minus `catchup_days`" (7 days by default, clamped to 1–400).

Errors: `404` `canal no encontrado`; `400` `este canal no tiene catch-up`, `el programa todavía no ha emitido nada que ver`, `máximo 6 horas por petición` or `fuera del límite del operador (N días)`; `503` stream limit; `502` if the upstream fails.

### GET /catchup/{id}/play

Same as `/catchup/{id}`, as fragmented MP4 for the browser. Same parameters and errors.

---

## Recordings and DVR

Recordings are scheduled with a start and end interval (maximum 12 hours) and are saved in the `recordings/` subfolder of the data directory. MPEG-TS is captured to `{id}-{canal}.ts` and, when it finishes successfully, it is remuxed to Matroska without re-encoding (`{id}-{canal}.mkv`; `GET /recordings/{id}/file` serves it as `video/x-matroska`). With the `ts` format, or if ffmpeg cannot convert it, or if the recording fails, the `.ts` is kept. Recordings run on the hub's shared session: they do not open another connection to the upstream and, if the live stream drops, they reattach (after 4 consecutive attempts without data they go to `failed`). They appear as a viewer in `viewers` of [`/api/sessions`](#get-apisessions) but not in `watchers`. The status is one of `scheduled`, `recording`, `done`, `failed`, `missed` (its time passed without starting) or `stopped` (stopped manually).

### GET /api/recordings

Lists the recordings, from newest to oldest. Access: user. A user with limited groups only sees those of channels they can see.

```json
[
  {
    "id": 4, "channel_id": 12, "channel_name": "La 1 HD", "title": "Telediario",
    "start": 1796640000, "stop": 1796641800, "status": "done",
    "file": "4-La_1_HD.ts", "size": 1024000, "error": null,
    "rule_id": null, "prog_start": 1796640120, "pad_before": null, "pad_after": null,
    "catchup_at": null
  }
]
```

- `file`: file name, or `null` if it does not exist yet. `size`: bytes; while it is `recording`, what the file takes up at that moment. `error`: reason if it failed, or `null`.
- `rule_id`: recording rule that created it. `prog_start`: start of the programme without padding. `pad_before` and `pad_after`: its own padding, in minutes.
- `catchup_at`: only on catch-up downloads, when it was requested (Unix); `start` and `stop` are then those of the already broadcast programme, and retention by days counts from `catchup_at`.

### POST /api/recordings

Schedules a recording. Access: administrator.

| Field | Type | Required | Meaning |
|---|---|---|---|
| `channel_id` | integer | yes | Channel id. |
| `start` | integer | yes | Start (a negative value is taken as 0). |
| `stop` | integer | yes | End. |
| `title` | string | no | Title; if empty, the channel name. |
| `guide` | boolean | no | If `true`, `start` and `stop` are those of a guide programme and the global DVR padding is applied to them. Defaults to `false`. |
| `pad_before` | integer | no | Minutes (0–60) before the programme, for this recording only. Implies applying padding. |
| `pad_after` | integer | no | Minutes (0–60) after. |

Response `{ "id": 5 }`.

Errors: `404` `canal no encontrado`; `400` `el intervalo no es válido o ya terminó` (the programme end is before or equal to the start, or has already passed), `los márgenes van de 0 a 60 minutos` or `máximo 12 horas por grabación` (padding included).

### POST /api/recordings/catchup

Downloads an already broadcast programme into the recordings, requesting it from the provider's catch-up. Access: administrator. The channel needs a catch-up template (`has_catchup`).

| Field | Type | Required | Description |
|---|---|---|---|
| `channel_id` | integer | yes | Channel. |
| `start`, `stop` | integer | yes | Start and end of the programme (Unix, seconds). The programme must have finished. |
| `title` | string | no | Title; defaults to the channel name. |

Response `{ "id": 6 }`. The recording is created as `recording`, with `catchup_at`, and the download continues in the background with its own `ffmpeg` (it does not use the hub; it counts against the global limit, not the account's). It goes as fast as the provider serves it. When finished it becomes `done` and goes through the same format, webhooks (`recording.start`, `recording.done`, `recording.failed`) and retention as the others; it can be stopped with `/api/recordings/{id}/stop`. If the provider delivers nothing it ends as `failed` with `no se recibieron datos`; if it stops sending for 90 s, with `el operador dejó de enviar datos`.

Errors: `404` `canal no encontrado`; `400` `este canal no tiene catch-up`, `el programa todavía no ha terminado` or the validation ones of [`/catchup/{id}`](#get-catchupid) (more than 6 hours, outside the provider's days); `409` `ese programa ya se está descargando`; `503` global stream limit or `el servidor se está apagando`.

### DELETE /api/recordings/{id}

Stops the recording if it is in progress, deletes the record and, half a second later, the file (only inside the recordings folder). Access: administrator. `204`, or `404` with no body.

### POST /api/recordings/{id}/stop

Stops a recording in progress, keeping what was recorded (it becomes `stopped`). Access: administrator. `204`, or `409` `la grabación no está en curso`.

### GET /recordings/{id}/file

Serves the file as `video/mp2t`, with support for range requests (`Range`). Access: user. `404` errors: `grabación no encontrada` (includes those of channels outside the user's groups), `todavía no hay archivo` or `el archivo ya no existe`.

### GET /recordings/{id}/play

Remuxes the recording to fragmented MP4 with `ffmpeg` (`-c copy`), on the fly, for the browser. Access: user. Errors: those of `/recordings/{id}/file`; `503` global stream limit; `500` if `ffmpeg` cannot be launched.

### DVR settings

Access: administrator.

| Method | Path | Meaning |
|---|---|---|
| GET | `/api/dvr/settings` | `{ "pad_before": 2, "pad_after": 5, "retention_days": 30, "format": "mkv" }`: padding in minutes (0–60), retention days (0–3650; 0 = forever) and format of finished recordings (`mkv`, the default, or `ts`). |
| POST | `/api/dvr/settings` | Changes only the fields sent and returns the result. `400` `los márgenes van de 0 a 60 minutos` or `la retención va de 0 a 3650 días (0 = para siempre)` or `el formato de grabación es «mkv» o «ts»`. |

### Recording rules

They automatically record the guide programmes whose title matches the rule. Access: administrator.

| Method | Path | Meaning |
|---|---|---|
| GET | `/api/rec-rules` | Lists the rules. |
| POST | `/api/rec-rules` | Creates a rule and searches the guide right away: `{ "id": 3, "created": 2 }`. |
| PUT | `/api/rec-rules/{id}` | Replaces the rule (same body) and searches again: `{ "created": 1 }`. `404` `regla no encontrada`. |
| DELETE | `/api/rec-rules/{id}` | Deletes it; its recordings are kept, without a rule. `204` or `404`. |

Rule body:

| Field | Type | Required | Meaning |
|---|---|---|---|
| `name` | string | no | Up to 100 characters. |
| `channel_id` | integer or `null` | no | `null` = any channel. Must exist. |
| `mode` | string | no | `contains` (default) or `equals`, case-insensitive. |
| `title` | string | yes | Text to search for in the title, 1 to 200 characters. |
| `only_new` | boolean | no | Defaults to `true`: do not schedule the same programme again (channel + title + start) even if the recording was deleted. |
| `enabled` | boolean | no | Defaults to `true`. |
| `keep_last` | integer | no | 0 to 1000; finished recordings that are kept (0 = all). |
| `pad_before`, `pad_after` | integer | no | 0 to 60 minutes; they replace the global ones. |

Validation errors: `400` with the reason (also `canal no encontrado` and `máximo 500 reglas de grabación`).

How it works: every ~10 minutes, after each guide import and when a rule is created or changed, the server looks at the programmes that start in the next 48 hours and creates the missing recordings (at most 200 per pass, the nearest first), with the rule in `rule_id`. For each programme the first matching rule (by id) applies. The same programme is never scheduled twice. Then it applies retention: it deletes the row and file of finished recordings (`done` or `stopped`) older than `retention_days` or beyond `keep_last` of their rule; it never touches a scheduled or in-progress one.

---

## Outputs for players

Only channels that are active and visible to the requester are listed. The `group` parameter accepts several groups separated by commas, case-insensitive.

### GET /playlist.m3u

M3U playlist. Each stream URL (`/stream/{id}`) carries the requester's personal token in `?token=`, so the playlist is a credential. Access: user. Parameter: `group` (optional). Response `audio/x-mpegurl`:

```
#EXTM3U
#EXTINF:-1 tvg-id="la1.es" tvg-chno="1" tvg-logo="https://logos.example/la1.png" group-title="Generalistas",La 1 HD
http://192.168.1.20:9192/stream/12?token=TOKEN
```

`tvg-id` is the channel's guide key, or `jineterr.{id}` if it has none.

Channels with catch-up also carry `catchup="default"`, `catchup-days` (the provider's, at most 7: what the guide keeps) and `catchup-source`, which points at Jineterr itself and not at the provider:

```
catchup-source="http://192.168.1.20:9192/catchup/12?start={utc}&end={utcend}&token=TOKEN"
```

The player (Kodi with IPTV Simple, TiviMate…) replaces `{utc}` and `{utcend}` with the start and end of the programme and requests [`/catchup/{id}`](#get-catchupid). The Xtream variant (`get.php`) does not carry these attributes.

### GET /xmltv.xml

XMLTV guide of the visible channels: real programmes from 6 hours back to 7 days ahead. Channels without schedule data get 3-hour blocks with their name and the description `Sin guía disponible`. With the open HDHomeRun token, or with `ids=number`, each channel's `id` is its number (the same `GuideNumber` as in the HDHomeRun lineup) instead of its guide key: Plex matches and sorts the guide by that id. Access: user; the open HDHomeRun token also works. Parameters: `group`, `ids` and `past` (days of already broadcast programmes to include, 0–7; by default only the last 6 hours; it lets the player have a past guide from which to offer catch-up). Response `application/xml; charset=utf-8`.

### HDHomeRun

Emulation of an HDHomeRun tuner for Plex, Jellyfin or Emby. There are two ways in, with the same responses:

- **With a token in the path**, `GET /hdhr/{token}/{file}`: the token is a user's personal token and the lineup is limited to what that user sees. Access: public (the token is in the path). Values of `{file}`: `discover.json`, `lineup_status.json`, `lineup.json`, `device.xml` and `lineup.post` (the last one only by `GET`; the rest respond `404` with no body). Errors: `401` `token no válido` (also if the account expired). The stream URLs of the lineup carry that same token.
- **Open, at the root**: `/discover.json`, `/lineup.json`, `/lineup_status.json`, `/device.xml` and `/lineup.post` (`GET` and `POST`). Access: public, but it only responds if the administrator enabled the open HDHomeRun; otherwise, `404` with `HDHomeRun abierto desactivado (actívalo en el panel)`. It lists all active channels and the stream URLs carry the open HDHomeRun token.

| `{file}` | Content |
|---|---|
| `discover.json` | `{ "FriendlyName": "Jineterr", "Manufacturer": "Silicondust", "ModelNumber": "HDHR5-4US", "FirmwareName": "hdhomerun5_atsc", "FirmwareVersion": "20230101", "DeviceID": "1A2B3C4D", "DeviceAuth": "jineterr", "TunerCount": 4, "BaseURL": "http://192.168.1.20:9192", "LineupURL": "http://192.168.1.20:9192/lineup.json" }`. `TunerCount` is the global maximum of streams clamped to 1–8, or 4 if there is no limit. |
| `lineup.json` | Array of `{ "GuideNumber": "1", "GuideName": "La 1 HD", "HD": 1, "VideoCodec": "H264", "AudioCodec": "AAC", "URL": "http://192.168.1.20:9192/stream/12?token=TOKEN" }`. `GuideNumber` is the channel number or, if it has none, its position in the list. Accepts `group`. |
| `lineup_status.json` | `{ "ScanInProgress": 0, "ScanPossible": 1, "Source": "Antenna", "SourceList": ["Antenna", "Cable"] }`. |
| `device.xml` | UPnP description (`application/xml`). |
| `lineup.post` | `200` with no body: the lineup is already built. |

Besides HTTP, with the open HDHomeRun enabled the server answers HDHomeRun UDP discovery (port 65001) and announces the device over SSDP (UDP 1900).

#### Extra HDHomeRun port

If the server starts with `--hdhr-port N` (for example 80, the one Plex tries after discovering the device), it also listens on that port with a minimal router: the HDHomeRun root paths above (with the same conditions) and `GET /stream/{id}`, which requires normal authentication (cookie, Bearer, `?token=` or the open HDHomeRun token). Any other path responds `404`.

#### GET /api/hdhr

Access: administrator.

```json
{ "open": false, "source": "Antenna", "device_id": "1A2B3C4D", "address": "http://192.168.1.20:9192", "udp_discovery": true }
```

`open`: open HDHomeRun enabled. `source`: `Antenna` or `Cable`. `device_id`: 8 hexadecimal digits. `address`: base URL as seen by the requester. `udp_discovery`: whether the server was able to open UDP port 65001.

#### POST /api/hdhr

Changes the configuration. Access: administrator. All fields are optional; it returns the same as the `GET`.

| Field | Type | Meaning |
|---|---|---|
| `open` | boolean | Enables or disables the open HDHomeRun. |
| `source` | string | `Antenna` or `Cable`; any other value is ignored without error. |
| `regenerate_token` | boolean | If `true`, generates a new token for the open HDHomeRun. |

---

## Xtream Codes

Compatibility with the Xtream Codes protocol for **live TV**, so that TiviMate, IPTV Smarters and similar apps can sign in with the server address and a Jineterr user and password. There are no movies or series: those actions return empty lists.

**It is off by default.** The protocol puts the password inside each channel's URL, so it can end up in histories, reverse proxy logs and M3U playlists. While the `xtream_enabled` setting is not `1`, all protocol routes respond `404`. If the server leaves your network, use it behind HTTPS.

### Xtream settings

| Method | Path | Meaning |
|---|---|---|
| GET | `/api/xtream` | Access: user. `{ "enabled": false, "server": "http://host:9192", "username": "ana", "formats": ["ts"] }`. |
| POST | `/api/xtream` | Access: administrator. Body `{ "enabled": true }` (required). Saves the setting, clears the credentials cache and returns the same as the `GET`. |
| POST | `/api/xtream/probe` | Access: administrator. Prepares an input account (see [below](#input-an-xtream-provider-as-an-account)). |

### Protocol authentication

The user and password go in the URL (`username=` and `password=`, or inside the path). They are those of the Jineterr account, with its limits: visible groups, simultaneous streams and expiry. The protocol's `Disabled` status is not used.

- Wrong credentials: `player_api.php` responds `200` with `{"user_info":{"auth":0}}`; `get.php`, `xmltv.php` and the streams, `401` `usuario o contraseña incorrectos`.
- Expired account: the same response as with wrong credentials (`auth: 0` or `401`), so as not to confirm that the password was correct.
- More than 10 failures in 5 minutes from the same IP with the same user: `429` `demasiados intentos, espera unos minutos` (same log and limit as `POST /api/login`). Each failure also takes 0.6 s.
- An in-memory cache of already verified credentials (SHA-256 key of user and password; 5-minute lifetime; 1000 entries) avoids repeating argon2 on every request. Each hit is checked again against the database, so changing the password, deleting the user or changing their limits or expiry takes effect immediately.
- Jineterr does not write these URLs or the passwords to any log.

### GET /player_api.php

Parameters: `username`, `password`, `action` (optional) and those specific to each action. Always `200` with JSON, except `404` if it is off and `429` if blocked. Without `action`:

```json
{
  "user_info": {
    "username": "ana", "password": "…", "message": "", "auth": 1, "status": "Active",
    "exp_date": "1893456000", "is_trial": "0", "active_cons": "1", "max_connections": "2",
    "allowed_output_formats": ["ts"]
  },
  "server_info": {
    "url": "tv.example", "port": "443", "https_port": "443", "server_protocol": "https",
    "rtmp_port": "0", "timezone": "UTC", "timestamp_now": 1796635800, "time_now": "2026-12-07 09:30:00"
  }
}
```

- `exp_date` is `null` if the account does not expire. `max_connections` is the user's stream limit (`"0"` = no limit); `active_cons`, the ones they have open now.
- `allowed_output_formats` only lists what is served: `ts`. There is no HLS.
- `url`, `port` and `server_protocol` come from `Host` (or `X-Forwarded-Host` and `X-Forwarded-Proto`); without an explicit port, the scheme's default is used. All times are UTC.

| `action` | Response |
|---|---|
| `get_live_categories` | `[ { "category_id": "1234567", "category_name": "Cine", "parent_id": 0 } ]`: one category per group with at least one visible active channel, sorted by name. Channels without a group go under «Sin grupo». |
| `get_live_streams` | Active, visible channels; `category_id` (optional) filters. Each item: `num`, `name`, `stream_type` (`"live"`), `stream_id` (channel id), `stream_icon`, `epg_channel_id`, `added` (`"0"`), `is_adult` (`"0"`), `category_id`, `category_ids`, `custom_sid`, `tv_archive` (`1` if the channel has catch-up), `direct_source` (`""`) and `tv_archive_duration` (catch-up days: the declared ones or 7; 0 if there is no catch-up). |
| `get_short_epg` | With `stream_id` and `limit` (default 4, maximum 100): the programmes still to air in the next 24 h. |
| `get_simple_data_table` | With `stream_id`: the programmes from 6 hours back to 48 ahead (maximum 400). |
| any other (`get_vod_categories`, `get_vod_streams`, `get_series_categories`, `get_series`…) | `[]`. |

`get_short_epg` and `get_simple_data_table` respond `{ "epg_listings": [ … ] }` (empty if the channel does not exist, is not visible or has no guide). Each item: `id`, `epg_id`, `title` and `description` **in base64**, `lang`, `start` and `end` (`YYYY-MM-DD HH:MM:SS`, UTC), `channel_id`, `start_timestamp`, `stop_timestamp`, `now_playing` and `has_archive` (`1` if the programme has already ended and the channel has catch-up).

`category_id` is a positive 31-bit integer derived from the group name: the first 4 bytes of the SHA-256 of the name (trimmed and lowercased) in big endian, with the high bit set to 0 (and 1 if the result is 0). It does not change when other groups are added or removed, nor across restarts. If two groups collide, the second in alphabetical order takes the next free number. Groups that differ only in letter case form one category. `epg_channel_id` is the channel's guide key (`jineterr.{id}` if it has none), the same as `tvg-id` in the playlists and `channel` in the XMLTV.

### GET /get.php

The same playlist as `/playlist.m3u` (all visible active channels, without the `group` filter), but with the stream URLs in Xtream form: `http://host:9192/live/{username}/{password}/{id}.ts`, with the user and password percent-encoded. Parameters: `username`, `password`; `type` and `output` are accepted and ignored (always `.ts`). Response `audio/x-mpegurl`. Errors: `401`, `403`, `429`, `404` (off).

### GET /xmltv.php

The same guide as `/xmltv.xml` for the user's visible channels. Parameters: `username`, `password`. Same errors.

### GET /live/{username}/{password}/{id}.ts

Live MPEG-TS with the behavior of `GET /stream/{id}` (shared hub, failover, limits, groups, expiry and direct redirect if enabled). Sessions appear in the statistics with the access `Xtream`. `{id}` can carry `.ts` or have no extension; with any other (`.m3u8`…) it responds `404`. Errors: `401`, `403`, `404`, `429`, `502`, `503`. The form `/{username}/{password}/{id}` without `/live` is not served.

### GET /timeshift/{username}/{password}/{minutes}/{start}/{id}.ts

Catch-up in Xtream form: `{minutes}` of duration (1–360) from `{start}`, formatted as `YYYY-MM-DD:HH-MM` (seconds are accepted: `YYYY-MM-DD:HH-MM-SS`) and **in UTC**. Equivalent to `GET /catchup/{id}` with `start` and `end`: same channel template and same checks. If `{start}` or `{minutes}` are not valid it responds `400` `inicio o duración no válidos` (before checking the credentials). It does not clash with `/timeshift/{id}` or `/timeshift/{id}/play`: they have a different number of segments.

### Input: an Xtream provider as an account

`POST /api/xtream/probe` (administrator). Body: `{ "server": "http://proveedor:8080", "username": "…", "password": "…" }`. The server can be written without `http://` and with or without a trailing slash; if a full address is pasted (`…/get.php?…`, `…/player_api.php?…`, `…/c`) it is trimmed to the base. Response:

```json
{
  "m3u_url": "http://proveedor:8080/get.php?username=…&password=…&type=m3u_plus&output=ts",
  "xmltv_url": "http://proveedor:8080/xmltv.php?username=…&password=…",
  "reachable": true, "max_connections": 2, "status": "Active", "exp_date": 1893456000
}
```

The user and password are percent-encoded. If the provider's `player_api.php` responds, its `max_connections` (only if greater than 0, capped at 1000), `status` and `exp_date` are returned; if it says `auth: 0`, `400` `el proveedor rechaza ese usuario o esa contraseña`; if it does not respond, `reachable` is `false` and the rest `null`, but the addresses are still valid. `400` also if the address or the credentials are not valid. Nothing is created: the interface uses `m3u_url` as the URL of a normal account (`POST /api/accounts`, with `max_streams` equal to `max_connections`) and, if requested, `xmltv_url` as a guide source (`POST /api/epg/sources`).

---

## Webhooks

Jineterr notifies external services (Home Assistant, ntfy, n8n…) of events with a JSON `POST`. All routes are administrator routes (the URLs can carry a token). Maximum 20 webhooks.

### GET /api/webhooks

`{ "webhooks": [ … ], "events": [nombres de evento], "dropped": 0 }`. `dropped` counts the events discarded because the queue was full since startup. Each webhook:

```json
{ "id": 1, "name": "Home Assistant", "url": "http://192.168.1.5:8123/api/webhook/x", "has_secret": true,
  "events": ["recording.done", "stream.start"], "enabled": true,
  "last_status": 200, "last_error": null, "last_at": 1796635800 }
```

The secret is never returned, only `has_secret`. `last_status` (HTTP code, or `null` if there was no response), `last_error` (text without the URL, or `null`) and `last_at` describe the last delivery.

### POST /api/webhooks

| Field | Type | Required | Meaning |
|---|---|---|---|
| `name` | string | yes | 1 to 100 characters, no control characters. |
| `url` | string | yes | `http://` or `https://`, up to 2048 characters, no spaces and with a host. Private addresses (`192.168.x.x`, `localhost`…) are accepted: the main use is notifying a service on the local network. |
| `events` | string[] | yes | Names from the event list, or `"*"` for all. At least one; duplicates are ignored. |
| `secret` | string | no | Up to 200 characters, no control characters. Empty or absent = no signature. |
| `enabled` | boolean | no | Defaults to `true`. |

Response `{ "id": 1 }`. Errors: `400` with the reason (`evento desconocido: x`, `elige al menos un evento`, `la URL no es válida`…); `409` `máximo 20 webhooks`; `500`.

### PUT /api/webhooks/{id}

Changes only the fields sent (same validations). An absent `secret` keeps the current one; `""` removes it. Response `204`. Errors: `400`; `404` `webhook no encontrado`; `500`.

### DELETE /api/webhooks/{id}

`204`, or `404` `webhook no encontrado`.

### POST /api/webhooks/{id}/test

Sends a `test` event (a single attempt, even if the webhook is disabled or does not include `test`) with `data` = `{ "message": "Prueba de Jineterr", "webhook": "<nombre>" }`. Response `{ "ok": true, "status": 200, "error": null }`; the result is also stored in `last_status`/`last_error`. `404` `webhook no encontrado`.

### Events

| Event | When | `data` fields |
|---|---|---|
| `stream.start` | A viewer receives their first data (live, timeshift or catch-up). | `user`, `user_id`, `channel` (`id`, `name`), `ip`, `client`, `kind` (`live`, `timeshift`, `catchup`), `format` (`ts`, `mp4`) |
| `stream.stop` | A viewer disconnects after having received data. | Those of `stream.start` plus `bytes` sent and `seconds` watched |
| `recording.start` | A recording starts. | `id`, `channel` (`id`, `name`), `title`, `status` |
| `recording.done` | It finishes (`status`: `done`, or `stopped` if it was stopped manually). | The above plus `size` |
| `recording.failed` | It fails, or server shutdown cuts it off. | The above plus `size` and `error` |
| `account.refresh.ok` / `account.refresh.failed` | An M3U playlist is refreshed (manually or automatically). | `id`, `name`, and `result` (`added`, `updated`, `removed`) or `error` |
| `epg.refresh.ok` / `epg.refresh.failed` | A guide is refreshed (manually or automatically). | `id`, `name`, and `result` (`programmes`) or `error` |
| `source.failover` | The hub sets aside a source that has failed (the first time; not repeated while it stays set aside). | `channel` (`id`), `source_host` (host and port only) |
| `update.available` | A new version is detected, once per version. It is detected when `/api/update` is queried and, if any webhook requests it, in a daily check. | `current`, `latest`, `release_page` |
| `user.login.failed` | A failed login, at most one per IP and minute. | `ip`, `user` (only if the account exists; otherwise `null`) |

Payloads carry only names and ids. They never include upstream URLs, passwords, tokens, secrets or ClearKey keys; error texts are stripped of any URL.

### Request

```
POST <url del webhook>
Content-Type: application/json
X-Jineterr-Event: recording.done
X-Jineterr-Signature: sha256=3a1f…        (solo si el webhook tiene secreto)

{"event":"recording.done","time":1767866400,"data":{"id":12,"channel":{"id":7,"name":"La 1 HD"},"title":"Informativo","status":"done","size":734003200}}
```

`time` is Unix seconds (UTC).

### Signature

With a secret, `X-Jineterr-Signature` is `sha256=` followed by the HMAC-SHA256 of the body (the bytes exactly as they arrive), with the secret as the key, in lowercase hexadecimal. To verify it, compute the HMAC over the raw body and compare in constant time:

```python
import hashlib, hmac
esperada = "sha256=" + hmac.new(secreto.encode(), cuerpo_bruto, hashlib.sha256).hexdigest()
valida = hmac.compare_digest(esperada, cabecera_firma)
```

The secret is stored in plain text in the database (it is needed to sign), so it is also included in the backups.

### Delivery

- Events go through a queue of 256 and a single worker; they never slow down a stream or a request. When the queue is full the event is discarded and counted in `dropped`.
- Each attempt waits at most 5 s, does not follow redirects (a `3xx` is a failure) and does not read the response body. A `2xx` is a success.
- It retries up to 3 times, with waits of 1 s and 3 s, only on network errors, `5xx`, `408` and `429`.
- Webhooks subscribed to the same event are delivered at the same time.

---

## Statistics

### GET /api/sessions

Active broadcast sessions: one per channel and format (viewers of the same channel and format share a session), plus one entry for each catch-up in progress. Access: user, with a restricted view if not an administrator.

```json
[
  {
    "channel": 12, "format": "ts", "viewers": 2, "bytes": 48113920, "started": 1796640000,
    "segments": 812, "seg_errors": 0, "refreshes": 40, "refresh_errors": 0, "skipped": 0,
    "max_gap_ms": 1200, "max_fetch_ms": 850, "avg_fetch_ms": 210, "slow_fetches": 0, "decrypt_errors": 0,
    "native_cenc": true, "kind": "clearkey",
    "bitrate_bps": 4200000,
    "watchers": [
      { "user": "ana", "user_id": 2, "ip": "192.168.1.30", "host": "portatil-ana.lan", "client": "VLC/3.0.20", "via": "token API",
        "channel": 12, "channel_name": "La 1 HD", "format": "ts", "kind": "live",
        "since": 1796640000, "bytes": 24056960, "bitrate_bps": 2100000 }
    ]
  }
]
```

- `format`: `ts` or `mp4`. `viewers`: connected viewers, including recordings. `bytes`: sent by the session since `started`.
- Session `kind`: `clearkey` (DASH decrypted by Jineterr) or `directo` (`ffmpeg` reads the URL and remuxes). Catch-up entries carry `kind: "catch-up"`, `viewers: 1` and do not carry the diagnostic counters or `native_cenc`.
- Upstream diagnostics (filled in for `clearkey` sessions; for `directo` they stay at 0): `segments` and `seg_errors` (segments downloaded and errors), `refreshes` and `refresh_errors` (reads of the MPD playlist), `skipped` (lost segments), `max_gap_ms` (longest wait between segments), `max_fetch_ms` and `avg_fetch_ms` (maximum and average duration of a segment download), `slow_fetches` (downloads longer than 1500 ms) and `decrypt_errors` (unreadable segments that were skipped). `native_cenc`: whether Jineterr does the decryption.
- `bitrate_bps`: bits per second sent in the last ~10 s. Only for administrators; for everyone else it is `0`.
- `watchers`: only for administrators (for everyone else, `[]`). `user` is `HDHomeRun (abierto)` for the client without an account. `via`: `sesión web`, `token API`, `HDHomeRun abierto` or `Xtream`. `kind`: `live`, `timeshift` or `catchup`. `client` is the User-Agent (max. 200 characters). `host` is the device name: the one the administrator set with [`POST /api/devices`](#post-apidevices) or, failing that, the one the network's name server gives for that IP (reverse DNS query, private IPv4 only, cached for 10 minutes); `null` if there is none. The IP is the socket's: behind a reverse proxy, the proxy's. Recordings and recording playback do not appear here.
- A user with limited groups receives only the sessions of channels they can see. Catch-up entries are received only by administrators.

### GET /api/history

Viewing history, most recent first. Access: administrator. It is written when the viewer disconnects (only if they received data). Entries older than 30 days are deleted and at most 50,000 rows are kept.

| Parameter | Meaning |
|---|---|
| `limit` | 1 to 1000 (default 100). |
| `user` | Exact name, case-insensitive. |
| `channel` | A number = channel id; otherwise, a fragment of the name. |

```json
[ { "id": 7, "user": "ana", "channel_id": 12, "channel": "La 1 HD", "kind": "live", "ip": "192.168.1.20",
    "client": "VLC/3.0", "started_at": 1796640000, "ended_at": 1796643600, "bytes": 912345678 } ]
```

`kind` is `live`, `timeshift` or `catchup`. `host` is the device name, as in [`/api/sessions`](#get-apisessions) (resolved when queried, not when the row is written).

### POST /api/devices

Names a device by its IP, so it can be recognised in sessions and history. Access: administrator. Body `{ "ip": "192.168.1.4", "name": "Plex del salón" }`; an empty or missing `name` removes it. Response `204`.

Errors: `400` `dirección IP no válida` or `el nombre del equipo admite hasta 60 caracteres`.

### GET /api/history/top

Most watched channels and users in the last 7 days (up to 10 of each), by total viewing time. Access: administrator.

```json
{ "channels": [ { "name": "La 1 HD", "sessions": 12, "seconds": 43200, "bytes": 9123456789 } ],
  "users":    [ { "name": "ana", "sessions": 20, "seconds": 50000, "bytes": 12345678901 } ] }
```

---

## Settings

### GET /api/settings

Access: administrator.

```json
{ "max_streams": 4, "direct_play": false, "active_streams": 1 }
```

- `max_streams`: global maximum of simultaneous streams (0 = no limit).
- `direct_play`: whether channels without ClearKey are redirected to the upstream server instead of going through the proxy (`false` by default).
- `active_streams`: open hub sessions plus the individual streams in progress.

### POST /api/settings

Access: administrator. Each field is optional (they can be saved separately); `{}` changes nothing. It is applied immediately and returns the same as the `GET`.

| Field | Type | Meaning |
|---|---|---|
| `max_streams` | unsigned integer | 0 to 1000. `0` = no limit. |
| `direct_play` | boolean | Enables or disables direct redirection. |

Error: `400` `máximo 1000 (0 = sin límite)`; `500` if the database fails.

---

## Backups

The server makes an automatic backup of the database every 24 hours (checking every hour) and another before each update. Backups go to the `backups/` subfolder of the data directory (`--data`, the current directory by default) with the name `jineterr-AAAAMMDDhhmmss.db` (UTC); the old `clearkey-…db` names are also accepted. The 10 most recent are kept, also after those created manually. All routes are administrator routes.

### GET /api/backups

From newest to oldest: `[ { "name": "jineterr-20261207093000.db", "size": 524288 } ]`.

### POST /api/backups

Creates a backup now and returns `{ "name": "jineterr-20261208101500.db" }`. If one already exists with the same second, it returns its name. `500` with the error if it cannot be written.

### DELETE /api/backups/{name}

`204`. Errors: `400` `nombre no válido`; `404` with no body.

### GET /api/backups/{name}/download

Downloads the backup (`application/octet-stream`, `Content-Disposition: attachment`). `404` with no body if the name is not valid or does not exist.

### POST /api/backups/{name}/restore

Restores the database from a saved backup. It replaces the entire database in use, including users, sessions and settings (so it can end the current session). Response `204`.

Errors: `400` `nombre no válido`; `400` `no es una base de datos válida: …`, `copia dañada: …` or `no parece una copia de Jineterr (falta la tabla …)`.

### POST /api/backup/restore

Restores from an uploaded file: the body is the binary of the `.db` downloaded earlier (maximum 1 GiB). Same responses and errors as the previous one, plus `500` if the temporary file cannot be written.

---

## Updating

The server checks the latest version published in the GitHub repository (`juanlusoft/jineterr`). The result is cached for 15 minutes, unless forced. All routes are administrator routes.

### GET /api/update

Parameter: `force` (boolean; `true` ignores the cache).

```json
{
  "current": "1.2.0", "latest": "1.3.0", "available": true, "installable": true,
  "url": "https://github.com/juanlusoft/jineterr/releases/tag/v1.3.0", "notes": "Texto de la versión…"
}
```

`installable`: the release publishes a binary and a SHA-256 checksum for this platform (Linux x86-64 and arm64). `notes`: up to 2000 characters. If the query to GitHub fails, the response is `200` with `{ "current": "1.2.0", "error": "…" }`, without `latest`.

### POST /api/update

Installs the latest published version and restarts the server. Steps: it queries GitHub again; if the version is not newer, `409`; if an update is already in progress, `409`; it makes a backup of the database (if that fails, it logs it and continues); it downloads the binary and its `.sha256` (only from `github.com/juanlusoft/jineterr/releases/download/`) and checks the checksum; it writes the binary next to the current one and runs it with `--version`, and only if it answers `jineterr <versión>` does it replace the executable; one second after responding, it restarts the process with the same arguments.

Response `{ "version": "1.3.0" }`. Errors: `502` if GitHub does not respond; `409` `ya tienes la última versión` or `ya hay una actualización en curso`; `500` if the release does not publish a binary for this machine, the checksum does not match, the binary does not start or the executable cannot be replaced (the text explains the case).

---

## Robustness

- **Orderly shutdown.** On `SIGTERM` or `SIGINT` the server stops accepting connections (also on `--hdhr-port`), cuts the recordings in progress (what has been received is flushed to the file; if they are cut before their end time the row is left as `failed` with `interrumpida por el apagado del servidor`), closes the hub sessions (the `ffmpeg` processes are killed and the FIFO and timeshift folders are deleted; viewers see the end of the stream), delivers the pending webhooks, flushes the SQLite WAL and exits with code 0. Everything is bounded to about 8 s; after that time it exits with code 1.
- **Restarts and crashes.** On startup, any recording that was still in `recording` becomes `failed` with `interrumpida por un reinicio`.
- **Background loops.** The automatic refreshes of playlists and guides, the daily backup, the recording scheduler and the DVR pass log a failure and continue on the next iteration; HDHomeRun discovery (UDP and SSDP) restarts after 5 s if it panics.

---

## Route table

114 combinations of method and path: 107 on the main port and 7 on the `--hdhr-port` one. "Credentials in the URL" means the Jineterr username and password in the URL itself, with Xtream enabled.

| Method | Path | Access | Port |
|---|---|---|---|
| GET | `/` | public | main |
| GET | `/api/status` | public | main |
| POST | `/api/setup` | public (no users) | main |
| POST | `/api/login` | public | main |
| POST | `/api/logout` | public | main |
| GET | `/api/me` | user | main |
| POST | `/api/me/token` | user | main |
| POST | `/api/me/password` | user | main |
| GET | `/api/users` | administrator | main |
| POST | `/api/users` | administrator | main |
| PATCH | `/api/users/{id}` | administrator | main |
| DELETE | `/api/users/{id}` | administrator | main |
| POST | `/api/users/{id}/password` | administrator | main |
| GET | `/api/channels` | user | main |
| PATCH | `/api/channels/{id}` | administrator | main |
| POST | `/api/channels/reorder` | administrator | main |
| POST | `/api/channels/bulk` | administrator | main |
| POST | `/api/channels/merge-duplicates` | administrator | main |
| GET | `/api/channels/{id}/sources` | administrator | main |
| POST | `/api/channels/{id}/sources` | administrator | main |
| POST | `/api/channels/{id}/unmerge` | administrator | main |
| DELETE | `/api/sources/{id}` | administrator | main |
| POST | `/api/sources/{id}/promote` | administrator | main |
| GET | `/api/groups` | user | main |
| POST | `/api/groups` | administrator | main |
| GET | `/api/groups/ranges` | administrator | main |
| POST | `/api/groups/ranges` | administrator | main |
| POST | `/api/groups/renumber` | administrator | main |
| GET | `/api/accounts` | administrator | main |
| POST | `/api/accounts` | administrator | main |
| PUT | `/api/accounts/{id}` | administrator | main |
| DELETE | `/api/accounts/{id}` | administrator | main |
| POST | `/api/accounts/{id}/refresh` | administrator | main |
| POST | `/api/accounts/{id}/text` | administrator | main |
| POST | `/api/m3u/text` | administrator | main |
| GET | `/api/accounts/{id}/rules` | administrator | main |
| POST | `/api/accounts/{id}/rules` | administrator | main |
| GET | `/api/accounts/{id}/rules/preview` | administrator | main |
| POST | `/api/accounts/{id}/rules/reorder` | administrator | main |
| PUT | `/api/import-rules/{id}` | administrator | main |
| DELETE | `/api/import-rules/{id}` | administrator | main |
| GET | `/api/channels/{id}/guide` | user | main |
| GET | `/api/epg/now` | user | main |
| GET | `/api/guide` | user | main |
| POST | `/api/epg/automap` | administrator | main |
| GET | `/api/epg/sources` | administrator | main |
| POST | `/api/epg/sources` | administrator | main |
| DELETE | `/api/epg/sources/{id}` | administrator | main |
| POST | `/api/epg/sources/{id}/refresh` | administrator | main |
| GET | `/stream/{id}` | user (or open HDHomeRun token) | main |
| GET | `/play/{id}` | user | main |
| GET | `/api/timeshift/{id}` | user | main |
| GET | `/timeshift/{id}` | user | main |
| GET | `/timeshift/{id}/play` | user | main |
| GET | `/catchup/{id}` | user | main |
| GET | `/catchup/{id}/play` | user | main |
| GET | `/api/recordings` | user | main |
| POST | `/api/recordings` | administrator | main |
| POST | `/api/recordings/catchup` | administrator | main |
| DELETE | `/api/recordings/{id}` | administrator | main |
| POST | `/api/recordings/{id}/stop` | administrator | main |
| GET | `/recordings/{id}/file` | user | main |
| GET | `/recordings/{id}/play` | user | main |
| GET | `/api/dvr/settings` | administrator | main |
| POST | `/api/dvr/settings` | administrator | main |
| GET | `/api/rec-rules` | administrator | main |
| POST | `/api/rec-rules` | administrator | main |
| PUT | `/api/rec-rules/{id}` | administrator | main |
| DELETE | `/api/rec-rules/{id}` | administrator | main |
| GET | `/playlist.m3u` | user | main |
| GET | `/xmltv.xml` | user (or open HDHomeRun token) | main |
| GET | `/hdhr/{token}/{file}` | public (token in the path) | main |
| GET | `/discover.json` | public (if HDHomeRun is open) | main |
| GET | `/lineup.json` | public (if HDHomeRun is open) | main |
| GET | `/lineup_status.json` | public (if HDHomeRun is open) | main |
| GET | `/device.xml` | public (if HDHomeRun is open) | main |
| GET | `/lineup.post` | public (if HDHomeRun is open) | main |
| POST | `/lineup.post` | public (if HDHomeRun is open) | main |
| GET | `/api/hdhr` | administrator | main |
| POST | `/api/hdhr` | administrator | main |
| GET | `/api/xtream` | user | main |
| POST | `/api/xtream` | administrator | main |
| POST | `/api/xtream/probe` | administrator | main |
| GET | `/player_api.php` | credentials in the URL | main |
| GET | `/get.php` | credentials in the URL | main |
| GET | `/xmltv.php` | credentials in the URL | main |
| GET | `/live/{username}/{password}/{id}.ts` | credentials in the URL | main |
| GET | `/timeshift/{username}/{password}/{minutes}/{start}/{id}.ts` | credentials in the URL | main |
| GET | `/api/webhooks` | administrator | main |
| POST | `/api/webhooks` | administrator | main |
| PUT | `/api/webhooks/{id}` | administrator | main |
| DELETE | `/api/webhooks/{id}` | administrator | main |
| POST | `/api/webhooks/{id}/test` | administrator | main |
| GET | `/api/sessions` | user (restricted view) | main |
| GET | `/api/history` | administrator | main |
| POST | `/api/devices` | administrator | main |
| GET | `/api/history/top` | administrator | main |
| GET | `/api/settings` | administrator | main |
| POST | `/api/settings` | administrator | main |
| GET | `/api/backups` | administrator | main |
| POST | `/api/backups` | administrator | main |
| DELETE | `/api/backups/{name}` | administrator | main |
| GET | `/api/backups/{name}/download` | administrator | main |
| POST | `/api/backups/{name}/restore` | administrator | main |
| POST | `/api/backup/restore` | administrator | main |
| GET | `/api/update` | administrator | main |
| POST | `/api/update` | administrator | main |
| GET | `/discover.json` | public (if HDHomeRun is open) | `--hdhr-port` |
| GET | `/lineup.json` | public (if HDHomeRun is open) | `--hdhr-port` |
| GET | `/lineup_status.json` | public (if HDHomeRun is open) | `--hdhr-port` |
| GET | `/device.xml` | public (if HDHomeRun is open) | `--hdhr-port` |
| GET | `/lineup.post` | public (if HDHomeRun is open) | `--hdhr-port` |
| POST | `/lineup.post` | public (if HDHomeRun is open) | `--hdhr-port` |
| GET | `/stream/{id}` | user (or open HDHomeRun token) | `--hdhr-port` |
