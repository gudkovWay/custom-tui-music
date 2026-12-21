#!/usr/bin/env python3
"""Generate cohesive self-hosted SVG brand assets for custom-tui-music (tmus).

Zero external dependencies (stdlib Python only). All colors are baked explicitly
(never `currentColor`, never `<script>`, never external URLs) so GitHub's <img>
renderer displays them identically on GitHub Dark (#0d1117) and Light (#ffffff).
"""
from __future__ import annotations

from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "assets"
HEADERS_DIR = ASSETS / "headers"
BADGES_DIR = ASSETS / "badges"

SANS = "-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif"
MONO = "'JetBrains Mono','Fira Code',ui-monospace,SFMono-Regular,Menlo,monospace"


def _eq_bars_svg(
    start_x: float,
    baseline_y: float,
    bar_w: float,
    gap: float,
    heights_seq: list[tuple[int, int, int, float, float]],
    fill_url: str,
) -> str:
    """Build SMIL-animated vertical equalizer bars anchored at baseline_y."""
    parts: list[str] = []
    for idx, (h_lo, h_mid, h_hi, dur, begin) in enumerate(heights_seq):
        x = start_x + idx * (bar_w + gap)
        y_lo = baseline_y - h_lo
        y_mid = baseline_y - h_mid
        y_hi = baseline_y - h_hi
        parts.append(
            f'      <rect x="{x:.1f}" y="{y_mid:.1f}" width="{bar_w:.1f}" height="{h_mid}" rx="{bar_w / 2:.1f}" fill="{fill_url}">'
            f'<animate attributeName="height" values="{h_lo};{h_hi};{h_mid};{h_lo}" dur="{dur:.2f}s" begin="{begin:.2f}s" repeatCount="indefinite"/>'
            f'<animate attributeName="y" values="{y_lo:.1f};{y_hi:.1f};{y_mid:.1f};{y_lo:.1f}" dur="{dur:.2f}s" begin="{begin:.2f}s" repeatCount="indefinite"/>'
            f"</rect>"
        )
    return "\n".join(parts)


