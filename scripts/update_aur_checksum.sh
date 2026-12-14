#!/usr/bin/env bash
set -euo pipefail

# Calcola lo sha256 del tarball sorgente GitHub per il tag di release e lo
# inserisce in packaging/aur/**/PKGBUILD e .SRCINFO (e nelle copie root).
# Uso: scripts/update_aur_checksum.sh [tag]
# Senza argomenti usa workspace.package.version da Cargo.toml.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT_DIR}"

VERSION="$(awk '/^\[workspace\.package\]/{f=1;next} /^\[/{f=0} f && /^version[[:space:]]*=/{gsub(/["[:space:]]/,"",$3); print $3; exit}' Cargo.toml)"
VERSION="${VERSION#v}"
if [[ -n "${1:-}" ]]; then
    VERSION="${1#refs/tags/}"
    VERSION="${VERSION#v}"
fi
[[ -n "${VERSION}" ]] || { echo "ERRORE: versione non determinabile" >&2; exit 1; }

TAG="v${VERSION}"
URL="https://github.com/Loreexe/UniNote/archive/refs/tags/${TAG}.tar.gz"
TMP_FILE="$(mktemp)"
trap 'rm -f "${TMP_FILE}"' EXIT

command -v curl >/dev/null 2>&1 || { echo "ERRORE: curl non trovato" >&2; exit 1; }
echo "-> Download ${URL}"
curl -fsSL "${URL}" -o "${TMP_FILE}"
SHA256="$(sha256sum "${TMP_FILE}" | cut -d' ' -f1)"
echo "-> ${TAG} sha256=${SHA256}"

for pkgbuild in packaging/aur/uninote/PKGBUILD packaging/aur/PKGBUILD; do
    sed -i -E "s/^sha256sums=\(.*\)/sha256sums=('${SHA256}')/" "${pkgbuild}"
done
for srcinfo in packaging/aur/uninote/.SRCINFO packaging/aur/.SRCINFO; do
    sed -i -E "s/^([[:space:]]*sha256sums)[[:space:]]*=.*/\1 = ${SHA256}/" "${srcinfo}"
done

echo "-> Checksum AUR aggiornato per ${TAG}."
echo "   Ricordarsi di rigenerare .SRCINFO con makepkg --printsrcinfo se makepkg è disponibile."
