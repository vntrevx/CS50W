#!/bin/sh
# Packs the npm and Bun package of each target of one Cataly Web version into the release folder
# <out> with `npm pack`:
#
#   sh hub/scripts/npm-pack.sh <version> <out> <target>=<binary> [<target>=<binary> ...]
#
# <out> already holds cataly-web-<version>.ts, cataly-web-<version>-public.tar, LICENSE, NOTICE and,
# for each target, THIRD-PARTY-NOTICES-<target>.txt. For each target it packs
# @vntrevx/cataly-web-<target> (hub/npm/cataly-web/package.json with <version>, the target's
# os/cpu and name): the binary as the `cataly` command, the extension, the browser assets, the
# licence and notices. The package is private: it is never published to a registry; the owner
# installs the verified file itself (`npm install --global <file>`, `bun add --global <file>`),
# and `cataly update` installs the next release's verified file the same way. The output is
# cataly-web-<target>-<version>.tgz.
#
# Needs a POSIX shell, jq, npm and tar.
set -eu

fail() {
	echo "npm-pack: $*" >&2
	exit 1
}

[ $# -ge 3 ] || fail "usage: sh hub/scripts/npm-pack.sh <version> <out> <target>=<binary> ..."
version=$1
out=$2
shift 2
hub=$(cd "$(dirname "$0")/.." && pwd)
for tool in jq npm tar; do
	command -v "$tool" >/dev/null 2>&1 || fail "$tool is not installed"
done
[ -d "$out" ] || fail "$out is not a folder"
extension="$out/cataly-web-$version.ts"
public="$out/cataly-web-$version-public.tar"
for file in "$extension" "$public" "$out/LICENSE" "$out/NOTICE"; do
	[ -f "$file" ] || fail "$file is missing"
done

stage=$(mktemp -d "${TMPDIR:-/tmp}/cataly-web-npm.XXXXXX") || fail "no temporary folder"
trap 'rm -rf "$stage"' EXIT INT TERM

# npm writes its tarball outside this directory. Only the manifest, executable and
# third-party notice vary by target; keep one copy of the common release payload.
dir="$stage/package"
mkdir -p "$dir/public"
tar -xf "$public" -C "$dir/public" || fail "the browser assets could not be unpacked"
cp "$extension" "$dir/cataly.ts"
cp "$out/LICENSE" "$out/NOTICE" "$dir/"
chmod 644 "$dir/cataly.ts" "$dir/LICENSE" "$dir/NOTICE"

seen=""
for pair in "$@"; do
	target=${pair%%=*}
	binary=${pair#*=}
	case "$target" in
	linux-x64) os=linux cpu=x64 ;;
	linux-arm64) os=linux cpu=arm64 ;;
	darwin-arm64) os=darwin cpu=arm64 ;;
	darwin-x64) os=darwin cpu=x64 ;;
	*) fail "'$target' is not a release target (linux-x64, linux-arm64, darwin-arm64, darwin-x64)" ;;
	esac
	case " $seen " in
	*" $target "*) fail "$target is given twice" ;;
	esac
	seen="$seen $target"
	[ -f "$binary" ] || fail "$binary is not a file"
	notices="$out/THIRD-PARTY-NOTICES-$target.txt"
	[ -f "$notices" ] || fail "$notices is missing"

	jq --arg v "$version" --arg t "$target" --arg os "$os" --arg cpu "$cpu" \
		'.version = $v | .name = ("@vntrevx/cataly-web-" + $t) | .os = [$os] | .cpu = [$cpu]' \
		"$hub/npm/cataly-web/package.json" >"$dir/package.json" || fail "the package.json of $target could not be written"
	cp "$binary" "$dir/cataly"
	chmod 755 "$dir/cataly"
	cp "$notices" "$dir/THIRD-PARTY-NOTICES.txt"
	chmod 644 "$dir/THIRD-PARTY-NOTICES.txt"
	packed=$(npm pack --silent --pack-destination "$stage" "$dir") || fail "npm pack of $target failed"
	mv "$stage/$packed" "$out/cataly-web-$target-$version.tgz"
done
echo "packed cataly-web $version for$seen into $out"
