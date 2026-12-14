#!/usr/bin/env bash
set -euo pipefail

# Verifica la coerenza della versione tra Cargo.toml, ricette AUR/.SRCINFO,
# metainfo AppStream e note di rilascio. Uso: check_version_consistency.sh [tag]
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT_DIR}"

CARGO_VERSION="$(awk '/^\[workspace\.package\]/{f=1;next} /^\[/{f=0} f && /^version[[:space:]]*=/{gsub(/["[:space:]]/,"",$3); print $3; exit}' Cargo.toml)"
if [[ -z "${CARGO_VERSION}" ]]; then
    echo "ERRORE: impossibile leggere workspace.package.version da Cargo.toml" >&2
    exit 1
fi

fail() {
    echo "ERRORE coerenza versioni: $*" >&2
    exit 1
}

if [[ "${1:-}" != "" ]]; then
    TAG_VERSION="${1#refs/tags/}"
    TAG_VERSION="${TAG_VERSION#v}"
    [[ "${TAG_VERSION}" == "${CARGO_VERSION}" ]] || fail "tag ${1} (${TAG_VERSION}) != Cargo.toml (${CARGO_VERSION})"
fi

for pkgbuild in packaging/aur/uninote/PKGBUILD packaging/aur/PKGBUILD; do
    PKGVER="$(sed -n 's/^pkgver=//p' "${pkgbuild}" | head -n1)"
    [[ "${PKGVER}" == "${CARGO_VERSION}" ]] || fail "${pkgbuild} pkgver=${PKGVER} != ${CARGO_VERSION}"
done

for srcinfo in packaging/aur/uninote/.SRCINFO packaging/aur/.SRCINFO; do
    SRCVER="$(awk '/^[[:space:]]*pkgver[[:space:]]*=/{print $3; exit}' "${srcinfo}")"
    [[ "${SRCVER}" == "${CARGO_VERSION}" ]] || fail "${srcinfo} pkgver=${SRCVER} != ${CARGO_VERSION}"
    grep -q "archive/refs/tags/v${CARGO_VERSION}.tar.gz" "${srcinfo}" || fail "${srcinfo} source non punta a v${CARGO_VERSION}"
done

META_VERSION="$(awk '/<release version=/{match($0, /version="[^"]+"/); v=substr($0, RSTART+9, RLENGTH-10); print v; exit}' data/org.uninote.UniNote.metainfo.xml)"
[[ "${META_VERSION}" == "${CARGO_VERSION}" ]] || fail "metainfo ultima release=${META_VERSION} != ${CARGO_VERSION}"

[[ -f "packaging/release-notes/v${CARGO_VERSION}.md" ]] || fail "manca packaging/release-notes/v${CARGO_VERSION}.md"

echo "Versioni coerenti: ${CARGO_VERSION}"
