#!/bin/sh
# Signs the release assets of one Cataly Web version on this Linux x64 host. Cataly Web is released
# from its own repository, github.com/vntrevx/CS50W, under its own names (cataly-web-*); nothing
# here reads, writes or names the original Cataly's releases or npm packages.
#
#   sh hub/scripts/release.sh <version> --public <folder> --add linux-x64=<binary> \
#     [--add linux-arm64=<binary>] [--add darwin-arm64=<binary>] [--add darwin-x64=<binary>]
#
# <folder> is the browser workspace's `public` folder (scripts/build-web-release puts it beside
# the binary); every target serves the same one. Each <binary> is the integrated `cataly-web`
# build for its target, and beside it lies THIRD-PARTY-NOTICES-<target>.txt
# (hub/scripts/third-party-notices.sh). The linux-x64 binary is required: it runs here.
#
# It refuses a working tree with uncommitted changes and a <version> other than hub/Cargo.toml's.
# Each binary is checked: `file` reports its target's executable format, and its bytes hold the
# build stamp `cataly-web-build:<version>:<commit>:<key>` with this version, this commit (HEAD) and
# the key in hub/install.sh, so it was built from this commit with this key (CATALY_COMMIT and
# CATALY_RELEASE_KEY set for the build). The linux-x64 binary also runs here: its version report
# must name product cataly-web, this version, commit and target, and it writes the extension. Into
# release-local/v<version>, next to the repository, it writes:
#
#   cataly-web-<version>-<target>             the binary of every target added
#   cataly-web-<version>.ts                   the OMP extension (`cataly extension`), one for all
#   cataly-web-<version>-public.tar           the browser assets (ustar), one for all
#   cataly-web-<target>-<version>.tgz         the npm and Bun package of each target (npm pack;
#                                             private, installed from this file, never published)
#   install.sh                                the installer, which must already hold the release key
#   LICENSE, NOTICE, THIRD-PARTY-NOTICES-<target>.txt   the notices
#   SHA256SUMS                                every file above
#   SHA256SUMS.sig                            hex ed25519 signature of SHA256SUMS
#
# The folder appears only when everything in it is written and the signature checks. Nothing is
# published, pushed or uploaded. The key pair lives in ~/.config/cataly-web-release: release.pub
# (64 hex digits) and release.pem (the private key, used only by openssl).
#
# Needs OpenSSL 3+, file, find, git, grep, jq, npm, sha256sum, GNU tar and od.
set -eu

fail() {
	echo "release: $*" >&2
	exit 1
}

product=cataly-web
targets="linux-x64 linux-arm64 darwin-arm64 darwin-x64"
usage="usage: sh hub/scripts/release.sh <version> --public <folder> --add linux-x64=<binary> [--add <target>=<binary>]..."
[ $# -ge 1 ] || fail "$usage"
version=$1
shift
hub=$(cd "$(dirname "$0")/.." && pwd)
cd "$hub"
keys="$HOME/.config/cataly-web-release"

# The binaries as space-separated "<target>=<absolute path>" words.
added=""
public=""
while [ $# -gt 0 ]; do
	[ $# -ge 2 ] || fail "$usage"
	case "$1" in
	--public)
		[ -s "$2/index.html" ] || fail "$2 is not a public folder: it has no nonempty index.html"
		public=$(cd "$2" && pwd)
		shift 2
		continue
		;;
	--add) ;;
	*) fail "$usage" ;;
	esac
	target=${2%%=*}
	path=${2#*=}
	if [ "$target" = "$2" ] || [ -z "$path" ]; then
		fail "--add takes <target>=<binary>, not '$2'"
	fi
	case " $targets " in
	*" $target "*) ;;
	*) fail "'$target' is not a release target ($targets)" ;;
	esac
	case " $added" in
	*" $target="*) fail "$target is added twice" ;;
	esac
	[ -f "$path" ] || fail "$path is not a file"
	path=$(cd "$(dirname "$path")" && pwd)/$(basename "$path")
	case "$path" in
	*[[:space:]]*) fail "'$path' holds white space; move the binary to a plain path" ;;
	esac
	added="$added $target=$path"
	shift 2
done
[ -n "$public" ] || fail "no --public folder; $usage"
case " $added" in
*" linux-x64="*) ;;
*) fail "no binary for linux-x64, which runs here; $usage" ;;
esac

for tool in file find git grep jq npm openssl sha256sum tar od; do
	command -v "$tool" >/dev/null 2>&1 || fail "$tool is not installed"
done
[ "$(uname -s) $(uname -m)" = "Linux x86_64" ] || fail "release.sh runs on Linux x86_64: it runs the linux-x64 binary"
[ -z "$(git status --porcelain)" ] || fail "the working tree has uncommitted changes; commit or remove them first"
manifest=$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
[ "$manifest" = "$version" ] || fail "hub/Cargo.toml's version is $manifest, not $version"
for file in release.pub release.pem; do
	[ -f "$keys/$file" ] || fail "$keys/$file is missing"
done

key=$(tr -d ' \n' <"$keys/release.pub")
echo "$key" | grep -Eq '^[0-9a-f]{64}$' || fail "$keys/release.pub is not 64 lower-case hex digits"
# install.sh is read straight from the repository, so it must hold this key already.
grep -q "^RELEASE_KEY=\"$key\"\$" install.sh || fail "hub/install.sh does not hold the key in $keys/release.pub"
commit=$(git rev-parse HEAD)

