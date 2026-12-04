#!/bin/sh
# Cataly Web installer for github.com/vntrevx/CS50W. Verify the signed checksum list with this
# script's trusted key, then independently verify every file needed for this host. Only then can
# the authenticated binary run the installer, which checks the files again before switching.
# Nothing is started, no configuration is written, and no service is enabled.
#
#   sh install.sh             the newest stable Cataly Web release
#   sh install.sh v1.2.3      that release (prereleases included)
#   sh install.sh <folder>    release assets already in a local folder
#
# Needs a POSIX shell, OpenSSL 3+ (including on macOS), and sha256sum or shasum.
# Fetching a release also needs curl. Obtain this script itself from a trusted source.
set -eu

REPO="vntrevx/CS50W"
PRODUCT="cataly-web"
# The ed25519 public key Cataly Web releases are signed with (hex); scripts/release.sh refuses to
# sign with any other key. Until pinned, only an explicitly supplied, trusted
# CATALY_RELEASE_KEY (e.g. for locally signed fixtures) can authorize a release.
RELEASE_KEY=""

fail() {
	echo "cataly-web install: $*" >&2
	exit 1
}

key=${RELEASE_KEY:-${CATALY_RELEASE_KEY:-}}
[ "$#" -le 1 ] || fail "usage: sh install.sh [v<version> | <folder>]"
export LC_ALL=C
[ -n "$key" ] ||
	fail "this install.sh holds no release key: no Cataly Web release is signed from it yet"
case "$key" in
*[!0-9a-fA-F]*) fail "the release key is not 64 hex digits" ;;
esac
[ "${#key}" = 64 ] || fail "the release key is not 64 hex digits"
case "$(openssl version 2>/dev/null)" in
"OpenSSL "[3-9].* | "OpenSSL "[1-9][0-9].*) ;;
*) fail "OpenSSL 3 or later is required to verify the Ed25519 release signature (put it on PATH)" ;;
esac

case "$(uname -s) $(uname -m)" in
"Linux x86_64") target=linux-x64 ;;
"Linux aarch64" | "Linux arm64") target=linux-arm64 ;;
"Darwin arm64") target=darwin-arm64 ;;
"Darwin x86_64") target=darwin-x64 ;;
*) fail "this host is $(uname -s) $(uname -m); Cataly Web runs on Linux and macOS, on x86_64 and arm64" ;;
esac

if command -v sha256sum >/dev/null 2>&1; then
	hash_of() { sha256sum <"$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
	hash_of() { shasum -a 256 <"$1" | cut -d' ' -f1; }
else
	fail "neither sha256sum nor shasum is installed"
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/cataly-web-install.XXXXXX") || fail "no temporary folder"
chmod 700 "$tmp"
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM

# Decode only validated hex. Use octal escapes so the shell, not awk, writes the raw bytes.
hex_bytes() {
	escapes=$(printf '%s\n' "$1" | awk '
		{ for (i = 1; i <= length($0); i += 2) {
			hi = index("0123456789abcdef", tolower(substr($0, i, 1))) - 1
			lo = index("0123456789abcdef", tolower(substr($0, i + 1, 1))) - 1
			printf "\\0%03o", hi * 16 + lo
		} }
	') || return 1
	printf '%b' "$escapes"
}

valid_version() {
	case "$1" in *[!0-9A-Za-z.-]*) return 1 ;; esac
	printf '%s\n' "$1" | grep -Eq '^[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}(-[A-Za-z0-9.]{1,32})?$'
}

# fetch <url> <file> <max bytes> [timeout]: HTTPS only, redirects to HTTPS only, bounded.
fetch() {
	command -v curl >/dev/null 2>&1 || fail "curl is not installed"
	curl -q --proto '=https' --proto-redir '=https' -fsSL --connect-timeout 10 --max-time "${4:-120}" \
		--max-filesize "$3" -o "$tmp/$2" "$1" || fail "download of $2 failed or exceeded its limit"
}

# Copy into the private directory, never verifying and running separate reads from the source.
asset_file() {
	if [ -n "$source_dir" ]; then
		[ -f "$source_dir/$1" ] || fail "$source_dir has no $1"
		head -c "$(($2 + 1))" <"$source_dir/$1" >"$tmp/$1" || fail "cannot read $1"
	else
		fetch "$base/$1" "$1" "$2"
	fi
	size=$(wc -c <"$tmp/$1")
	[ "$size" -le "$2" ] || fail "$1 is larger than $2 bytes"
}

source_dir=""
tag=""
if [ -n "${1:-}" ]; then
	if [ -d "$1" ]; then
		source_dir=$(CDPATH='' cd -- "$1" && pwd)
	else
		case "$1" in
		v[0-9]*) tag="$1" ;;
		*) fail "'$1' is neither a release tag (v1.2.3) nor a folder" ;;
		esac
		valid_version "${tag#v}" || fail "'$tag' is not a Cataly Web release tag"
	fi
