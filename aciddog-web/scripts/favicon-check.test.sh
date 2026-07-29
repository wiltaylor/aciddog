#!/usr/bin/env bash
# Tests for scripts/favicon-check.sh. No network, no build: each case copies
# the real icon set into a throwaway aciddog-web-shaped fixture, breaks exactly
# one thing, and points the check at it with ACIDDOG_FAVICON_CHECK_WEB_DIR.
#
# The headline cases are the three silent-failure modes the check exists for: a
# missing icon (the SPA fallback answers 200 text/html, so nothing 404s), a
# malformed SVG (Chromium screenshots its XML error page to a valid PNG of the
# right size), and a Dockerfile that does not copy public/ (the production
# image ships no icons at all).
set -uo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
real_web=$(cd -- "$script_dir/.." && pwd)
subject=$script_dir/favicon-check.sh

tmp_root=$(mktemp -d)
trap 'rm -rf "$tmp_root"' EXIT

failures=0
current=
case_n=0

start() {
	current=$1
	printf '• %s\n' "$current"
}

fail() {
	failures=$((failures + 1))
	printf '  FAIL: %s\n' "$*" >&2
	[ -z "${last_output:-}" ] || printf '  --- output ---\n%s\n  --------------\n' "$last_output" >&2
}

# A fixture is a minimal aciddog-web: the real public/ plus the two files the
# check reads for wiring.
fixture() {
	case_n=$((case_n + 1))
	web=$tmp_root/case$case_n
	mkdir -p "$web"
	cp -r "$real_web/public" "$web/public"
	cp "$real_web/index.html" "$web/index.html"
	cp "$real_web/Dockerfile" "$web/Dockerfile"
}

run() {
	last_output=$(ACIDDOG_FAVICON_CHECK_WEB_DIR=$web bash "$subject" 2>&1)
	last_status=$?
	return 0
}

expect_pass() {
	[ "$last_status" -eq 0 ] || fail "expected exit 0, got $last_status"
}

expect_fail() {
	if [ "$last_status" -eq 0 ]; then
		fail "expected a non-zero exit, got 0"
		return
	fi
	case $last_output in
	*"$1"*) ;;
	*) fail "expected the output to mention '$1'" ;;
	esac
}

start 'the real icon set passes'
fixture
run
expect_pass

start 'a missing icon fails (the SPA fallback would serve index.html for it)'
fixture
rm "$web/public/favicon.svg"
run
expect_fail 'missing or empty: public/favicon.svg'

start 'an empty icon fails'
fixture
: >"$web/public/favicon.png"
run
expect_fail 'missing or empty: public/favicon.png'

start 'a malformed SVG fails (a double hyphen in an XML comment)'
fixture
sed -i 's/<!-- The aciddog mark/<!-- The aciddog -- mark/' "$web/public/favicon.svg"
run
expect_fail 'not well-formed XML'

start 'HTML served in place of the SVG fails'
fixture
printf '<!doctype html>\n<html><head><title>aciddog</title></head><body></body></html>\n' \
	>"$web/public/favicon.svg"
run
expect_fail 'not well-formed XML'

start 'an SVG that only wraps a raster fails'
fixture
printf '%s\n' \
	'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">' \
	'<image href="data:image/png;base64,iVBORw0KGgo=" width="64" height="64"/>' \
	'</svg>' >"$web/public/favicon.svg"
run
expect_fail 'must be vector'

start 'a favicon.png of the wrong size fails'
fixture
cp "$web/public/apple-touch-icon.png" "$web/public/favicon.png"
run
expect_fail 'favicon.png is 180x180'

start 'a rounded, transparent-cornered apple-touch-icon fails'
fixture
cp "$real_web/public/favicon.png" "$web/public/apple-touch-icon.png"
run
expect_fail 'apple-touch-icon.png is 32x32'

start 'a blank favicon.png fails (what a rasterised error page looks like)'
fixture
python3 - "$web/public/favicon.png" <<'PY'
import struct, sys, zlib


def chunk(kind, body):
    return (
        struct.pack(">I", len(body))
        + kind
        + body
        + struct.pack(">I", zlib.crc32(kind + body) & 0xFFFFFFFF)
    )


raw = b"".join(b"\x00" + b"\x00\x00\x00\x00" * 32 for _ in range(32))
png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", 32, 32, 8, 6, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(raw))
    + chunk(b"IEND", b"")
)
open(sys.argv[1], "wb").write(png)
PY
run
expect_fail 'want opaque white glyph'

start 'a dropped <link> in index.html fails'
fixture
sed -i '/apple-touch-icon/d' "$web/index.html"
run
expect_fail 'index.html is missing'

start 'a relative icon href fails (deep links would not resolve it)'
fixture
sed -i 's|href="/favicon.svg"|href="favicon.svg"|' "$web/index.html"
run
expect_fail 'index.html is missing'

start 'a Dockerfile that does not copy public/ fails'
fixture
sed -i '\|^COPY aciddog-web/public \./public$|d' "$web/Dockerfile"
run
expect_fail 'production image would ship no icons'

if [ "$failures" -ne 0 ]; then
	printf '\n%d test(s) failed\n' "$failures" >&2
	exit 1
fi
printf '\nall favicon-check tests passed\n'
