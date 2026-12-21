#!/usr/bin/env bash
# Stage the marqueelauncher-bin recipe from a published GitHub release or a draft.
set -euo pipefail

usage() {
    echo "Usage: $0 [--draft] [--pkgrel N] [v]YYYY.M.D.count" >&2
    exit 2
}

draft=false
pkgrel=1
while (( $# )); do
    case "$1" in
        --draft)
            draft=true
            shift
            ;;
        --pkgrel)
            [[ ${2:-} =~ ^[1-9][0-9]*$ ]] || usage
            pkgrel=$2
            shift 2
            ;;
        *)
            break
            ;;
    esac
done
(( $# == 1 )) || usage
version=${1#v}
pattern='^[1-9][0-9]{3}\.([1-9]|1[0-2])\.([1-9]|[12][0-9]|3[01])\.[1-9][0-9]{0,4}$'
[[ $version =~ $pattern ]] && (( ${version##*.} <= 65535 )) || usage

here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../../.."
out="$PWD/dist/aur/$version"
if [[ $pkgrel != 1 ]]; then
    out="$out-$pkgrel"
fi
if [[ -e $out ]]; then
    echo "$out already exists. Move it aside before preparing this version again." >&2
    exit 1
fi

mkdir -p dist/aur
work=$(mktemp -d "$PWD/dist/aur/.prepare.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
export SRCDEST="$work/downloads" BUILDDIR="$work/build"
mkdir "$SRCDEST" "$BUILDDIR" "$work/recipes"

repo=OffbeatDX/MarqueeLauncher
image="MarqueeLauncher-$version-x86_64.AppImage"
if [[ $draft == true ]]; then
    gh release view "v$version" --repo "$repo" --json assets > "$work/release.json"
else
    curl -fsSL "https://api.github.com/repos/$repo/releases/tags/v$version" -o "$work/release.json"
fi
digest=$(jq -er --arg name "$image" '.assets[] | select(.name == $name) | .digest // ""' "$work/release.json") || {
    echo "Missing release asset $image" >&2
    exit 1
}

if [[ $draft == true ]]; then
    # Cache the private asset so makepkg can verify the final public URL before publication.
    gh release download "v$version" --repo "$repo" -p "$image" -D "$SRCDEST"
    hash=$(sha256sum < "$SRCDEST/$image")
    hash=${hash%% *}
    if [[ -n $digest && $digest != "sha256:$hash" ]]; then
        echo "Downloaded $image hash mismatch: got sha256:$hash, expected $digest" >&2
        exit 1
    fi
elif [[ $digest =~ ^sha256:([0-9a-f]{64})$ ]]; then
    hash=${BASH_REMATCH[1]}
else
    echo "Missing or invalid SHA-256 digest for $image" >&2
    exit 1
fi

pkg=marqueelauncher-bin
mkdir "$work/recipes/$pkg"
cd "$work/recipes/$pkg"
cp "$here/$pkg/"{PKGBUILD,LICENSE} .
sed -i -E "s/^pkgver=.*/pkgver=$version/; s/^pkgrel=.*/pkgrel=$pkgrel/; /^sha256sums=/s/[a-f0-9]{64}/$hash/" PKGBUILD
makepkg --verifysource
makepkg --printsrcinfo > .SRCINFO

if [[ $draft == true ]]; then
    mv "$SRCDEST" "$work/recipes/.draft-cache"
fi
cd "$here"
mv -T "$work/recipes" "$out"
echo "Ready for review in $out/$pkg"
if [[ $draft == true ]]; then
    echo "Build inside $out/$pkg with SRCDEST=\"$out/.draft-cache\" makepkg -f"
fi
