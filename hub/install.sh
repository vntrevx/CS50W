#!/bin/sh
# Cataly Web installer. It downloads Cataly Web's own releases from github.com/vntrevx/CS50W (never
# the original Cataly's) and checks their hashes; the verified binary's own `cataly install` then
# re-checks the hashes, verifies the signature of SHA256SUMS with the release key compiled into it,
# checks the executable format and the binary's version report (which must name cataly-web),
# unpacks the browser assets, and only then switches. Nothing is started, no configuration is
# written, no service is enabled.
#
#   sh install.sh             the newest stable Cataly Web release
#   sh install.sh v1.2.3      that release (prereleases included)
#   sh install.sh <folder>    release assets already in a local folder
#
# Needs a POSIX shell, curl, uname, and sha256sum or shasum.
set -eu

REPO="vntrevx/CS50W"
PRODUCT="cataly-web"
# The ed25519 public key Cataly Web releases are signed with (hex); scripts/release.sh refuses to
# sign with any other key. Empty until the first release is signed: this installer then installs
# only for a binary told its key through CATALY_RELEASE_KEY.
RELEASE_KEY=""

fail() {
	echo "cataly-web install: $*" >&2
	exit 1
}

key=${RELEASE_KEY:-${CATALY_RELEASE_KEY:-}}
[ -n "$key" ] ||
	fail "this install.sh holds no release key: no Cataly Web release is signed from it yet"

case "$(uname -s) $(uname -m)" in
"Linux x86_64") target=linux-x64 ;;
"Linux aarch64" | "Linux arm64") target=linux-arm64 ;;
"Darwin arm64") target=darwin-arm64 ;;
"Darwin x86_64") target=darwin-x64 ;;
*) fail "this host is $(uname -s) $(uname -m); Cataly Web runs on Linux and macOS, on x86_64 and arm64" ;;
esac

if command -v sha256sum >/dev/null 2>&1; then
	hash_of() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
	hash_of() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
	fail "neither sha256sum nor shasum is installed"
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/cataly-web-install.XXXXXX") || fail "no temporary folder"
chmod 700 "$tmp"
trap 'rm -rf "$tmp"' EXIT INT TERM

# fetch <url> <file> <max bytes>: HTTPS only, redirects to HTTPS only, bounded.
fetch() {
	command -v curl >/dev/null 2>&1 || fail "curl is not installed"
	curl --proto '=https' --proto-redir '=https' -fsSL --connect-timeout 10 --max-time 120 \
		--max-filesize "$3" -o "$tmp/$2" "$1" || fail "download of $2 failed or exceeded its limit"
	size=$(wc -c <"$tmp/$2" | tr -d ' ')
	[ "$size" -le "$3" ] || fail "$2 is larger than $3 bytes"
}

source_dir=""
case "${1:-}" in
"") tag="" ;;
v[0-9]*) tag="$1" ;;
*)
	[ -d "$1" ] || fail "'$1' is neither a release tag (v1.2.3) nor a folder"
	source_dir=$(cd "$1" && pwd)
	tag=""
	;;
esac

if [ -n "$source_dir" ]; then
	sums="$source_dir/SHA256SUMS"
	[ -f "$sums" ] || fail "$source_dir has no SHA256SUMS"
	cp "$sums" "$tmp/SHA256SUMS"
	[ -f "$source_dir/SHA256SUMS.sig" ] && cp "$source_dir/SHA256SUMS.sig" "$tmp/SHA256SUMS.sig"
	version=$(sed -n "s/^[0-9a-f]\{64\}  $PRODUCT-\(.*\)-$target\$/\1/p" "$tmp/SHA256SUMS")
	[ -n "$version" ] || fail "SHA256SUMS lists no $PRODUCT binary for $target"
	for asset in "$PRODUCT-$version-$target" "$PRODUCT-$version.ts" "$PRODUCT-$version-public.tar"; do
		cp "$source_dir/$asset" "$tmp/" 2>/dev/null || fail "$asset is missing"
	done
