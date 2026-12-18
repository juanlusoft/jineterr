# jineterr

[Español](README.md) · **English**

Self-hosted IPTV server written in Rust, with a web interface. It gathers your M3U playlists and XMLTV guides and serves the channels to Plex, Jellyfin, Emby, VLC, TiviMate or the browser. Its speciality is **DASH channels with ClearKey encryption** (`#KODIPROP`), which it decrypts itself.

A single binary (~16 MB) plus ffmpeg, with the data in SQLite. Its limits are listed under "What it doesn't do".

The interface is available in Spanish and English: it picks one from your browser, and you can change it in Settings → My account or on the sign-in screen. Error messages sent by the server are in Spanish in both languages.

## What it does

**Playlists and channels**
- **M3U playlists**: several accounts (URL or pasted text) with automatic refresh every few hours. Reads `#KODIPROP`, `tvg-id`, `tvg-chno`, logo and group. Refreshing keeps your edits.
- **Xtream providers as input**: enter server, username and password, and Jineterr prepares the playlist and the guide.
- **Channels**: rename, group, number, logo, enable or disable, reorder, manual EPG ID and bulk editing.
- **Groups**: enable or disable whole groups (the rule is remembered for future imports) and numbering by ranges (for example, Movies from 100).
- **Import rules** per account: disable, move to another group or skip new channels by name or group.
- **Several sources per channel**: add alternative URLs by hand or merge duplicates by name (🔀). If the main one fails, the proxy tries the next and sets the failed one aside for 90 s.

**Playback**
- **Shared proxy**: every channel goes through Jineterr, with or without ClearKey. There is a single ffmpeg per channel and format no matter how many clients watch; it closes 8 s after the last one leaves. If the source stops sending data for 30 s, the session is rebuilt automatically.
- **ClearKey**: downloads the DASH segments, decrypts them in Rust and hands them to ffmpeg in the clear, to deliver MPEG-TS (`/stream/N`) or MP4 for the browser (`/play/N`).
  - Schemes `cenc` (AES-CTR), `cbcs` (AES-CBC with pattern and constant IV) and `cbc1`, checked against Shaka Packager output and, for `cenc`, against real channels.
  - With several keys, each track uses the one for its KID; if the key for a KID is missing, the channel does not start and the error names it.
  - Keys are accepted in their usual forms, one or several: `KID:KEY,KID:KEY`, `{KID:KEY}`, `{"KID":"KEY"}`, inputstream.adaptive JSON in hex or base64url, and Kodi 21 `drm_legacy`/`drm`.
- **Stream profiles** per channel: copy as is, re-encode only the audio to AAC, or re-encode everything.
- **Timeshift** (optional, `--timeshift-minutes N`): go back in a channel; only what was broadcast since someone opened it is available.
- **Catch-up** (if your playlist has `catchup-source`): watch past programmes from the guide, with ±1/±10 min jumps and a slider. It is served by the provider; nothing is stored on your machine unless you press "Download": the past programme is then saved to Recordings like any other recording.
- **Player in the panel**: the "Expand" button stretches it to the whole browser tab while keeping the controls (Esc to go back).

**Guide and recordings**
- **EPG (XMLTV)**: several sources (`.xml` or `.xml.gz`), automatic refresh, now/next, a 24 h guide per channel and automatic channel matching. Programmes already broadcast are kept for 7 days, so they can be picked for catch-up.
- **Recordings**: scheduled from the guide or with "Record now". They use the shared proxy and are saved as MKV (or TS, selectable in the DVR settings). Download with Range support and playback in the browser.
- **DVR**: rules that record programmes whose title matches, padding before and after, and retention by days or by number of recordings.

**Outputs**
- `/playlist.m3u` (filter with `?group=A,B`) and `/xmltv.xml`. The playlist advertises catch-up for the channels that have it, so Kodi (IPTV Simple), TiviMate and the like offer past programmes from their guide; with `/xmltv.xml?past=7` the guide also carries the last 7 days.
- **Plex, Jellyfin and Emby (HDHomeRun)**: automatic discovery over UDP 65001 and SSDP/UPnP, or a manual `IP:port` address. Off by default; turn it on in Settings → Plex / HDHomeRun, because it works **without login**, like a real tuner. Streams use their own token, which is only good for watching channels, not for the API.
- **Xtream Codes** (live TV only) for TiviMate, IPTV Smarters and the like, with your Jineterr username and password. Off by default.

**Administration**
- **Users**: the first start creates the administrator; regular users can only browse and watch. Each can have a simultaneous-stream limit, an expiry date and a set of visible groups. Passwords use argon2id, sessions use a cookie, and each user has a personal token for player URLs.
- **Limits**: on streams overall, per user and per provider account (plus a custom User-Agent per account).
- **Statistics**: who is watching what right now (user, device, IP and player; the stream counter at the top opens it), history and most-watched channels. Each device can be given a name.
- **Webhooks**: notifications to Home Assistant, ntfy, n8n and the like (playback start and stop, recordings, refreshes, source failover, new version, failed sign-ins), with optional HMAC signature.
- **Backups**: manual, automatic every 24 h (the last 10), download and restore.
- **Updates** from the panel.