# check <target> <binary>: the format of <target>, the build stamp of this version, commit and key
# inside (hub/src/sys/release.rs, BUILD_STAMP), and the notices beside it for its Rust triple.
check() {
	case "$1" in
	linux-x64) format="ELF 64-bit LSB.*x86-64" triple=x86_64-unknown-linux ;;
	linux-arm64) format="ELF 64-bit LSB.*ARM aarch64" triple=aarch64-unknown-linux ;;
	darwin-arm64) format="Mach-O 64-bit.*arm64" triple=aarch64-apple-darwin ;;
	darwin-x64) format="Mach-O 64-bit.*x86_64" triple=x86_64-apple-darwin ;;
	esac
	file -b "$2" | grep -Eq "$format" || fail "$2 is not a $1 executable: $(file -b "$2")"
	stamp="$product-build:$version:$commit:$key"
	grep -aqF "$stamp" "$2" || fail "$2 lacks the build stamp $stamp: another version, commit or key"
	notices="$(dirname "$2")/THIRD-PARTY-NOTICES-$1.txt"
	[ -f "$notices" ] || fail "$notices is missing; write it with hub/scripts/third-party-notices.sh"
	case "$(head -n 1 "$notices")" in
	"Third-party software in Cataly Web (target $triple"*) ;;
	*) fail "$notices is not the notices of $triple" ;;
	esac
}

for pair in $added; do
	check "${pair%%=*}" "${pair#*=}"
done

out="$(dirname "$(git rev-parse --show-toplevel)")/release-local/v$version"
[ ! -e "$out" ] && [ ! -L "$out" ] || fail "$out exists; remove it to sign $version again"
mkdir -p "$(dirname "$out")"
work=$(mktemp -d "${TMPDIR:-/tmp}/cataly-web-release.XXXXXX") || fail "no temporary folder"
part=""
trap 'rm -rf "$work"; if [ -n "$part" ]; then rm -rf "$part"; fi' EXIT
trap 'exit 1' HUP INT TERM
part=$(mktemp -d "$(dirname "$out")/.cataly-web-release.XXXXXX") || fail "no release staging folder"

# Compare the complete Ed25519 SubjectPublicKeyInfo, not a suffix of an arbitrary public key.
openssl pkey -in "$keys/release.pem" -pubout -outform DER -out "$work/release.der" ||
	fail "the public key could not be read from release.pem"
pem_der=$(od -An -v -tx1 "$work/release.der" | tr -d ' \n')
[ "$pem_der" = "302a300506032b6570032100$key" ] || fail "release.pem does not belong to release.pub"

# The installer bounds these assets before parsing or copying them.
check_size() {
	bytes=$(wc -c <"$1")
	[ "$bytes" -gt 0 ] && [ "$bytes" -le "$2" ] ||
		fail "$(basename "$1") must be nonempty and at most $2 bytes"
}

for pair in $added; do
	target=${pair%%=*}
	binary="$part/$product-$version-$target"
	cp "${pair#*=}" "$binary"
	check_size "$binary" 134217728
	chmod 755 "$binary"
	cp "$(dirname "${pair#*=}")/THIRD-PARTY-NOTICES-$target.txt" "$part/"
	chmod 644 "$part/THIRD-PARTY-NOTICES-$target.txt"
	set -- "$@" "$target=$binary"
done

bin="$part/$product-$version-linux-x64"
report=$("$bin" version --json) || fail "the linux-x64 binary gave no version report"
[ "$(echo "$report" | jq -r .product)" = "$product" ] || fail "the linux-x64 binary is not $product (the original Cataly?)"
[ "$(echo "$report" | jq -r .version)" = "$version" ] || fail "the linux-x64 binary is not version $version"
[ "$(echo "$report" | jq -r .commit)" = "$commit" ] || fail "the linux-x64 binary does not name commit $commit"
[ "$(echo "$report" | jq -r .target)" = linux-x64 ] || fail "the linux-x64 binary reports another target"
"$bin" extension >"$part/$product-$version.ts" || fail "the linux-x64 binary wrote no extension"
check_size "$part/$product-$version.ts" 1048576
# The browser assets as a reproducible ustar archive: regular files and folders only.
unsupported=$(find "$public" ! -type f ! -type d -print -quit) || fail "cannot enumerate $public"
[ -z "$unsupported" ] || fail "$public holds something that is neither a file nor a folder"
entries=$(find "$public" -printf x >"$work/public-entries" && wc -c <"$work/public-entries") ||
	fail "cannot enumerate $public"
[ "$entries" -le 10000 ] || fail "$public holds more than 10000 entries"
archive="$part/$product-$version-public.tar"
tar --format=ustar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --mode=u+rw,go+r \
	--hard-dereference -cf "$archive" -C "$public" . || fail "the browser assets could not be archived"
check_size "$archive" 67108864
cp install.sh LICENSE NOTICE "$part/"
sh scripts/npm-pack.sh "$version" "$part" "$@"

(
	cd "$part"
	for file in *; do
		case "$file" in
		SHA256SUMS*) ;;
		*) sha256sum -- "$file" ;;
		esac
	done >"$work/SHA256SUMS"
)
mv "$work/SHA256SUMS" "$part/SHA256SUMS"
check_size "$part/SHA256SUMS" 65536
openssl pkeyutl -sign -rawin -inkey "$keys/release.pem" -in "$part/SHA256SUMS" -out "$work/sig" ||
	fail "signing failed"
openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey "$work/release.der" \
	-sigfile "$work/sig" -in "$part/SHA256SUMS" >/dev/null ||
	fail "the signature does not verify"
od -An -v -tx1 "$work/sig" | tr -d ' \n' >"$part/SHA256SUMS.sig"

chmod 755 "$part"
mv -T "$part" "$out"
echo "Cataly Web $version (commit $commit) in $out:"
ls -l "$out"
