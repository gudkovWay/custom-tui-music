# tmus

Lightweight Rust music player daemon (`tmusd`) and terminal/CLI client (`tmus`) backed by `mpv`, YouTube Music (InnerTube), and SoundCloud (`api-v2`).

Designed as a native alternative to Electron wrappers:

- **Low memory footprint:** measured on the same machine playing the same track — `ytmdesktop` uses **11 processes / 1,329 MiB RSS**, while `tmusd` + `mpv` uses **2 processes / 52 MiB PSS**.
- **Multi-provider catalog by default:** YouTube Music and SoundCloud are queried in parallel with deterministic YTM-first ordering, mixed queues, unified `Liked Music` (`local:liked`), and local cross-provider playlists.
- **Direct browser session cookies:** reads existing Chromium / Firefox / Zen sessions automatically — no manual DevTools cookie copying.
- **Offline audio cache:** 8 GiB LRU cache on disk with next-track prefetch, pinning (`tmus cache pin`), playlist warming, and zero-network replay for cached tracks.
- **Desktop shell native integration:** newline-delimited JSON event stream (`tmus events`), MPRIS2 (`org.mpris.MediaPlayer2.tmus`), StatusNotifierItem (SNI) tray icon, and Discord Rich Presence.

## Install & systemd Setup

Runtime dependencies: `mpv` and `yt-dlp`.

```sh
cargo install --path crates/tmus-tui
cargo install --path crates/tmus-daemon
install -Dm644 packaging/tmusd.service ~/.config/systemd/user/tmusd.service
systemctl --user daemon-reload
systemctl --user enable --now tmusd.service
```

Then launch the TUI with `tmus` or control playback from scripts/keybinds via `tmus <subcommand>`.

> **Daemon flags:** `tmusd --no-tray` disables the SNI tray icon; `tmusd --no-rpc` disables Discord Rich Presence.

## Desktop Shell Integration

### Quickshell (Primary)