The full HTTP API is in [docs/API.en.md](docs/API.en.md).

## Docker Compose

The repository includes a ready-made [`docker-compose.yml`](docker-compose.yml) (host network, `./data` as volume, `--hdhr-port 80`, healthcheck):

    git clone https://github.com/juanlusoft/jineterr.git && cd jineterr
    docker compose pull && docker compose up -d     # pulls ghcr.io/juanlusoft/jineterr:latest

The image is published on GHCR for `linux/amd64` and `linux/arm64` (Raspberry Pi 4/5, ARM servers); Docker picks yours.
To build it yourself from source: `docker compose up -d --build`.

Without access to GHCR, download the `linux/amd64` image from [Releases](../../releases), load it and start without `--build`:

    docker load -i jineterr-docker.tar.gz
    docker compose up -d

Open `http://server:9192` and create the administrator.

| Port | What for | When |
|---|---|---|
| 9192/tcp | Web panel, API and streams | Always |
| 80/tcp | Only the HDHomeRun routes (what Plex probes after discovery) | With `--hdhr-port 80` |
| 65001/udp | HDHomeRun discovery | With the tuner enabled in the panel |
| 1900/udp | SSDP discovery | With the tuner enabled in the panel |

Data lives in `./data`: `jineterr.db` (channels, accounts, users, guide, settings and keys), `backups/`, `recordings/` and `timeshift/`.
It contains credentials and keys: never push it to a repository.

| Option | Default | Description |
|---|---|---|
| `--port N` | `9192` | Panel port |
| `--data PATH` | `.` (`/data` in the image) | Data folder |
| `--hdhr-port N` | off | Extra port with only the HDHomeRun routes |
| `--timeshift-minutes N` | off | Minutes of buffer for delayed viewing |
| `JINETERR_NATIVE_CENC=0` (variable) | built-in decryption | Makes ffmpeg do the decryption |

## Docker by hand

The image comes from GHCR (`linux/amd64` and `linux/arm64`). To update: `docker pull ghcr.io/juanlusoft/jineterr:latest`,
`docker rm -f jineterr` and run `docker run` again.

