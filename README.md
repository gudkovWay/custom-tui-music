<div align="center">

<img src="./assets/banner.svg" width="100%" alt="tmus (custom-tui-music) — Lightweight Rust music daemon and TUI backed by mpv, YouTube Music, SoundCloud and Quickshell">

<br><br>

<p>
  <a href="https://www.rust-lang.org"><img src="./assets/badges/rust.svg" height="28" alt="Rust"></a>
  <a href="https://mpv.io"><img src="./assets/badges/mpv.svg" height="28" alt="mpv"></a>
  <a href="https://github.com/yt-dlp/yt-dlp"><img src="./assets/badges/ytdlp.svg" height="28" alt="yt-dlp"></a>
  <a href="https://github.com/gudkovWay/quickshell"><img src="./assets/badges/quickshell.svg" height="28" alt="Quickshell"></a>
  <a href="https://specifications.freedesktop.org/mpris-spec/latest/"><img src="./assets/badges/mpris.svg" height="28" alt="MPRIS2"></a>
  <a href="https://systemd.io/"><img src="./assets/badges/systemd.svg" height="28" alt="systemd"></a>
  <a href="https://github.com/gudkovWay/.dotfiles"><img src="./assets/badges/dotfiles.svg" height="28" alt=".dotfiles"></a>
</p>

<br>

<a href="#showcase"><kbd>&nbsp;Showcase&nbsp;</kbd></a>
<a href="#features"><kbd>&nbsp;Features&nbsp;</kbd></a>
<a href="#architecture"><kbd>&nbsp;Architecture&nbsp;</kbd></a>
<a href="#quickshell"><kbd>&nbsp;Quickshell&nbsp;</kbd></a>
<a href="#install"><kbd>&nbsp;Install&nbsp;</kbd></a>

</div>

<br>

<a id="showcase"></a>
<p align="center"><img src="./assets/headers/showcase.svg" width="100%" alt="01 SHOWCASE — RATATUI TUI · QUICKSHELL TMUSVIEW · 52 MiB PSS"></p>

<p align="center">
  <img src="./assets/tui-preview.svg" width="100%" alt="tmus Ratatui terminal UI alongside Quickshell TmusView native companion panel">
  <br>
  <sub><b>Left:</b> <code>tmus</code> Ratatui two-column library &amp; mixed-provider playlist view · <b>Right:</b> live <code>Quickshell</code> <code>TmusView</code> over <code>tmus events</code> NDJSON stream</sub>
</p>

Measured on the same machine playing the same track — designed as a native Wayland alternative to Electron wrappers:

| Player | Processes | Memory Footprint | Notes |
|---|---:|---:|---|
| **`tmusd` + `mpv`** | **2** | **52 MiB PSS** | Native Rust daemon + `mpv` JSON-IPC + 8 GiB LRU disk cache |
| `ytmdesktop` (Electron) | 11 | 1,329 MiB RSS | Chromium renderer + GPU + utility processes |

<br>

<a id="features"></a>
<p align="center"><img src="./assets/headers/features.svg" width="100%" alt="02 FEATURES — MULTI-PROVIDER · OFFLINE CACHE · 10-BAND ISO EQ"></p>

- **Multi-provider catalog by default:** YouTube Music (InnerTube) and SoundCloud (`api-v2`) are queried in parallel with deterministic YTM-first ordering, mixed queues, unified `Liked Music` (`local:liked`), and cross-provider local playlists.
- **Zero-copy browser session auth:** Reads existing Chromium, Firefox, and Zen cookies automatically — no manual DevTools header pasting.
- **8 GiB LRU offline audio cache:** Next-track prefetch, pinning (`tmus cache pin`), playlist warming (`tmus cache warm`), and instant zero-network replay for cached tracks.
- **10-band ISO equalizer:** Live `mpv` lavfi EQ (`32 Hz`–`16 kHz`, `±15 dB`) with 20 built-in presets and per-band CLI/JSON control.
- **Desktop shell native integration:** Persistent newline-delimited JSON event stream (`tmus events`), MPRIS2 (`org.mpris.MediaPlayer2.tmus`), StatusNotifierItem (SNI) tray icon, and Discord Rich Presence.