else
	if [ -z "$tag" ]; then
		command -v curl >/dev/null 2>&1 || fail "curl is not installed"
		curl --proto '=https' --proto-redir '=https' -fsSL --connect-timeout 10 --max-time 15 \
			--max-filesize 1048576 -o "$tmp/releases.json" "https://api.github.com/repos/$REPO/releases?per_page=30" ||
			fail "GitHub's release list is unreachable; try again, or pass an exact tag such as v0.2.0"
		# The repository also holds prereleases and releases of other software. A Cataly Web
		# release is tagged v<major>.<minor>.<patch> and carries SHA256SUMS and
		# cataly-web-<version>.ts; the newest stable one that is neither a draft nor a prerelease is
		# chosen. The list is read as JSON: records split at quotes alternate between structure and
		# string text (an escaped quote continues its string), so field order and text inside
		# strings do not matter. Each line printed: major minor patch tag, then 1 when it also
		# carries this host's binary, the browser assets and the signature.
		newest=$(awk -v target="$target" -v product="$PRODUCT" '
			function reset() { tag = ""; draft = 0; pre = 0; assets = "\n" }
			function has(name) { return index(assets, "\n" name "\n") > 0 }
			function flush(  v, n) {
				if (tag !~ /^v[0-9]+\.[0-9]+\.[0-9]+$/ || draft || pre) return
				v = substr(tag, 2)
				if (!has("SHA256SUMS") || !has(product "-" v ".ts")) return
				split(v, n, ".")
				print n[1], n[2], n[3], tag, (has(product "-" v "-" target) && has(product "-" v "-public.tar") && has("SHA256SUMS.sig")) ? 1 : 0
			}
			function value(v) {
				expecting = 0
				if (depth == 1 && key == "tag_name") tag = v
				if (depth == 1 && key == "draft") draft = (v == "true")
				if (depth == 1 && key == "prerelease") pre = (v == "true")
				if (depth == 2 && key == "name") assets = assets v "\n"
			}
			function word_end() {
				if (word != "") value(word)
				word = ""
			}
			function structure(t,  i, c, n) {
				n = length(t)
				for (i = 1; i <= n; i++) {
					c = substr(t, i, 1)
					if (c ~ /[A-Za-z0-9.+-]/) {
						if (expecting) word = word c
						continue
					}
					word_end()
					if (c == ":") { key = last; expecting = 1 }
					else if (c == "[") expecting = 0
					else if (c == "{") { expecting = 0; depth++; if (depth == 1) reset() }
					else if (c == "}") { if (depth == 1) flush(); depth-- }
				}
				word_end()
			}
			BEGIN { RS = "\"" }
			{
				if (!inside) { structure($0); inside = 1; text = ""; next }
				text = text $0
				n = 0
				while (n < length($0) && substr($0, length($0) - n, 1) == "\\") n++
				if (n % 2 == 1) { text = text "\""; next }
				inside = 0
				if (expecting) value(text)
				else last = text
			}
		' "$tmp/releases.json" | sort -k1,1n -k2,2n -k3,3n | tail -n 1)
		[ -n "$newest" ] || fail "no stable Cataly Web release is published yet; pass an exact tag such as v0.2.0"
		tag=$(echo "$newest" | cut -d' ' -f4)
		[ "$(echo "$newest" | cut -d' ' -f5)" = 1 ] ||
			fail "release $tag has no $PRODUCT-${tag#v}-$target, browser assets or SHA256SUMS.sig; it cannot be installed on this host"
	fi
	version=${tag#v}
	base="https://github.com/$REPO/releases/download/$tag"
	fetch "$base/SHA256SUMS" SHA256SUMS 65536
	fetch "$base/SHA256SUMS.sig" SHA256SUMS.sig 1024
	fetch "$base/$PRODUCT-$version-$target" "$PRODUCT-$version-$target" 134217728
	fetch "$base/$PRODUCT-$version.ts" "$PRODUCT-$version.ts" 1048576
	fetch "$base/$PRODUCT-$version-public.tar" "$PRODUCT-$version-public.tar" 67108864
fi

for asset in "$PRODUCT-$version-$target" "$PRODUCT-$version.ts" "$PRODUCT-$version-public.tar"; do
	lines=$(grep -c "  $asset\$" "$tmp/SHA256SUMS" || true)
	[ "$lines" = 1 ] || fail "SHA256SUMS must list $asset exactly once"
	want=$(grep "  $asset\$" "$tmp/SHA256SUMS" | cut -d' ' -f1)
	[ "$(hash_of "$tmp/$asset")" = "$want" ] || fail "$asset does not match SHA256SUMS; nothing was installed"
done

echo "Cataly Web $version for $target; release key $key"
chmod 700 "$tmp/$PRODUCT-$version-$target"

# Over an existing Cataly Web install, its own binary first checks that this version can read the
# store: a hub that cannot read it refuses to start. It exits 6 when it refuses; nothing has changed
# then. The original Cataly's program folder (`cataly`) is never read or changed.
case "${XDG_DATA_HOME:-}" in
/*) installed="$XDG_DATA_HOME/$PRODUCT/current/cataly" ;;
*) installed="${HOME:-}/.local/share/$PRODUCT/current/cataly" ;;
esac
if [ -x "$installed" ]; then
	checked=0
	"$installed" install --preflight "$tmp/$PRODUCT-$version-$target" || checked=$?
	[ "$checked" != 6 ] || fail "the installed Cataly Web refused $version; nothing was installed"
fi

"$tmp/$PRODUCT-$version-$target" install --from "$tmp"
