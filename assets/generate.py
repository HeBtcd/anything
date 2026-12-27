#!/usr/bin/env python3
"""Generate pure-SVG logo, hero banners, and social previews for anything.

Pure Python 3 standard library; no external runtime dependencies.
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

OUT_DIR = Path(__file__).resolve().parent
FONT = "-apple-system, BlinkMacSystemFont, 'Segoe UI', 'Liberation Sans', Helvetica, Arial, sans-serif"

# Pre-measured rendered glyph widths for centering icon + gap + wordmark without a browser.
HERO_WORDMARK_WIDTH = 329.46
OG_WORDMARK_WIDTH = 458.39

# Exact Apple continuous squircle path (256x256 G2 superellipse).
TILE_D = (
    "M85.605,0L170.395,0C195.044,0 207.369,0 220.636,4.195C235.122,9.467 246.533,20.878 251.805,35.364"
    "C256,48.631 256,60.956 256,85.605L256,170.395C256,195.044 256,207.369 251.805,220.636"
    "C246.533,235.122 235.122,246.533 220.636,251.805C207.369,256 195.044,256 170.395,256"
    "L85.605,256C60.956,256 48.631,256 35.364,251.805C20.878,246.533 9.467,235.122 4.195,220.636"
    "C0,207.369 0,195.044 0,170.395L0,85.605C0,60.956 0,48.631 4.195,35.364"
    "C9.467,20.878 20.878,9.467 35.364,4.195C48.631,0 60.956,0 85.605,0Z"
)


def icon_defs(prefix: str) -> str:
    return (
        f'    <linearGradient id="{prefix}bg" x1="0.15" y1="0" x2="0.85" y2="1">\n'
        '      <stop offset="0%" stop-color="#191E26"/>\n'
        '      <stop offset="100%" stop-color="#0D1015"/>\n'
        "    </linearGradient>\n"
        f'    <clipPath id="{prefix}tile"><path d="{TILE_D}"/></clipPath>\n'
    )


def icon_mark(prefix: str) -> str:
    arms = "\n".join(
        f'      <line x1="110" y1="80" x2="110" y2="140" stroke="#F5F5F7" '
        f'stroke-width="12.5" stroke-linecap="round" transform="rotate({deg} 110 110)"/>'
        for deg in (0, 60, 120)
    )
    return (
        f'    <path d="{TILE_D}" fill="url(#{prefix}bg)"/>\n'
        f'    <g clip-path="url(#{prefix}tile)">\n'
        '      <line x1="154" y1="154" x2="198" y2="198" stroke="#00B3F5" stroke-width="28" stroke-linecap="round"/>\n'
        '      <circle cx="110" cy="110" r="56" fill="none" stroke="#00B3F5" stroke-width="22"/>\n'
        f"{arms}\n"
        "    </g>\n"
        f'    <path d="{TILE_D}" fill="none" stroke="#2E3542" stroke-width="3.5" clip-path="url(#{prefix}tile)"/>'
    )


def build_logo() -> str:
    arms = "\n".join(
        f'    <line x1="110" y1="80" x2="110" y2="140" stroke="#F5F5F7" '
        f'stroke-width="12.5" stroke-linecap="round" transform="rotate({deg} 110 110)"/>'
        for deg in (0, 60, 120)
    )
    inner = (
        "  <defs>\n"
        '    <linearGradient id="bg" x1="0.15" y1="0" x2="0.85" y2="1">\n'
        '      <stop offset="0%" stop-color="#191E26"/>\n'
        '      <stop offset="100%" stop-color="#0D1015"/>\n'
        "    </linearGradient>\n"
        f'    <clipPath id="tile"><path d="{TILE_D}"/></clipPath>\n'
        "  </defs>\n"
        f'  <path d="{TILE_D}" fill="url(#bg)"/>\n'
        '  <g clip-path="url(#tile)">\n'
        '    <line x1="154" y1="154" x2="198" y2="198" stroke="#00B3F5" stroke-width="28" stroke-linecap="round"/>\n'
        '    <circle cx="110" cy="110" r="56" fill="none" stroke="#00B3F5" stroke-width="22"/>\n'
        f"{arms}\n"
        "  </g>\n"
        f'  <path d="{TILE_D}" fill="none" stroke="#2E3542" stroke-width="3.5" clip-path="url(#tile)"/>'
    )
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" '
        'width="256" height="256" fill="none" role="img" aria-label="anything">\n'
        f"{inner}\n"
        "</svg>\n"
    )


def build_lockup(
    w: int,
    h: int,
    theme: str,
    *,
    prefix: str,
    icon_sz: float,
    gap: float,
    font_size: int,
    letter_spacing: float,
    text_w: float,
) -> str:
    is_dark = theme == "dark"
    bg = "#0D1117" if is_dark else "#FFFFFF"
    fg = "#F0F3F6" if is_dark else "#111418"
    total_w = icon_sz + gap + text_w
    icon_x = (w - total_w) * 0.5
    icon_y = (h - icon_sz) * 0.5
    sc = icon_sz / 256.0
    text_x = icon_x + icon_sz + gap
    text_y = h // 2
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" '
        f'width="{w}" height="{h}" role="img" aria-label="anything">\n'
        "  <defs>\n"
        f"{icon_defs(prefix)}"
        "  </defs>\n"
        f'  <rect width="{w}" height="{h}" fill="{bg}"/>\n'
        f'  <g transform="translate({icon_x:.2f},{icon_y:.2f}) scale({sc:.6f})">\n'
        f"{icon_mark(prefix)}\n"
        "  </g>\n"
        f'  <text x="{text_x:.2f}" y="{text_y}" dominant-baseline="central" '
        f'font-family="{FONT}" font-size="{font_size}" font-weight="700" '
        f'letter-spacing="{letter_spacing}" fill="{fg}">anything</text>\n'
        "</svg>\n"
    )


def build_hero(theme: str) -> str:
    return build_lockup(
        880,
        336,
        theme,
        prefix=f'ay-{"d" if theme == "dark" else "l"}-',
        icon_sz=116.0,
        gap=30.0,
        font_size=86,
        letter_spacing=-3.6,
        text_w=HERO_WORDMARK_WIDTH,
    )


def build_og(theme: str) -> str:
    return build_lockup(
        1280,
        640,
        theme,
        prefix=f'ay-og-{"d" if theme == "dark" else "l"}-',
        icon_sz=176.0,
        gap=48.0,
        font_size=120,
        letter_spacing=-5.2,
        text_w=OG_WORDMARK_WIDTH,
    )


def render_all() -> dict[str, str]:
    return {
        "logo.svg": build_logo(),
        "hero-dark.svg": build_hero("dark"),
        "hero-light.svg": build_hero("light"),
        "og-dark.svg": build_og("dark"),
        "og-light.svg": build_og("light"),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify on-disk SVGs match generated output byte-for-byte.",
    )
    args = parser.parse_args(argv)

    assets = render_all()
    if args.check:
        ok = True
        for name, content in assets.items():
            path = OUT_DIR / name
            if not path.exists():
                print(f"MISSING {name}", file=sys.stderr)
                ok = False
            elif path.read_text(encoding="utf-8") != content:
                print(f"DIFF {name}", file=sys.stderr)
                ok = False
            else:
                print(f"OK {name} ({len(content.encode('utf-8'))} B)")
        return 0 if ok else 1

    for name, content in assets.items():
        path = OUT_DIR / name
        path.write_text(content, encoding="utf-8")
        print(f"WROTE {name} ({len(content.encode('utf-8'))} B)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