In [`.dotfiles`](https://github.com/gudkovWay/.dotfiles), `tmus` integrates directly into Quickshell without polling:

- [`config/quickshell/services/Tmus.qml`](https://github.com/gudkovWay/.dotfiles/blob/main/config/quickshell/services/Tmus.qml) keeps a persistent `tmus events` NDJSON stream (`state_changed`, `position`, `track_changed`, `queue_changed`, `rating_changed`, `playlists_changed`) and exposes live state + one-shot `--json` queries.
- [`config/quickshell/modules/media/TmusView.qml`](https://github.com/gudkovWay/.dotfiles/blob/main/config/quickshell/modules/media/TmusView.qml) embeds queue, library, playlists, search, ratings, and provider filtering (`ALL` / `YTM` / `SC`) inside `MediaShade` and the bar `MediaPopout`.

### MPRIS2 & SNI Tray

Any Wayland or X11 shell / media controller works out of the box:

- **MPRIS2:** `org.mpris.MediaPlayer2.tmus` with coalesced `PropertiesChanged` signals.
- **SNI Tray:** `org.kde.StatusNotifierItem` with automatic re-registration when the desktop shell restarts.

### Legacy Noctalia Plugin

The Luau plugin for Noctalia (`plugin_api = 32`) remains available in [`packaging/noctalia/tmus`](packaging/noctalia/tmus).

## Wayland / Hyprland Media Keys

Wayland daemons do not register global hotkeys directly. Bind hardware media keys to `tmus` in your compositor so they always control music (even when a browser or messenger also exposes MPRIS):

```conf
bindl = , XF86AudioPlay, exec, ~/.cargo/bin/tmus toggle
bindl = , XF86AudioNext, exec, ~/.cargo/bin/tmus next
bindl = , XF86AudioPrev, exec, ~/.cargo/bin/tmus prev
bindl = , XF86AudioStop, exec, ~/.cargo/bin/tmus stop
```

Using the full `~/.cargo/bin/tmus` path avoids `PATH` issues when the compositor starts without interactive shell profiles; `bindl` keeps keys active on the lockscreen.

## TUI Keybindings

Run `tmus` with no arguments to open the terminal UI:

| Keys | Action |
|---|---|
| `q`, `Ctrl+C` | Quit TUI (daemon keeps playing) |
| `Tab` | Switch tabs |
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

## CLI Reference

Every subcommand executes one request against `tmusd` and exits immediately; most query commands accept `--json` for shell/UI scripts.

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
| `tmus library [--provider P] [--json]` | Aggregated library (`local:liked` + local & provider playlists) |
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

## Configuration

Optional config file at `~/.config/tmus/config.toml` (all fields have working defaults; unknown fields are rejected loudly):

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

Runtime state (`queue.json`, `state.json`) lives beside `config.toml` and should never be committed to dotfiles.

## Providers

- **YouTube Music (`tmus-ytmusic`):** InnerTube catalog (`search`, `browse`, `next`) authenticated via browser cookies + `SAPISIDHASH`. Stream resolution supports optional `fast_resolve` (direct InnerTube player request, `<1s`) with automatic fallback to a probed `yt-dlp` client chain (`web_embedded` → `web_music` → `mweb`, verified with `Range: bytes=0-0`).
- **SoundCloud (`tmus-soundcloud`):** `api-v2.soundcloud.com` for search, `/stream` home feed, likes, and playlists using browser `oauth_token` cookies (public search and playback work without login). Stream resolution uses `yt-dlp` pinned to progressive audio so offline cache files play cleanly without HLS manifests.

## Architecture

```
tmus (TUI & CLI) ────────┐
Quickshell (Tmus.qml) ───┼─→ tmusd (NDJSON Unix socket) ─→ mpv (JSON-IPC)
MPRIS2 / SNI Tray ───────┤        ├─→ Providers (YouTube Music, SoundCloud)
Discord RPC ─────────────┘        └─→ SQLite + LRU offline audio cache
```

Workspace crates:

| Crate | Responsibility |
|---|---|
| `tmus-core` | Domain models (`Track`, `TrackId`, `EqState`, `Config`), NDJSON control protocol, browser cookie extraction |
| `tmus-provider` | Provider traits (`Account`, `Catalog`, `Resolver`) |
| `tmus-ytmusic` | YouTube Music provider (InnerTube + `yt-dlp` fallback chain) |
| `tmus-soundcloud` | SoundCloud provider (`api-v2` + `yt-dlp`) |
| `tmus-player` | `mpv` JSON-IPC wrapper, queue, single-flight resolve gate |
| `tmus-daemon` | `tmusd`: Unix socket server, auto-refill watcher, persistence, MPRIS2, SNI tray, Discord RPC, offline cache |
| `tmus-tui` | `tmus`: Ratatui interface and one-shot CLI subcommands |

## Engineering Notes

- **Single-flight resolve & generation cancellation:** Rapid skipping cancels stale `yt-dlp` resolves via command generations and defers next-track prefetch by 500 ms; cached tracks bypass the resolve gate completely and remain isolated from background cache fillers.
- **Playlist tail auto-refill:** `play-playlist` persists the active playlist source in `queue.json` and transparently loads subsequent catalog pages as playback approaches the end of the queue.
- **Single-instance locking & orphan cleanup:** `tmusd` acquires an exclusive `<runtime>/tmus.lock` and cleanly shuts down `mpv` on exit, with scoped `orphan_sweep` protection that never touches isolated test instances.
- **Cache event throttling:** `Event::CacheProgress` is throttled to 2 Hz and SQLite runs with `synchronous=NORMAL` + rate-limited LRU `accessed_at` updates to prevent broadcast lag.
- **Playback resilience:** Failed tracks surface `last_error` in `tmus status` and auto-advance up to 3 consecutive failures before stopping to prevent draining an entire queue during outages.

## License

MIT — see [LICENSE](LICENSE).