For Plex to discover it on its own you need host networking (UDP broadcast does not reach Docker's bridge network) and, optionally, port 80,
which Plex probes after discovering the device:

    docker run -d --name jineterr --init --restart unless-stopped --network host -v jineterr-data:/data ghcr.io/juanlusoft/jineterr:latest \
        --port 9192 --data /data --hdhr-port 80

Without that everything still works, but you have to add the tuner by hand in Plex with `IP:9192`.

With a regular bridge network:

    docker run -d -p 9192:9192 -v jineterr-data:/data ghcr.io/juanlusoft/jineterr:latest
    # with 30 min of timeshift:
    docker run -d -p 9192:9192 -v jineterr-data:/data ghcr.io/juanlusoft/jineterr:latest --port 9192 --data /data --timeshift-minutes 30
    # building it yourself: docker build -t jineterr .  and use `jineterr` instead of the GHCR image

## Without Docker (needs ffmpeg)

    cargo run --release -- --port 9192 --data ./data [--timeshift-minutes 30]
    jineterr ts "http://host/channel.mpd#clearkey=KID:KEY" > output.ts   # stream-profile mode

It only runs on Linux and other Unix systems. [Releases](../../releases) has binaries for Linux x86-64 and arm64.

## Updating

In **Settings → Updates** (administrators only) Jineterr checks the latest version published in this repository and, if there is
a new one, the "Update" button installs it: it downloads the release binary, verifies its SHA-256 checksum and that it starts, makes
a backup first, puts it in place of the current one and restarts itself. Streams in progress are cut for a few seconds.

- Binaries are published for Linux x86-64 and arm64. On other platforms the panel tells you about the new version but you have to build it.
- In Docker the new binary lives inside the container: if you recreate it (`docker compose up --force-recreate`, `down`/`up`)
  the image's version comes back. To make it stick, update the image: `docker compose pull && docker compose up -d`
  (or, if you build it yourself, `git pull && docker compose up -d --build`).
- It needs outbound access to `api.github.com` and `github.com`. Nothing is checked or installed unless you ask.

## Migrating from Dispatcharr

Dispatcharr publishes its playlist and guide in standard formats. In Jineterr, add an account with
`http://dispatcharr:9191/output/m3u` and an EPG source with `http://dispatcharr:9191/output/epg` (`tvg-chno` numbers are read).
For ClearKey channels use your original playlist with its `#KODIPROP` lines. There is no direct importer for its database.

## Security

- The session uses an `HttpOnly; SameSite=Strict` cookie. The server speaks HTTP: behind a TLS proxy or tunnel, forward
  `X-Forwarded-Proto` and `X-Forwarded-Host`, and the cookie will carry `Secure` and the playlist and HDHomeRun URLs will use your https domain.
- Change your password in Settings → My account (6 characters minimum).
- The personal token goes in the playlist and stream URLs (`?token=`): whoever has the URL can watch your channels. Regenerate it in Settings → My account.
- At most 10 failed sign-in attempts per user and IP address every 5 min.
- Playlist and guide URLs (which usually carry the provider's credentials) are only visible to administrators.
- With "Plex / HDHomeRun" enabled, anyone on your network can watch the channels without a password. Turn it off before exposing the port outside your home.
- If you enable "Redirect channels without ClearKey to the source" (Settings → Limits), viewers receive the original playlist URL
  (with the provider's credentials, if it carries them).
- Xtream Codes is off by default: that protocol puts the user's password in every channel URL. If you enable it outside your network, put it behind HTTPS.
- The container runs as root (it needs to in order to open port 80).

Jineterr ships no channels, playlists or keys. Use it only with content you have the right to access.

## What it doesn't do

- Xtream movies and series (VOD): live TV only.
- Plugins; there are webhooks instead.
- DRM other than ClearKey (Widevine, PlayReady), or the `cens` scheme (ffmpeg does not decrypt it properly either).
- Windows: Linux and other Unix systems only.

## If Plex can't find it

`docker logs jineterr | grep -E "hdhr|ssdp"` shows every SSDP search and every HDHomeRun request with the IP it came from. If nothing shows up
when Plex searches, multicast/UDP traffic is not reaching the server (Docker bridge network without `--network host`, a different VLAN or a firewall).
Every guide download (`GET /xmltv.xml`) shows up there too.

**Channels out of order or unmatched in Plex.** The guide Plex receives identifies each channel by its number, the same as on the
tuner, and Plex matches and sorts by it. If you come from v1.3.1 or earlier (where the identifier was a name), refresh the guide in
Plex and redo the matching: rescan in the channel-mapping window or, if that is not enough, delete the DVR and add it again.

## Performance

**Capacity.** Test on 12 cores with a low-bitrate test stream: 30 viewers on one channel → 2 ffmpeg (one per format,
TS for VLC/Plex and MP4 for the browser); 20 different channels at once → 20 ffmpeg, ~55 MB of RAM each and ~7 % CPU in
total; 60 viewers across 20 channels → all of them receive data. There is no fixed limit in the code: it is set by RAM (about 55 MB
per channel and format in use), upstream bandwidth and your provider's simultaneous-stream limit.
Catch-up, recording playback and timeshift in the browser use one ffmpeg per viewer (they are not shared).

**Stability on a real live channel.** A sports channel from a real playlist, 720p50 at 5.24 Mbps (the highest in that playlist), two 10-minute runs:
- Video and audio with **no gaps, repeats or jumps**: 30,401 frames at exactly 20 ms, 0 lost segments, 0 source errors.
- Segment download: 48 ms average, 163 ms maximum. Server: ~3 % CPU and ~44 MB of RAM.
- The CDN sometimes delivers two segments together (waits of ~4.4 s instead of 2 s, about 26 times in 10 min). Since the stream
  starts ~10 s behind live (the provider's window), the player always had ≥5 s of buffer: no stutter
  with any normal player. The trade-off: you watch 7–10 s behind the broadcast.
- Live diagnostics: `GET /api/sessions` (segments, errors, lost segments, longest wait, download times).

**Memory.** ffmpeg's CENC decryption (tested up to version 9) accumulates memory without bound on long live streams
(~2 MB/min at 50 fps). Jineterr decrypts on its own, so ffmpeg receives clear video and its memory stays flat
(~56 MB per channel in use). `GET /api/sessions` reports `native_cenc` and `decrypt_errors`. The built-in decryption was validated
packet by packet against the clear original (20 min, 116,000 packets) and against ffmpeg's decryption on
real segments from 5 channels (video and audio); `cargo test` includes real samples.

## Development

`cargo test --locked`. Every push runs the tests on GitHub Actions. Contribution rules are in [AGENTS.md](AGENTS.md) (in Spanish).
For end-to-end testing there are scripts in `scripts/`: `make_test_stream.sh` (encrypted test DASH, requires Docker)
and `live_server.py` (serves it at live pace).

Publishing a version: bump the version in `Cargo.toml` and push the tag `vX.Y.Z`; the `Release` workflow attaches the binaries
(x86-64 and arm64), their `.sha256` files and the Docker image, and publishes the multi-arch image on GHCR.