<details>
<summary><b>TUI Keybindings</b> — interactive Ratatui interface (run <code>tmus</code> with no arguments)</summary>

<br>

| Keys | Action |
|---|---|
| `q`, `Ctrl+C` | Quit TUI (daemon keeps playing) |
| `Tab` | Switch tabs (`Library` / `Queue` / `Search`) |
| `j`/`k`, `↑`/`↓` | Move cursor |
| `h`/`l`, `←`/`→` | Exit / open playlist |
| `Enter` | Play selected item (single track from search starts radio) |
| `Space` | Play / Pause |
| `n` / `p` | Next / Previous track |
| `+` / `-` | Volume up / down |
| `s` / `r` | Toggle shuffle / cycle loop mode (`none` → `track` → `queue`) |
| `f` / `d` | Like / Dislike selected track (disliking active track skips it) |
| `a` | Add selected track to playlist (picker + inline `+ New playlist…`) |
| `D` | Remove track from playlist or delete playlist |
| `Ctrl+D` | Toggle visibility of disliked tracks |
| `c` | Cycle catalog source filter (`all` → `ytmusic` → `soundcloud`) |
| `Ctrl+R` | Reload provider browser sessions |
| `/` / `Esc` | Enter / leave search mode |

</details>

<details>
<summary><b>CLI Reference</b> — one-shot subcommands &amp; <code>--json</code> queries for scripts/keybinds</summary>

<br>

Every subcommand executes one request against `tmusd` and exits immediately; query commands accept `--json` for shell/UI integrations.

| Command | Description |
|---|---|
| `tmus` | Launch interactive TUI |
| `tmus toggle \| pause \| stop \| next \| prev` | Transport controls |
| `tmus play [<provider>:<id>]` | Play current/first track or replace queue with a single track |
| `tmus play-playlist <id> [--track <p>:<id>]` | Play playlist (persists source and auto-refills queue near tail) |
| `tmus play-context <p>:<id>,… [--start N]` | Replace queue with explicit track list |
| `tmus radio <provider>:<id>` | Start seed radio with automatic tail refill |
| `tmus seek [+|-]<sec>` | Relative or absolute seek |
| `tmus vol [+|-]<0..100>` | Relative or absolute volume |
| `tmus loop none\|track\|queue`, `tmus shuffle on\|off\|toggle` | Playback modes |
| `tmus status`, `tmus queue`, `tmus queue-goto <N>` | Player state and queue inspection/jump (0-based) |
| `tmus home [--provider P] [--json]` | First page of recommendation shelves (600s single-flight cache) |
| `tmus home-more <cursor> [--provider P] [--json]` | Next recommendation page by daemon cursor |
| `tmus library [--provider P] [--json]` | Aggregated library (`local:liked` + local &amp; provider playlists) |
| `tmus library-tracks <pl>` / `library-tracks-more <pl>` | Paginated playlist track listing |
| `tmus liked [--json]` | Unified deduplicated likes across local ratings and providers |
| `tmus search <query> [--kind all\|tracks\|artists\|playlists] [--provider P]` | Multi-provider catalog search |
| `tmus rate <p>:<id> like\|dislike\|none`, `tmus ratings` | Track ratings (mirrors likes to providers) |
| `tmus providers`, `tmus source [<id>\|all]` | Inspect provider auth status or focus catalog source |
| `tmus pl new\|ls\|add\|rm\|rm-at\|rename\|del` | Local and provider playlist management |
| `tmus eq [--on\|--off\|--preset X\|--band N:G\|--json]` | 10-band ISO equalizer (32 Hz–16 kHz, ±15 dB, 20 presets) |
| `tmus cache stats\|pin\|unpin\|gc\|warm <pl>` | Offline audio cache management |
| `tmus events` | Stream live daemon events as NDJSON lines |
| `tmus ping`, `tmus stop-daemon` | Daemon RTT healthcheck (no autostart) / clean shutdown |

</details>

<br>

