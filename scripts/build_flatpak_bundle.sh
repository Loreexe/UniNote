#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${ROOT_DIR}/dist"
MANIFEST="${ROOT_DIR}/packaging/flatpak/org.uninote.UniNote.yaml"
APP_ID="org.uninote.UniNote"
BUILD_DIR="${ROOT_DIR}/build/flatpak-build"
REPO_DIR="${ROOT_DIR}/build/flatpak-repo"
BUNDLE_FILE="${DIST_DIR}/${APP_ID}.flatpak"
# Stato/cache di flatpak-builder fuori dal repository: evita che decine di
# migliaia di file temporanei finiscano nella cartella sincronizzata da Nextcloud.
STATE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/uninote-flatpak"

echo "=== Compilazione Bundle Flatpak UniNote (${APP_ID}) ==="
mkdir -p "${DIST_DIR}" "${BUILD_DIR}" "${REPO_DIR}" "${STATE_DIR}"

# Verifica presenza flatpak-builder
if ! command -v flatpak-builder >/dev/null 2>&1; then
    echo "ERRORE: flatpak-builder non trovato. Installalo con: sudo pacman -S flatpak-builder"
    exit 1
fi

# Verifica o installa runtime/sdk GNOME se mancante
if ! flatpak info org.gnome.Sdk//47 >/dev/null 2>&1 && ! flatpak info --user org.gnome.Sdk//47 >/dev/null 2>&1; then
    echo "-> Rilevato SDK GNOME 47 mancante. Tentativo di installazione da Flathub..."
    flatpak install --user -y flathub org.gnome.Platform//47 org.gnome.Sdk//47 || {
        echo "AVVISO: Impossibile scaricare SDK GNOME 47. Se hai una versione diversa, aggiorna il manifest."
    }
fi

echo "-> Compilazione Flatpak tramite flatpak-builder..."
flatpak-builder --force-clean --user --disable-rofiles-fuse \
    --state-dir="${STATE_DIR}" \
    --repo="${REPO_DIR}" \
    "${BUILD_DIR}" \
    "${MANIFEST}"

echo "-> Generazione bundle standalone .flatpak..."
# --runtime-repo rende il bundle autosufficiente: flatpak install recupera il
# runtime GNOME 47 dal remoto Flathub configurato senza passaggi manuali.
flatpak build-bundle \
    --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo \
    "${REPO_DIR}" "${BUNDLE_FILE}" "${APP_ID}"

echo "=== Bundle Flatpak generato con successo! ==="
echo "File: ${BUNDLE_FILE}"
echo "Puoi testarlo o installarlo con: flatpak install --user ${BUNDLE_FILE}"