def render_banner() -> str:
    eq_spec = [
        (14, 34, 52, 1.35, 0.00),
        (18, 48, 72, 1.15, 0.14),
        (12, 30, 58, 1.48, 0.28),
        (22, 56, 80, 1.05, 0.08),
        (16, 42, 66, 1.28, 0.36),
        (24, 62, 86, 1.18, 0.20),
        (14, 38, 62, 1.42, 0.44),
        (20, 52, 76, 1.12, 0.12),
        (16, 44, 68, 1.32, 0.30),
        (22, 58, 82, 1.08, 0.04),
        (14, 36, 56, 1.45, 0.38),
        (18, 46, 66, 1.22, 0.22),
        (12, 28, 48, 1.38, 0.10),
    ]
    eq_bars = _eq_bars_svg(472.0, 142.0, 6.0, 4.5, eq_spec, "url(#eq-grad)")

    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="960" height="184" viewBox="0 0 960 184" role="img" aria-label="custom-tui-music (tmus) — Lightweight Rust music daemon and TUI backed by mpv, YouTube Music, SoundCloud and Quickshell">
  <defs>
    <linearGradient id="bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#131620"/>
      <stop offset="58%" stop-color="#171a27"/>
      <stop offset="100%" stop-color="#1c1929"/>
    </linearGradient>
    <linearGradient id="wordmark-grad" x1="-320" y1="0" x2="0" y2="0" gradientUnits="userSpaceOnUse" spreadMethod="repeat">
      <stop offset="0%" stop-color="#f1f5f9"/>
      <stop offset="28%" stop-color="#f1f5f9"/>
      <stop offset="48%" stop-color="#fbc4a8"/>
      <stop offset="66%" stop-color="#d8ccfe"/>
      <stop offset="84%" stop-color="#f1f5f9"/>
      <stop offset="100%" stop-color="#f1f5f9"/>
      <animate attributeName="x1" from="-320" to="0" dur="6.2s" repeatCount="indefinite"/>
      <animate attributeName="x2" from="0" to="320" dur="6.2s" repeatCount="indefinite"/>
    </linearGradient>
    <linearGradient id="accent-line" x1="0%" y1="0%" x2="100%" y2="0%">
      <stop offset="0%" stop-color="#faa178"/>
      <stop offset="52%" stop-color="#c4b5fd"/>
      <stop offset="100%" stop-color="#89b4fa" stop-opacity="0.25"/>
    </linearGradient>
    <linearGradient id="banner-glint" x1="0%" y1="0%" x2="100%" y2="0%">
      <stop offset="0%" stop-color="#faa178" stop-opacity="0"/>
      <stop offset="35%" stop-color="#fde2d2" stop-opacity="0.88"/>
      <stop offset="55%" stop-color="#ffffff" stop-opacity="0.98"/>
      <stop offset="75%" stop-color="#c4b5fd" stop-opacity="0.85"/>
      <stop offset="100%" stop-color="#89b4fa" stop-opacity="0"/>
    </linearGradient>
    <linearGradient id="eq-grad" x1="0%" y1="0%" x2="0%" y2="100%">
      <stop offset="0%" stop-color="#faa178"/>
      <stop offset="52%" stop-color="#c4b5fd"/>
      <stop offset="100%" stop-color="#89b4fa" stop-opacity="0.55"/>
    </linearGradient>
    <linearGradient id="slash-peach" x1="0%" y1="0%" x2="0%" y2="100%">
      <stop offset="0%" stop-color="#faa178" stop-opacity="0.26"/>
      <stop offset="100%" stop-color="#faa178" stop-opacity="0.04"/>
    </linearGradient>
    <linearGradient id="slash-lilac" x1="0%" y1="0%" x2="0%" y2="100%">
      <stop offset="0%" stop-color="#c4b5fd" stop-opacity="0.20"/>
      <stop offset="100%" stop-color="#c4b5fd" stop-opacity="0.03"/>
    </linearGradient>
    <linearGradient id="slash-blue" x1="0%" y1="0%" x2="0%" y2="100%">
      <stop offset="0%" stop-color="#89b4fa" stop-opacity="0.16"/>
      <stop offset="100%" stop-color="#89b4fa" stop-opacity="0.02"/>
    </linearGradient>
    <linearGradient id="slash-edge-lilac" x1="0" y1="-184" x2="0" y2="0" gradientUnits="userSpaceOnUse" spreadMethod="repeat">
      <stop offset="0%" stop-color="#c4b5fd" stop-opacity="0.18"/>
      <stop offset="45%" stop-color="#c4b5fd" stop-opacity="0.24"/>
      <stop offset="58%" stop-color="#ede9fe" stop-opacity="0.72"/>
      <stop offset="72%" stop-color="#c4b5fd" stop-opacity="0.22"/>
      <stop offset="100%" stop-color="#c4b5fd" stop-opacity="0.18"/>
      <animate attributeName="y1" from="-184" to="0" dur="7s" repeatCount="indefinite"/>
      <animate attributeName="y2" from="0" to="184" dur="7s" repeatCount="indefinite"/>
    </linearGradient>
    <linearGradient id="slash-edge-peach" x1="0" y1="-184" x2="0" y2="0" gradientUnits="userSpaceOnUse" spreadMethod="repeat">
      <stop offset="0%" stop-color="#faa178" stop-opacity="0.28"/>
      <stop offset="42%" stop-color="#faa178" stop-opacity="0.34"/>
      <stop offset="56%" stop-color="#ffe4d6" stop-opacity="0.86"/>
      <stop offset="70%" stop-color="#faa178" stop-opacity="0.32"/>
      <stop offset="100%" stop-color="#faa178" stop-opacity="0.28"/>
      <animate attributeName="y1" from="-184" to="0" dur="7s" begin="1.8s" repeatCount="indefinite"/>
      <animate attributeName="y2" from="0" to="184" dur="7s" begin="1.8s" repeatCount="indefinite"/>
    </linearGradient>
    <clipPath id="card-clip">
      <rect x="0.5" y="0.5" width="959" height="183" rx="14"/>
    </clipPath>
    <clipPath id="banner-rule-clip">
      <rect x="42" y="154" width="372" height="2" rx="1"/>
    </clipPath>
  </defs>

  <g clip-path="url(#card-clip)">
    <rect x="0" y="0" width="960" height="184" fill="url(#bg)"/>
    <!-- Subtle geometric grid dots -->
    <g fill="#3a4158" fill-opacity="0.35">
      <circle cx="48" cy="34" r="1"/><circle cx="72" cy="34" r="1"/><circle cx="96" cy="34" r="1"/>
      <circle cx="48" cy="58" r="1"/><circle cx="72" cy="58" r="1"/><circle cx="96" cy="58" r="1"/>
    </g>
    <!-- Diagonal parallax slashes framed behind equalizer & right telemetry -->
    <polygon points="564,0 612,0 526,184 478,184" fill="url(#slash-blue)"/>
    <polygon points="622,0 680,0 594,184 536,184" fill="url(#slash-lilac)"/>
    <polygon points="690,0 744,0 658,184 604,184" fill="url(#slash-peach)"/>
    <line x1="622" y1="0" x2="536" y2="184" stroke="url(#slash-edge-lilac)" stroke-width="1.2"/>
    <line x1="690" y1="0" x2="604" y2="184" stroke="url(#slash-edge-peach)" stroke-width="1.4"/>
    <!-- Live animated audio-spectrum equalizer -->
    <g opacity="0.92">
      <rect x="468" y="146" width="141" height="1.5" rx="0.75" fill="#3a4158" fill-opacity="0.7"/>
{eq_bars}
    </g>
    <!-- Left accent rail -->
    <rect x="0" y="28" width="4" height="128" rx="2" fill="#faa178">
      <animate attributeName="opacity" values="0.72;1;0.72" dur="4.2s" repeatCount="indefinite"/>
    </rect>
    <!-- Top kicker -->
    <text x="42" y="48" fill="#faa178" font-family="{MONO}" font-size="11.5" font-weight="600" letter-spacing="2.2">WAYLAND MUSIC DAEMON  ·  52 MiB PSS</text>
    <!-- Main display wordmark + repo pill -->
    <text x="40" y="106" fill="url(#wordmark-grad)" font-family="{SANS}" font-size="50" font-weight="800" letter-spacing="-1.0"><tspan fill="#faa178">&gt;<animate attributeName="fill" values="#faa178;#ffd1b8;#f5c2e7;#faa178" dur="4.2s" repeatCount="indefinite"/><animate attributeName="fill-opacity" values="0.78;1;0.78" dur="4.2s" repeatCount="indefinite"/></tspan>tmus</text>
    <rect x="206" y="75" width="146" height="24" rx="6" fill="#1d2233" stroke="#353d56"/>
    <text x="279" y="91" fill="#c4b5fd" font-family="{MONO}" font-size="11" font-weight="600" text-anchor="middle">custom-tui-music</text>
    <!-- Subtitle -->
    <text x="42" y="138" fill="#9ca3b8" font-family="{SANS}" font-size="14" font-weight="500">YouTube Music  ·  SoundCloud  ·  8 GiB Offline Cache</text>
    <!-- Accent hairline with luminous sweep -->
    <rect x="42" y="154" width="372" height="2" rx="1" fill="url(#accent-line)"/>
    <g clip-path="url(#banner-rule-clip)">
      <rect x="-90" y="154" width="128" height="2" rx="1" fill="url(#banner-glint)">
        <animate attributeName="x" values="-90;430;430" keyTimes="0;0.66;1" calcMode="spline" keySplines="0.4 0 0.2 1;0 0 1 1" dur="5.6s" repeatCount="indefinite"/>
      </rect>
    </g>
    <!-- Right telemetry specs on clean dark surface -->
    <g font-family="{MONO}" font-size="11.5" font-weight="600" text-anchor="end">
      <text x="922" y="54" fill="#f1f5f9">RUST <tspan fill="#9ca3b8" font-weight="400">DAEMON + TUI</tspan></text>
      <text x="922" y="96" fill="#f1f5f9">MPV + YT-DLP <tspan fill="#9ca3b8" font-weight="400">+ INNERTUBE</tspan></text>
      <text x="922" y="138" fill="#f1f5f9">QUICKSHELL <tspan fill="#9ca3b8" font-weight="400">· MPRIS2</tspan></text>
    </g>
  </g>
  <rect x="0.5" y="0.5" width="959" height="183" rx="14" fill="none" stroke="#2d3347"/>
