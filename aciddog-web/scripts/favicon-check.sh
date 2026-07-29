#!/usr/bin/env bash
# Fail if the browser-tab icons are missing, malformed, or not wired up.
#
# Nothing else catches any of this. The three failure modes it guards, all of
# which ship green:
#
#  1. A missing icon does not 404. forge-server's SPA fallback answers any
#     unknown non-/api path with index.html (forge-server/src/frontend.rs), so
#     a deleted public/favicon.svg is served as HTTP 200 text/html and the tab
#     silently falls back to the browser's blank-page glyph.
#  2. A malformed SVG does not fail rasterisation either — Chromium renders its
#     XML error page, which screenshots to a perfectly valid PNG of exactly the
#     requested size. (A double hyphen in an XML comment is how we hit this.)
#     So the PNGs are checked by pixel, not by header.
#  3. The Dockerfile copies an explicit file allowlist into the web build
#     stage; a public/ that is not on it is dropped from the production image
#     and failure mode 1 takes over inside the container.
#
# Sources only — no build required. `just build` output is covered by the
# dist/ assertions in the ticket's acceptance run.
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
# The tree to check. Overridable so favicon-check.test.sh can point it at a
# throwaway fixture instead of the real one.
web=${ACIDDOG_FAVICON_CHECK_WEB_DIR:-$(cd -- "$here/.." && pwd)}
fail=0
err() {
	echo "favicon-check: $*" >&2
	fail=1
}

for f in public/favicon.svg public/favicon.png public/apple-touch-icon.png; do
	[ -s "$web/$f" ] || err "missing or empty: $f"
done
[ "$fail" = 0 ] || exit 1

# The master art must be well-formed XML and actually be an SVG — not HTML the
# SPA fallback handed us, and not raster smuggled in as a data: URI.
python3 - "$web/public/favicon.svg" <<'PY' || fail=1
import sys, xml.dom.minidom as minidom

path = sys.argv[1]
try:
    doc = minidom.parse(path)
except Exception as exc:  # noqa: BLE001 - the message is the whole point
    sys.exit(f"favicon.svg is not well-formed XML: {exc}")
root = doc.documentElement
if root.tagName != "svg":
    sys.exit(f"favicon.svg root element is <{root.tagName}>, want <svg>")
raw = open(path, "rb").read()
if b"base64" in raw or b"<image" in raw:
    sys.exit("favicon.svg embeds raster data; the master art must be vector")
PY

# Decode the PNGs and assert real pixels: the plate colour, the knocked-out
# glyph, and the corner treatment each icon is supposed to have.
python3 - "$web/public/favicon.png" "$web/public/apple-touch-icon.png" <<'PY' || fail=1
import struct, sys, zlib

PLATE = (0x23, 0x89, 0xE2)


def decode(path):
    """Minimal PNG reader: 8-bit truecolour(+alpha), non-interlaced."""
    data = open(path, "rb").read()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        sys.exit(f"{path}: not a PNG")
    pos, idat, hdr = 8, bytearray(), None
    while pos < len(data):
        (length,) = struct.unpack(">I", data[pos : pos + 4])
        kind = data[pos + 4 : pos + 8]
        body = data[pos + 8 : pos + 8 + length]
        if kind == b"IHDR":
            hdr = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            idat += body
        pos += 12 + length
    w, h, depth, colour, _comp, _filt, interlace = hdr
    if depth != 8 or colour not in (2, 6) or interlace:
        sys.exit(f"{path}: unsupported PNG (depth={depth} colour={colour})")
    channels = 4 if colour == 6 else 3
    raw, stride = zlib.decompress(bytes(idat)), w * channels
    out, prev = [], bytearray(stride)
    for y in range(h):
        ft = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1 : (y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - channels] if i >= channels else 0
            b = prev[i]
            c = prev[i - channels] if i >= channels else 0
            if ft == 1:
                line[i] = (line[i] + a) & 0xFF
            elif ft == 2:
                line[i] = (line[i] + b) & 0xFF
            elif ft == 3:
                line[i] = (line[i] + (a + b) // 2) & 0xFF
            elif ft == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pred = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                line[i] = (line[i] + pred) & 0xFF
            elif ft != 0:
                sys.exit(f"{path}: unknown filter {ft}")
        out.append(
            [
                tuple(line[x * channels : x * channels + channels])
                + ((255,) if channels == 3 else ())
                for x in range(w)
            ]
        )
        prev = line
    return w, h, out


def near(px, want, tol=12):
    return all(abs(px[i] - want[i]) <= tol for i in range(3))


problems = []
favicon, apple = sys.argv[1], sys.argv[2]

w, h, px = decode(favicon)
if (w, h) != (32, 32):
    problems.append(f"favicon.png is {w}x{h}, want 32x32")
else:
    # Canvas 64 -> 32px halves every coordinate. Centre of the head is glyph
    # white; the left margin at mid-height is bare plate; the corner is cut
    # away by rx=14. An XML error page fails all three.
    if not (px[16][16][3] > 200 and near(px[16][16], (255, 255, 255))):
        problems.append(f"favicon.png centre is {px[16][16]}, want opaque white glyph")
    if not (px[16][3][3] > 200 and near(px[16][3], PLATE)):
        problems.append(f"favicon.png left margin is {px[16][3]}, want plate #2389E2")
    if px[0][0][3] > 32:
        problems.append(f"favicon.png corner alpha is {px[0][0][3]}, want the rounded plate to leave it clear")

w, h, px = decode(apple)
if (w, h) != (180, 180):
    problems.append(f"apple-touch-icon.png is {w}x{h}, want 180x180")
else:
    # iOS composites onto its own background and applies its own corner mask,
    # so this one is full-bleed: opaque plate right into the corner.
    if not (px[0][0][3] > 250 and near(px[0][0], PLATE)):
        problems.append(f"apple-touch-icon.png corner is {px[0][0]}, want opaque plate (no rounding, no transparent margin)")
    if not (px[90][90][3] > 200 and near(px[90][90], (255, 255, 255))):
        problems.append(f"apple-touch-icon.png centre is {px[90][90]}, want opaque white glyph")

for p in problems:
    print(p, file=sys.stderr)
sys.exit(1 if problems else 0)
PY

# The icons are inert unless index.html points at them, with absolute paths so
# a deep link resolves them.
for link in \
	'<link rel="icon" type="image/svg+xml" href="/favicon.svg" />' \
	'<link rel="icon" type="image/png" sizes="32x32" href="/favicon.png" />' \
	'<link rel="apple-touch-icon" sizes="180x180" href="/apple-touch-icon.png" />'; do
	grep -qF -- "$link" "$web/index.html" || err "index.html is missing: $link"
done

# See failure mode 3.
grep -qE '^COPY[[:space:]]+aciddog-web/public[[:space:]]+\./public$' "$web/Dockerfile" ||
	err "Dockerfile does not COPY aciddog-web/public into the web stage; the production image would ship no icons"

[ "$fail" = 0 ] || exit 1
echo "favicon-check: ok"