<a id="architecture"></a>
<p align="center"><img src="./assets/headers/architecture.svg" width="100%" alt="03 ARCHITECTURE — TMUSD NDJSON · MPV IPC · WORKSPACE CRATES"></p>

<p align="center">
  <img src="./assets/architecture.svg" width="100%" alt="tmus architecture diagram: Clients and desktop shells connected via NDJSON Unix socket to tmusd daemon, mpv JSON-IPC, YouTube Music, SoundCloud and SQLite LRU cache">
</p>

| Crate | Responsibility |
|---|---|
| [`tmus-core`](crates/tmus-core) | Domain models (`Track`, `TrackId`, `EqState`, `Config`), NDJSON control protocol, browser cookie extraction |
| [`tmus-provider`](crates/tmus-provider) | Provider traits (`Account`, `Catalog`, `Resolver`) |
| [`tmus-ytmusic`](crates/tmus-ytmusic) | YouTube Music provider (InnerTube + `yt-dlp` fallback chain) |
| [`tmus-soundcloud`](crates/tmus-soundcloud) | SoundCloud provider (`api-v2` + `yt-dlp`) |
| [`tmus-player`](crates/tmus-player) | `mpv` JSON-IPC wrapper, queue, single-flight resolve gate |
| [`tmus-daemon`](crates/tmus-daemon) | `tmusd`: Unix socket server, auto-refill watcher, persistence, MPRIS2, SNI tray, Discord RPC, offline cache |
| [`tmus-tui`](crates/tmus-tui) | `tmus`: Ratatui interface and one-shot CLI subcommands |

<details>
<summary><b>Providers &amp; Engineering Notes</b> — resolution pipeline, cancellation, locking &amp; cache isolation</summary>

<br>

- **YouTube Music (`tmus-ytmusic`):** InnerTube catalog (`search`, `browse`, `next`) authenticated via browser cookies + `SAPISIDHASH`. Stream resolution supports `fast_resolve` (direct InnerTube player request, `<1s`) with automatic fallback to a probed `yt-dlp` client chain (`web_embedded` → `web_music` → `mweb`, verified with `Range: bytes=0-0`).
- **SoundCloud (`tmus-soundcloud`):** `api-v2.soundcloud.com` for search, `/stream` home feed, likes, and playlists using browser `oauth_token` cookies (public search and playback work without login). Stream resolution uses `yt-dlp` pinned to progressive audio so offline cache files play cleanly without HLS manifests.
- **Single-flight resolve &amp; generation cancellation:** Rapid skipping cancels stale `yt-dlp` resolves via command generations and defers next-track prefetch by 500 ms; cached tracks bypass the resolve gate completely and remain isolated from background cache fillers.
- **Playlist tail auto-refill:** `play-playlist` persists the active playlist source in `queue.json` and transparently loads subsequent catalog pages as playback approaches the end of the queue.
- **Single-instance locking &amp; orphan cleanup:** `tmusd` acquires an exclusive `<runtime>/tmus.lock` and cleanly shuts down `mpv` on exit, with scoped `orphan_sweep` protection that never touches isolated test instances.
- **Cache event throttling &amp; resilience:** `Event::CacheProgress` is throttled to 2 Hz and SQLite runs with `synchronous=NORMAL` + rate-limited LRU `accessed_at` updates. Failed tracks surface `last_error` in `tmus status` and auto-advance up to 3 consecutive failures before stopping.

</details>

<br>

<a id="quickshell"></a>
<p align="center"><img src="./assets/headers/quickshell.svg" width="100%" alt="04 QUICKSHELL — NDJSON STREAM · MPRIS2 · SNI TRAY · MEDIA KEYS"></p>