</svg>
"""


HEADERS = [
    ("showcase.svg", "01", "SHOWCASE", "RATATUI TUI · QUICKSHELL TMUSVIEW · 52 MiB PSS", "#faa178", "#f5c2e7"),
    ("features.svg", "02", "FEATURES", "MULTI-PROVIDER · OFFLINE CACHE · 10-BAND ISO EQ", "#c4b5fd", "#89b4fa"),
    ("architecture.svg", "03", "ARCHITECTURE", "TMUSD NDJSON · MPV IPC · WORKSPACE CRATES", "#89b4fa", "#94e2d5"),
    ("quickshell.svg", "04", "QUICKSHELL", "NDJSON STREAM · MPRIS2 · SNI TRAY · MEDIA KEYS", "#94e2d5", "#c4b5fd"),
    ("install.svg", "05", "INSTALL", "CARGO WORKSPACE · SYSTEMD USER UNIT · CONFIG", "#f5c2e7", "#faa178"),
]


def render_header(index: str, title: str, subtitle: str, accent: str, accent2: str) -> str:
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="880" height="46" viewBox="0 0 880 46" role="img" aria-label="{escape(title)} — {escape(subtitle)}">
  <defs>
    <linearGradient id="title-{index}" x1="-220" y1="0" x2="0" y2="0" gradientUnits="userSpaceOnUse" spreadMethod="repeat">
      <stop offset="0%" stop-color="#f1f5f9"/>
      <stop offset="28%" stop-color="{accent}"/>
      <stop offset="48%" stop-color="{accent2}"/>
      <stop offset="72%" stop-color="#f1f5f9"/>
      <stop offset="100%" stop-color="#f1f5f9"/>
      <animate attributeName="x1" from="-220" to="0" dur="6s" repeatCount="indefinite"/>
      <animate attributeName="x2" from="0" to="220" dur="6s" repeatCount="indefinite"/>
    </linearGradient>
    <linearGradient id="rule-{index}" x1="0%" y1="0%" x2="100%" y2="0%">
      <stop offset="0%" stop-color="{accent}" stop-opacity="0.78"/>
      <stop offset="60%" stop-color="{accent2}" stop-opacity="0.32"/>
      <stop offset="100%" stop-color="#2d3347" stop-opacity="0.18"/>
    </linearGradient>
    <linearGradient id="glint-{index}" x1="0%" y1="0%" x2="100%" y2="0%">
      <stop offset="0%" stop-color="{accent}" stop-opacity="0"/>
      <stop offset="35%" stop-color="{accent}" stop-opacity="0.9"/>
      <stop offset="55%" stop-color="#ffffff" stop-opacity="0.98"/>
      <stop offset="75%" stop-color="{accent2}" stop-opacity="0.85"/>
      <stop offset="100%" stop-color="{accent2}" stop-opacity="0"/>
    </linearGradient>
    <clipPath id="rule-clip-{index}">
      <rect x="60" y="36" width="240" height="1.5" rx="0.75"/>
    </clipPath>
  </defs>
  <rect x="0.5" y="0.5" width="879" height="45" rx="10" fill="#141722" stroke="#2a3044"/>
  <rect x="1" y="9" width="3.5" height="28" rx="1.75" fill="{accent}">
    <animate attributeName="opacity" values="0.65;1;0.65" dur="4s" repeatCount="indefinite"/>
  </rect>
  <rect x="16" y="11" width="32" height="24" rx="6" fill="#1d2233" stroke="{accent}" stroke-opacity="0.55">
    <animate attributeName="stroke-opacity" values="0.38;0.88;0.38" dur="4s" repeatCount="indefinite"/>
  </rect>
  <text x="32" y="27" fill="{accent}" font-family="{MONO}" font-size="11.5" font-weight="700" text-anchor="middle">{escape(index)}<animate attributeName="fill-opacity" values="0.78;1;0.78" dur="4s" repeatCount="indefinite"/></text>
  <text x="60" y="28.5" fill="url(#title-{index})" font-family="{SANS}" font-size="15.5" font-weight="700" letter-spacing="2.2">{escape(title)}</text>
  <text x="860" y="27" fill="#8b94ab" font-family="{MONO}" font-size="10.5" font-weight="500" letter-spacing="1.1" text-anchor="end">{escape(subtitle)}</text>
  <rect x="60" y="36" width="240" height="1.5" rx="0.75" fill="url(#rule-{index})"/>
  <g clip-path="url(#rule-clip-{index})">
    <rect x="-32" y="36" width="88" height="1.5" rx="0.75" fill="url(#glint-{index})">
      <animate attributeName="x" values="-32;316;316" keyTimes="0;0.64;1" calcMode="spline" keySplines="0.4 0 0.2 1;0 0 1 1" dur="4.8s" repeatCount="indefinite"/>
    </rect>
  </g>
</svg>
"""