fi

if [ -z "$source_dir" ]; then
	if [ -z "$tag" ]; then
		fetch "https://api.github.com/repos/$REPO/releases?per_page=30" releases.json 1048576 15
		[ "$(wc -c <"$tmp/releases.json")" -le 1048576 ] || fail "GitHub's release list is too large"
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
	valid_version "${tag#v}" || fail "'$tag' is not a Cataly Web release tag"
	base="https://github.com/$REPO/releases/download/$tag"
fi

asset_file SHA256SUMS 65536
asset_file SHA256SUMS.sig 1024
signature=$(awk '
	{ sub(/^[[:space:]]+/, ""); sub(/[[:space:]]+$/, "") }
	$0 != "" { count++; sig = $0 }
	END { if (count != 1 || length(sig) != 128 || sig ~ /[^0-9a-fA-F]/) exit 1; print sig }
' "$tmp/SHA256SUMS.sig") || fail "SHA256SUMS.sig is not a 64-byte hex signature"
# RFC 8410 SubjectPublicKeyInfo for an Ed25519 key: fixed DER prefix followed by the 32-byte key.
hex_bytes "302a300506032b6570032100$key" >"$tmp/release.der"
hex_bytes "$signature" >"$tmp/release.sig"
openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey "$tmp/release.der" \
	-sigfile "$tmp/release.sig" -in "$tmp/SHA256SUMS" >/dev/null 2>&1 ||
	fail "SHA256SUMS.sig does not match SHA256SUMS and the trusted release key"

version=$(awk -v prefix="$PRODUCT-" -v suffix="-$target" '
	{ sub(/\r$/, ""); name = substr($0, 67) }
	index(name, prefix) == 1 && substr(name, length(name) - length(suffix) + 1) == suffix {
		count++
		version = substr(name, length(prefix) + 1, length(name) - length(prefix) - length(suffix))
	}
	END { if (count != 1) exit 1; print version }
' "$tmp/SHA256SUMS") || fail "SHA256SUMS must list exactly one $PRODUCT binary for $target"
valid_version "$version" || fail "SHA256SUMS names an invalid release version"
[ -z "$tag" ] || [ "$version" = "${tag#v}" ] || fail "SHA256SUMS names $version, not $tag"

# Treat file names as literals, not regular expressions or expressions from the manifest.
verified_asset() {
	want=$(awk -v name="$1" '
		{ sub(/\r$/, "") }
		substr($0, 67) == name {
			count++
			hash = substr($0, 1, 64)
			sep = substr($0, 65, 2)
		}
		END {
			if (count != 1 || hash ~ /[^0-9a-fA-F]/ || (sep != "  " && sep != " *")) exit 1
			print tolower(hash)
		}
	' "$tmp/SHA256SUMS") || fail "SHA256SUMS must list $1 exactly once with a valid hash"
	asset_file "$1" "$2"
	[ "$(hash_of "$tmp/$1")" = "$want" ] || fail "$1 does not match SHA256SUMS; nothing was installed"
}
binary="$PRODUCT-$version-$target"
verified_asset "$binary" 134217728
verified_asset "$PRODUCT-$version.ts" 1048576
verified_asset "$PRODUCT-$version-public.tar" 67108864

echo "Cataly Web $version for $target; release key $key"
chmod 700 "$tmp/$binary"

# Over an existing Cataly Web install, its own binary must confirm that this version can read the
# store before anything changes. A failed or unsupported preflight must not authorize replacement.
# The original Cataly's program folder (`cataly`) is never read or changed.
case "${XDG_DATA_HOME:-}" in
/*) installed="$XDG_DATA_HOME/$PRODUCT/current/cataly" ;;
*) installed="${HOME:-}/.local/share/$PRODUCT/current/cataly" ;;
esac
if [ -x "$installed" ]; then
	"$installed" install --preflight "$tmp/$binary" ||
		fail "the installed Cataly Web refused $version; nothing was installed (preflight exited $?)"
fi

CATALY_RELEASE_KEY="$key" "$tmp/$binary" install --from "$tmp"