- **Quickshell (Primary, zero-polling):** In [`gudkovWay/.dotfiles`](https://github.com/gudkovWay/.dotfiles), [`config/quickshell/services/Tmus.qml`](https://github.com/gudkovWay/.dotfiles/blob/main/config/quickshell/services/Tmus.qml) maintains a persistent `tmus events` NDJSON stream (`state_changed`, `position`, `track_changed`, `queue_changed`, `rating_changed`, `playlists_changed`), while [`config/quickshell/modules/media/TmusView.qml`](https://github.com/gudkovWay/.dotfiles/blob/main/config/quickshell/modules/media/TmusView.qml) embeds queue, library, playlists, search, ratings, and provider filtering (`ALL` / `YTM` / `SC`) inside `MediaShade` and `MediaPopout`.
- **MPRIS2 &amp; SNI Tray:** Works out of the box with any Wayland/X11 bar or media controller via `org.mpris.MediaPlayer2.tmus` (coalesced `PropertiesChanged`) and `org.kde.StatusNotifierItem` (auto re-registration on shell restart).
- **Legacy Noctalia Plugin:** The Luau plugin (`plugin_api = 32`) remains available in [`packaging/noctalia/tmus`](packaging/noctalia/tmus).

#### Wayland / Hyprland Hardware Media Keys

Wayland daemons do not grab global hotkeys directly. Bind hardware keys to `~/.cargo/bin/tmus` with `bindl` so music controls work reliably even on the lockscreen or when a browser also exposes MPRIS:

```conf
bindl = , XF86AudioPlay, exec, ~/.cargo/bin/tmus toggle
bindl = , XF86AudioNext, exec, ~/.cargo/bin/tmus next
bindl = , XF86AudioPrev, exec, ~/.cargo/bin/tmus prev
bindl = , XF86AudioStop, exec, ~/.cargo/bin/tmus stop
```

<br>

<a id="install"></a>
<p align="center"><img src="./assets/headers/install.svg" width="100%" alt="05 INSTALL — CARGO WORKSPACE · SYSTEMD USER UNIT · CONFIG"></p>

Runtime dependencies: `mpv` and `yt-dlp`.

```sh
cargo install --path crates/tmus-tui
cargo install --path crates/tmus-daemon
install -Dm644 packaging/tmusd.service ~/.config/systemd/user/tmusd.service
systemctl --user daemon-reload
systemctl --user enable --now tmusd.service
```

Launch the TUI with `tmus`, or control playback from scripts/keybinds via `tmus <subcommand>`. Pass `tmusd --no-tray` to disable the SNI tray icon or `tmusd --no-rpc` to disable Discord Rich Presence.

<details>
<summary><b>Configuration</b> — optional <code>~/.config/tmus/config.toml</code> (all fields have working defaults)</summary>

<br>

Unknown fields are rejected loudly. Runtime state (`queue.json`, `state.json`) lives beside `config.toml` and should never be committed to dotfiles.

```toml
# IMPORTANT: top-level keys must appear BEFORE the first [section] header.
volume = 45.0
mpv = "mpv"
yt_dlp = "yt-dlp"
audio_format = "bestaudio[acodec=opus]/bestaudio"
discord_rpc = true
# Set your own Application ID from Discord Developer Portal, or pass TMUS_DISCORD_APP_ID.
# discord_app_id = "0000000000000000000"

[cache]
limit_bytes = 8589934592   # 8 GiB LRU offline cache
prefetch_next = true

[browser]
# Optional explicit profile if auto-detection picks another browser:
# profile = "chromium:/path/to/profile"

[providers.ytmusic]
enabled = true
fast_resolve = true        # Direct InnerTube player resolve with automatic yt-dlp fallback
# browser_profile = "firefox:/path/to/profile"

[providers.soundcloud]
enabled = true
# browser_profile = "firefox:/path/to/profile"
# client_id = "..."

[equalizer]
enabled = false
preset = "Flat"
```

</details>

---

<sub>MIT License (<a href="LICENSE">LICENSE</a>) · Built with <a href="https://www.rust-lang.org">Rust</a>, <a href="https://ratatui.rs">Ratatui</a>, <a href="https://mpv.io">mpv</a>, <a href="https://github.com/yt-dlp/yt-dlp">yt-dlp</a>, and <a href="https://github.com/gudkovWay/quickshell">Quickshell</a> · Part of <a href="https://github.com/gudkovWay/.dotfiles">.dotfiles</a>.</sub>