BADGES = [
    (
        "rust.svg",
        "Rust",
        "#faa178",
        '<circle cx="12" cy="12" r="4.5" stroke-width="1.8"/>'
        '<path d="M12 3.2v2.4M12 18.4v2.4M3.2 12h2.4M18.4 12h2.4M5.8 5.8l1.7 1.7M16.5 16.5l1.7 1.7M18.2 5.8l-1.7 1.7M7.5 16.5l-1.7 1.7" stroke-width="1.8" stroke-linecap="round"/>',
    ),
    (
        "mpv.svg",
        "mpv",
        "#c4b5fd",
        '<circle cx="12" cy="12" r="8.5" stroke-width="1.75"/>'
        '<polygon points="10,8.2 16.5,12 10,15.8" stroke-width="1.75" stroke-linejoin="round"/>',
    ),
    (
        "ytdlp.svg",
        "yt-dlp",
        "#f38ba8",
        '<path d="M12 4.5v10.5m0 0-4-4m4 4 4-4M4.5 18.5h15" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"/>',
    ),
    (
        "quickshell.svg",
        "Quickshell",
        "#89b4fa",
        '<rect x="3" y="4.5" width="18" height="15" rx="2.5" stroke-width="1.75"/>'
        '<path d="M3.5 9h17" stroke-width="1.6"/>',
    ),
    (
        "mpris.svg",
        "MPRIS2",
        "#94e2d5",
        '<circle cx="12" cy="12" r="2.2" stroke-width="1.8"/>'
        '<path d="M7.6 7.6a6.2 6.2 0 0 0 0 8.8M16.4 7.6a6.2 6.2 0 0 1 0 8.8M4.6 4.8a10.2 10.2 0 0 0 0 14.4M19.4 4.8a10.2 10.2 0 0 1 0 14.4" stroke-width="1.65" stroke-linecap="round"/>',
    ),
    (
        "systemd.svg",
        "systemd",
        "#a6e3a1",
        '<path d="M7 5.5H4.5v13H7M17 5.5h2.5v13H17" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"/>'
        '<circle cx="10.2" cy="12" r="2.2" stroke-width="1.75"/>'
        '<polygon points="14,9.6 16.6,12 14,14.4" stroke-width="1.6" stroke-linejoin="round"/>',
    ),
    (
        "dotfiles.svg",
        ".dotfiles",
        "#f5c2e7",
        '<rect x="3" y="4.5" width="18" height="15" rx="2.5" stroke-width="1.75"/>'
        '<path d="m7.5 10 3 2.5-3 2.5M12.5 15h4" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>',
    ),
]


def render_badge(label: str, color: str, paths: str) -> str:
    width = max(72, int(round(len(label) * 7.2 + 40)))
    scale = 15.0 / 24.0
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="28" viewBox="0 0 {width} 28" '
        f'role="img" aria-label="{escape(label)}">'
        f'<rect x=".5" y=".5" width="{width - 1}" height="27" rx="7.5" fill="#1c1f29" stroke="#32374a"/>'
        f'<g transform="translate(8.5 6.5) scale({scale:.6f})" fill="none" stroke="{color}">{paths}</g>'
        f'<text x="29.5" y="18.2" fill="#e6edf3" font-family="{SANS}" font-size="11.5" font-weight="600">{escape(label)}</text>'
        f"</svg>\n"
    )


def render_tui_preview() -> str:
    # Live 18-bar spectrum inside the Quickshell TmusView companion card
    qs_eq_spec = [
        (6, 14, 24, 1.30, 0.00),
        (10, 22, 34, 1.12, 0.10),
        (8, 18, 28, 1.40, 0.22),
        (12, 26, 38, 1.04, 0.06),
        (10, 24, 36, 1.24, 0.30),
        (14, 30, 40, 1.15, 0.16),
        (8, 20, 32, 1.36, 0.36),
        (12, 28, 38, 1.08, 0.08),
        (10, 22, 34, 1.26, 0.24),
        (14, 28, 40, 1.14, 0.12),
        (8, 18, 30, 1.38, 0.32),
        (12, 24, 36, 1.18, 0.20),
        (10, 20, 30, 1.28, 0.04),
        (8, 16, 26, 1.34, 0.28),
        (10, 22, 32, 1.16, 0.14),
        (6, 14, 22, 1.42, 0.26),
    ]
    qs_eq_bars = _eq_bars_svg(634.0, 208.0, 9.0, 8.6, qs_eq_spec, "url(#qs-eq-grad)")

    # Mini 3-bar playing indicator in the TUI right pane
    mini_eq = _eq_bars_svg(
        552.0,
        100.0,
        3.0,
        2.5,
        [(4, 8, 12, 0.95, 0.0), (6, 11, 13, 0.80, 0.18), (4, 9, 11, 1.05, 0.34)],
        "#faa178",
    )

    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="960" height="404" viewBox="0 0 960 404" role="img" aria-label="tmus Ratatui terminal UI alongside Quickshell TmusView native companion panel">
  <defs>
    <linearGradient id="stage-bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#10131c"/>
      <stop offset="55%" stop-color="#141824"/>
      <stop offset="100%" stop-color="#191626"/>
    </linearGradient>
    <linearGradient id="cover-grad" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#2b1e3f"/>
      <stop offset="52%" stop-color="#6b3058"/>
      <stop offset="100%" stop-color="#faa178"/>
    </linearGradient>
    <linearGradient id="qs-eq-grad" x1="0%" y1="0%" x2="0%" y2="100%">
      <stop offset="0%" stop-color="#faa178"/>
      <stop offset="55%" stop-color="#c4b5fd"/>
      <stop offset="100%" stop-color="#89b4fa" stop-opacity="0.65"/>
    </linearGradient>
    <linearGradient id="prog-grad" x1="0%" y1="0%" x2="100%" y2="0%">
      <stop offset="0%" stop-color="#faa178"/>
      <stop offset="55%" stop-color="#c4b5fd"/>
      <stop offset="100%" stop-color="#94e2d5"/>
    </linearGradient>
    <linearGradient id="eq-curve-fill" x1="0%" y1="0%" x2="0%" y2="100%">
      <stop offset="0%" stop-color="#94e2d5" stop-opacity="0.32"/>
      <stop offset="100%" stop-color="#94e2d5" stop-opacity="0.02"/>
    </linearGradient>
    <clipPath id="stage-clip">
      <rect x="0.5" y="0.5" width="959" height="403" rx="14"/>
    </clipPath>
    <clipPath id="cover-clip">
      <rect x="634" y="68" width="66" height="66" rx="10"/>
    </clipPath>
  </defs>

  <g clip-path="url(#stage-clip)">
    <rect x="0" y="0" width="960" height="404" fill="url(#stage-bg)"/>
    <!-- Subtle ambient corner glow -->
    <circle cx="150" cy="40" r="180" fill="#faa178" fill-opacity="0.045"/>
    <circle cx="820" cy="340" r="200" fill="#c4b5fd" fill-opacity="0.055"/>

    <!-- ==================== LEFT: RATATUI TERMINAL WINDOW ==================== -->
    <rect x="20" y="20" width="576" height="364" rx="11" fill="#0d1018" stroke="#2d344a"/>
    <!-- Terminal Header Bar -->
    <path d="M20.5 31a10.5 10.5 0 0 1 10.5-10.5h554a10.5 10.5 0 0 1 10.5 10.5v17.5h-575V31Z" fill="#171b28"/>
    <line x1="20" y1="48.5" x2="596" y2="48.5" stroke="#282f44"/>
    <circle cx="38" cy="34.5" r="4" fill="#faa178"/>
    <circle cx="52" cy="34.5" r="4" fill="#c4b5fd"/>
    <circle cx="66" cy="34.5" r="4" fill="#94e2d5"/>
    <text x="84" y="38.5" fill="#e2e8f0" font-family="{MONO}" font-size="11.5" font-weight="700">tmus</text>
    <text x="122" y="38.5" fill="#7c859e" font-family="{MONO}" font-size="10.5">ratatui · tmusd unix socket</text>
    <rect x="488" y="25" width="96" height="19" rx="5" fill="#1b2628" stroke="#2f524a"/>
    <text x="536" y="38" fill="#a6e3a1" font-family="{MONO}" font-size="10" font-weight="700" text-anchor="middle">52 MiB PSS</text>

    <!-- Left Column: Library Panel (45%) -->
    <rect x="32" y="60" width="234" height="258" rx="4" fill="#10141f" stroke="#363f59"/>
    <rect x="42" y="53" width="186" height="14" fill="#10141f"/>
    <text x="46" y="63.5" fill="#9ca3b8" font-family="{MONO}" font-size="10" font-weight="600">Library [Tab] [c] · src: all</text>

    <!-- Selected playlist row (Liked Music) -->
    <rect x="36" y="74" width="226" height="24" rx="3" fill="#252c40"/>
    <rect x="36" y="74" width="3" height="24" rx="1.5" fill="#faa178"/>
    <text x="45" y="90" fill="#f8fafc" font-family="{MONO}" font-size="11" font-weight="700"><tspan fill="#f38ba8">&#9829;</tspan><tspan x="62">Liked Music</tspan><tspan dx="6" fill="#9ca3b8" font-weight="400">(148)</tspan></text>

    <g font-family="{MONO}" font-size="11" fill="#cdd6f4">
      <text x="46" y="116"><tspan fill="#c4b5fd">&#9679;</tspan><tspan x="62">Late Night Synth</tspan><tspan dx="6" fill="#6c748c">(34)</tspan></text>
      <text x="46" y="140"><tspan fill="#c4b5fd">&#9679;</tspan><tspan x="62">Deep Focus &amp; Code</tspan><tspan dx="6" fill="#6c748c">(62)</tspan></text>
      <text x="46" y="164"><tspan fill="#f38ba8">&#9834;</tspan><tspan x="62">Synthwave Classics</tspan><tspan dx="6" fill="#6c748c">(40)</tspan></text>
      <text x="46" y="188"><tspan fill="#f38ba8">&#9834;</tspan><tspan x="62">Ambient Works</tspan><tspan dx="6" fill="#6c748c">(28)</tspan></text>
      <text x="46" y="212"><tspan fill="#faa178">&#9729;</tspan><tspan x="62">Electronic Cuts</tspan><tspan dx="6" fill="#6c748c">(51)</tspan></text>
      <text x="46" y="236"><tspan fill="#faa178">&#9729;</tspan><tspan x="62">Analog Tape Mix</tspan><tspan dx="6" fill="#6c748c">(19)</tspan></text>
      <text x="46" y="260"><tspan fill="#f38ba8">&#9834;</tspan><tspan x="62">Chillhop Radio</tspan><tspan dx="6" fill="#6c748c">(85)</tspan></text>
    </g>
    <!-- Footer hint inside left panel -->
    <line x1="38" y1="288" x2="260" y2="288" stroke="#22283a"/>
    <text x="44" y="306" fill="#747e99" font-family="{MONO}" font-size="9.5">l open · / search · c source</text>

    <!-- Right Column: Playlist Tracks Panel (55%, focused border) -->
    <rect x="274" y="60" width="310" height="258" rx="4" fill="#10141f" stroke="#faa178" stroke-opacity="0.72"/>
    <rect x="284" y="53" width="186" height="14" fill="#10141f"/>
    <text x="288" y="63.5" fill="#faa178" font-family="{MONO}" font-size="10" font-weight="700">Playlist: Liked Music [h D]</text>

    <!-- Currently playing track highlight row -->
    <rect x="278" y="74" width="302" height="30" rx="3" fill="#231f2c" stroke="#faa178" stroke-opacity="0.35"/>
    <text x="286" y="93" fill="#fde2b8" font-family="{MONO}" font-size="11" font-weight="700"><tspan fill="#f38ba8">&#9829;</tspan><tspan x="301">&#9654;</tspan><tspan x="313" fill="#f38ba8">&#9834;</tspan><tspan x="328">Home — Resonance</tspan></text>
    <g>
{mini_eq}
    </g>

    <g font-family="{MONO}" font-size="10.8" fill="#cdd6f4">
      <text x="286" y="124"><tspan fill="#f38ba8">&#9829;</tspan><tspan x="313" fill="#f38ba8">&#9834;</tspan><tspan x="328">Tycho — Awake</tspan></text>
      <text x="286" y="148"><tspan x="313" fill="#faa178">&#9729;</tspan><tspan x="328">Boards of Canada — Olson</tspan></text>
      <text x="286" y="172"><tspan fill="#f38ba8">&#9829;</tspan><tspan x="313" fill="#f38ba8">&#9834;</tspan><tspan x="328">Com Truise — Brokendate</tspan></text>
      <text x="286" y="196"><tspan x="313" fill="#faa178">&#9729;</tspan><tspan x="328">Lorn — Acid Rain</tspan></text>
      <text x="286" y="220"><tspan fill="#f38ba8">&#9829;</tspan><tspan x="313" fill="#f38ba8">&#9834;</tspan><tspan x="328">Rival Consoles — Odyssey</tspan></text>
      <text x="286" y="244"><tspan x="313" fill="#f38ba8">&#9834;</tspan><tspan x="328">Floating Points — Silhouettes</tspan></text>
      <text x="286" y="268"><tspan x="313" fill="#faa178">&#9729;</tspan><tspan x="328">Bonobo — Kiara</tspan></text>
    </g>
    <!-- Cache / provider legend -->
    <line x1="280" y1="288" x2="578" y2="288" stroke="#22283a"/>
    <text x="286" y="306" fill="#747e99" font-family="{MONO}" font-size="9.5"><tspan fill="#f38ba8">&#9834;</tspan><tspan dx="4">YTMusic</tspan><tspan dx="10" fill="#faa178">&#9729;</tspan><tspan dx="4">SoundCloud</tspan><tspan dx="10">·</tspan><tspan dx="8">auto-refill on</tspan></text>

    <!-- Bottom Status & Progress Bar (Ratatui 3-row box) -->
    <rect x="32" y="326" width="552" height="46" rx="4" fill="#10141f" stroke="#363f59"/>
    <text x="42" y="344" fill="#e2e8f0" font-family="{MONO}" font-size="10.5" font-weight="600"><tspan fill="#faa178">&#9654;</tspan><tspan dx="6">Resonance · Home</tspan><tspan dx="12" fill="#9ca3b8" font-weight="400">01:48 / 03:32</tspan><tspan dx="12" fill="#9ca3b8" font-weight="400">vol:65</tspan><tspan dx="10" fill="#9ca3b8" font-weight="400">repq</tspan><tspan dx="10" fill="#a6e3a1">[cached]</tspan></text>
    <!-- Live animated progress bar -->
    <rect x="42" y="354" width="320" height="6" rx="3" fill="#1e2436"/>
    <rect x="42" y="354" width="166" height="6" rx="3" fill="url(#prog-grad)">
      <animate attributeName="width" values="110;295;110" dur="14s" repeatCount="indefinite"/>
    </rect>
    <text x="574" y="361" fill="#747e99" font-family="{MONO}" font-size="9.5" text-anchor="end">f/d rate · a add · q quit</text>

    <!-- ==================== RIGHT: QUICKSHELL TMUSVIEW CARD ==================== -->
    <rect x="614" y="20" width="326" height="364" rx="12" fill="#151926" stroke="#323a54"/>
    <!-- Quickshell header -->
    <text x="634" y="45" fill="#9ca3b8" font-family="{MONO}" font-size="10" font-weight="700" letter-spacing="1.4">QUICKSHELL · TMUSVIEW</text>
    <circle cx="868" cy="41.5" r="3.5" fill="#a6e3a1">
      <animate attributeName="opacity" values="0.45;1;0.45" dur="2.2s" repeatCount="indefinite"/>
    </circle>
    <text x="877" y="45" fill="#a6e3a1" font-family="{MONO}" font-size="9.5" font-weight="600">NDJSON</text>

    <!-- Album art vector + track metadata -->
    <g clip-path="url(#cover-clip)">
      <rect x="634" y="68" width="66" height="66" fill="url(#cover-grad)"/>
      <circle cx="667" cy="96" r="16" fill="#fde2b8" fill-opacity="0.88"/>
      <rect x="634" y="106" width="66" height="28" fill="#181226" fill-opacity="0.72"/>
      <line x1="634" y1="112" x2="700" y2="112" stroke="#faa178" stroke-opacity="0.55" stroke-width="1"/>
      <line x1="634" y1="119" x2="700" y2="119" stroke="#c4b5fd" stroke-opacity="0.45" stroke-width="1"/>
      <line x1="634" y1="126" x2="700" y2="126" stroke="#89b4fa" stroke-opacity="0.40" stroke-width="1"/>
    </g>
    <rect x="634" y="68" width="66" height="66" rx="10" fill="none" stroke="#454e6e" stroke-opacity="0.65"/>

    <text x="714" y="88" fill="#f8fafc" font-family="{SANS}" font-size="16" font-weight="700">Resonance</text>
    <text x="714" y="107" fill="#9ca3b8" font-family="{SANS}" font-size="12" font-weight="500">Home · Odyssey</text>
    <rect x="714" y="116" width="128" height="18" rx="5" fill="#1d2233" stroke="#343c54"/>
    <text x="723" y="128.5" fill="#f38ba8" font-family="{MONO}" font-size="9.5" font-weight="600">&#9834;<tspan dx="5">YTM · LRU Cache</tspan></text>

    <!-- Live Spectrum Strip -->
    <rect x="630" y="152" width="294" height="62" rx="8" fill="#10141f" stroke="#252c40"/>
    <g>
{qs_eq_bars}
    </g>

    <!-- Transport Controls + Scrubber -->
    <rect x="634" y="226" width="286" height="4" rx="2" fill="#23293d"/>
    <rect x="634" y="226" width="148" height="4" rx="2" fill="url(#prog-grad)">
      <animate attributeName="width" values="92;260;92" dur="14s" repeatCount="indefinite"/>
    </rect>
    <g transform="translate(634 240)">
      <!-- Provider filter chips -->
      <rect x="0" y="3" width="38" height="22" rx="6" fill="#2e2329" stroke="#faa178"/>
      <text x="19" y="17.5" fill="#faa178" font-family="{MONO}" font-size="9.5" font-weight="700" text-anchor="middle">ALL</text>
      <rect x="44" y="3" width="38" height="22" rx="6" fill="#1b2030" stroke="#2f364d"/>
      <text x="63" y="17.5" fill="#8b94ab" font-family="{MONO}" font-size="9.5" font-weight="600" text-anchor="middle">YTM</text>
      <rect x="88" y="3" width="34" height="22" rx="6" fill="#1b2030" stroke="#2f364d"/>
      <text x="105" y="17.5" fill="#8b94ab" font-family="{MONO}" font-size="9.5" font-weight="600" text-anchor="middle">SC</text>
      <!-- Play / Pause / Next vector buttons -->
      <g fill="none" stroke="#9ca3b8" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
        <path d="M168 8v12M180 8l-9 6 9 6V8Z"/>
        <path d="M250 8v12M238 8l9 6-9 6V8Z"/>
      </g>
      <circle cx="209" cy="14" r="14" fill="#faa178"/>
      <rect x="204.5" y="9" width="3" height="10" rx="1" fill="#141722"/>
      <rect x="210.5" y="9" width="3" height="10" rx="1" fill="#141722"/>
      <!-- Heart -->
      <path d="M274 10.5c-1.8-2.2-5.4-1.6-6.2 1.1-.8 2.6 1.6 5.2 6.2 8.2 4.6-3 7-5.6 6.2-8.2-.8-2.7-4.4-3.3-6.2-1.1Z" fill="#f38ba8"/>
    </g>

    <!-- 10-Band ISO Equalizer mini curve -->
    <rect x="630" y="280" width="294" height="58" rx="8" fill="#10141f" stroke="#252c40"/>
    <text x="642" y="296" fill="#94e2d5" font-family="{MONO}" font-size="9.5" font-weight="700">10-BAND ISO EQ</text>
    <text x="912" y="296" fill="#7c859e" font-family="{MONO}" font-size="9.5" text-anchor="end">32 Hz – 16 kHz · Warm</text>
    <path d="M642 326 L642 313 L672 309 L702 315 L732 318 L762 316 L792 314 L822 311 L852 308 L882 310 L912 314 L912 326 Z" fill="url(#eq-curve-fill)"/>
    <polyline points="642,313 672,309 702,315 732,318 762,316 792,314 822,311 852,308 882,310 912,314" fill="none" stroke="#94e2d5" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>
    <g fill="#94e2d5">
      <circle cx="642" cy="313" r="2.2"/><circle cx="672" cy="309" r="2.2"/><circle cx="702" cy="315" r="2.2"/>
      <circle cx="732" cy="318" r="2.2"/><circle cx="762" cy="316" r="2.2"/><circle cx="792" cy="314" r="2.2"/>
      <circle cx="822" cy="311" r="2.2"/><circle cx="852" cy="308" r="2.2"/><circle cx="882" cy="310" r="2.2"/>
      <circle cx="912" cy="314" r="2.2"/>
    </g>

    <!-- Bottom footprint badge -->
    <rect x="630" y="348" width="294" height="24" rx="6" fill="#182028" stroke="#293d3b"/>
    <text x="642" y="364" fill="#a6e3a1" font-family="{MONO}" font-size="10" font-weight="700">2 procs · 52 MiB PSS</text>
    <text x="912" y="364" fill="#7c859e" font-family="{MONO}" font-size="9.5" text-anchor="end">vs 1,329 MiB Electron</text>
  </g>
  <rect x="0.5" y="0.5" width="959" height="403" rx="14" fill="none" stroke="#2d3347"/>
</svg>
"""


def render_architecture() -> str:
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="960" height="268" viewBox="0 0 960 268" role="img" aria-label="tmus architecture diagram: Clients and desktop shells connected via NDJSON Unix socket to tmusd daemon, mpv JSON-IPC, YouTube Music, SoundCloud and SQLite LRU cache">
  <defs>
    <linearGradient id="arch-bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#121520"/>
      <stop offset="100%" stop-color="#191828"/>
    </linearGradient>
    <linearGradient id="hub-stroke" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="#faa178"/>
      <stop offset="50%" stop-color="#c4b5fd"/>
      <stop offset="100%" stop-color="#89b4fa"/>
    </linearGradient>
  </defs>

  <rect x="0.5" y="0.5" width="959" height="267" rx="14" fill="url(#arch-bg)" stroke="#2d3347"/>

  <!-- Column headers -->
  <text x="34" y="30" fill="#8b94ab" font-family="{MONO}" font-size="10" font-weight="700" letter-spacing="1.6">CLIENTS &amp; SHELLS</text>
  <text x="480" y="30" fill="#faa178" font-family="{MONO}" font-size="10" font-weight="700" letter-spacing="1.6" text-anchor="middle">DAEMON CORE</text>
  <text x="926" y="30" fill="#8b94ab" font-family="{MONO}" font-size="10" font-weight="700" letter-spacing="1.6" text-anchor="end">PLAYBACK · PROVIDERS · CACHE</text>

  <!-- Connection lines (Left -> Center) -->
  <g fill="none" stroke="#3b4462" stroke-width="1.6">
    <path d="M262 72 H306 Q318 72 318 84 V120 Q318 132 330 132 H346"/>
    <path d="M262 138 H346"/>
    <path d="M262 204 H306 Q318 204 318 192 V156 Q318 144 330 144 H346"/>
  </g>
  <!-- Connection lines (Center -> Right) -->
  <g fill="none" stroke="#3b4462" stroke-width="1.6">
    <path d="M614 114 H642 Q654 114 654 102 V68 Q654 58 666 58 H694"/>
    <path d="M614 130 H646 Q656 130 656 122 V118 Q656 112 666 112 H694"/>
    <path d="M614 146 H646 Q656 146 656 154 V160 Q656 166 666 166 H694"/>
    <path d="M614 162 H642 Q654 162 654 174 V210 Q654 220 666 220 H694"/>
  </g>

  <!-- Animated signal pulses along primary data paths -->
  <circle r="3" fill="#faa178">
    <animateMotion dur="2.8s" repeatCount="indefinite" path="M262 138 H346"/>
  </circle>
  <circle r="3" fill="#94e2d5">
    <animateMotion dur="3.2s" begin="0.4s" repeatCount="indefinite" path="M262 72 H306 Q318 72 318 84 V120 Q318 132 330 132 H346"/>
  </circle>
  <circle r="3" fill="#c4b5fd">
    <animateMotion dur="2.6s" begin="0.2s" repeatCount="indefinite" path="M614 114 H642 Q654 114 654 102 V68 Q654 58 666 58 H694"/>
  </circle>
  <circle r="3" fill="#a6e3a1">
    <animateMotion dur="3.4s" begin="0.9s" repeatCount="indefinite" path="M614 162 H642 Q654 162 654 174 V210 Q654 220 666 220 H694"/>
  </circle>

  <!-- LEFT NODES -->
  <g>
    <rect x="34" y="48" width="228" height="48" rx="9" fill="#181c2b" stroke="#313954"/>
    <rect x="34" y="57" width="3.5" height="30" rx="1.75" fill="#faa178"/>
    <text x="50" y="69" fill="#f1f5f9" font-family="{SANS}" font-size="13" font-weight="700">tmus (TUI &amp; CLI)</text>
    <text x="50" y="85" fill="#8b94ab" font-family="{MONO}" font-size="10">Ratatui · one-shot --json</text>

    <rect x="34" y="114" width="228" height="48" rx="9" fill="#181c2b" stroke="#313954"/>
    <rect x="34" y="123" width="3.5" height="30" rx="1.75" fill="#89b4fa"/>
    <text x="50" y="135" fill="#f1f5f9" font-family="{SANS}" font-size="13" font-weight="700">Quickshell (Tmus.qml)</text>
    <text x="50" y="151" fill="#8b94ab" font-family="{MONO}" font-size="10">tmus events NDJSON stream</text>

    <rect x="34" y="180" width="228" height="48" rx="9" fill="#181c2b" stroke="#313954"/>
    <rect x="34" y="189" width="3.5" height="30" rx="1.75" fill="#94e2d5"/>
    <text x="50" y="201" fill="#f1f5f9" font-family="{SANS}" font-size="13" font-weight="700">MPRIS2 · SNI · Discord</text>
    <text x="50" y="217" fill="#8b94ab" font-family="{MONO}" font-size="10">DBus media · tray · Rich Presence</text>
  </g>

  <!-- CENTER HUB: tmusd -->
  <g>
    <rect x="346" y="54" width="268" height="170" rx="12" fill="#171b2b" stroke="url(#hub-stroke)" stroke-width="1.5"/>
    <text x="480" y="80" fill="#f8fafc" font-family="{MONO}" font-size="15" font-weight="800" text-anchor="middle">tmusd</text>
    <text x="480" y="97" fill="#faa178" font-family="{MONO}" font-size="10" font-weight="600" text-anchor="middle">NDJSON UNIX SOCKET · SYSTEMD</text>
    <line x1="366" y1="108" x2="594" y2="108" stroke="#2d354d"/>
    <g font-family="{MONO}" font-size="10.2" fill="#cbd5e1">
      <text x="366" y="129"><tspan fill="#c4b5fd">&#9656;</tspan> Single-flight resolve gate</text>
      <text x="366" y="149"><tspan fill="#94e2d5">&#9656;</tspan> Queue + playlist tail refill</text>
      <text x="366" y="169"><tspan fill="#faa178">&#9656;</tspan> Browser cookie auto-extract</text>
      <text x="366" y="189"><tspan fill="#a6e3a1">&#9656;</tspan> 10-band ISO EQ + lock guard</text>
    </g>
    <rect x="412" y="200" width="136" height="16" rx="4" fill="#1d282c" stroke="#2f524a"/>
    <text x="480" y="211.5" fill="#a6e3a1" font-family="{MONO}" font-size="9" font-weight="700" text-anchor="middle">52 MiB PSS TOTAL</text>
  </g>

  <!-- RIGHT NODES -->
  <g>
    <rect x="694" y="38" width="232" height="40" rx="8" fill="#181c2b" stroke="#313954"/>
    <rect x="922.5" y="45" width="3.5" height="26" rx="1.75" fill="#c4b5fd"/>
    <text x="708" y="56" fill="#f1f5f9" font-family="{SANS}" font-size="12.5" font-weight="700">mpv (JSON-IPC)</text>
    <text x="708" y="70" fill="#8b94ab" font-family="{MONO}" font-size="9.5">Audio engine · lavfi EQ</text>

    <rect x="694" y="92" width="232" height="40" rx="8" fill="#181c2b" stroke="#313954"/>
    <rect x="922.5" y="99" width="3.5" height="26" rx="1.75" fill="#f38ba8"/>
    <text x="708" y="110" fill="#f1f5f9" font-family="{SANS}" font-size="12.5" font-weight="700">YouTube Music</text>
    <text x="708" y="124" fill="#8b94ab" font-family="{MONO}" font-size="9.5">InnerTube + yt-dlp fallback</text>

    <rect x="694" y="146" width="232" height="40" rx="8" fill="#181c2b" stroke="#313954"/>
    <rect x="922.5" y="153" width="3.5" height="26" rx="1.75" fill="#faa178"/>
    <text x="708" y="164" fill="#f1f5f9" font-family="{SANS}" font-size="12.5" font-weight="700">SoundCloud</text>
    <text x="708" y="178" fill="#8b94ab" font-family="{MONO}" font-size="9.5">api-v2 + progressive audio</text>

    <rect x="694" y="200" width="232" height="40" rx="8" fill="#181c2b" stroke="#313954"/>
    <rect x="922.5" y="207" width="3.5" height="26" rx="1.75" fill="#a6e3a1"/>
    <text x="708" y="218" fill="#f1f5f9" font-family="{SANS}" font-size="12.5" font-weight="700">SQLite + 8 GiB LRU</text>
    <text x="708" y="232" fill="#8b94ab" font-family="{MONO}" font-size="9.5">Offline cache · next prefetch</text>
  </g>
</svg>
"""


def main() -> None:
    HEADERS_DIR.mkdir(parents=True, exist_ok=True)
    BADGES_DIR.mkdir(parents=True, exist_ok=True)
    (ASSETS / "banner.svg").write_text(render_banner(), encoding="utf-8")
    (ASSETS / "tui-preview.svg").write_text(render_tui_preview(), encoding="utf-8")
    (ASSETS / "architecture.svg").write_text(render_architecture(), encoding="utf-8")
    for fname, idx, title, sub, accent, accent2 in HEADERS:
        (HEADERS_DIR / fname).write_text(render_header(idx, title, sub, accent, accent2), encoding="utf-8")
    for fname, label, color, paths in BADGES:
        (BADGES_DIR / fname).write_text(render_badge(label, color, paths), encoding="utf-8")
    print(
        f"Generated banner.svg, tui-preview.svg, architecture.svg, "
        f"{len(HEADERS)} section headers, and {len(BADGES)} stack badges."
    )


if __name__ == "__main__":
    main()
