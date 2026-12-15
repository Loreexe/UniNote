#!/usr/bin/env bash
set -euo pipefail

# Compila UniNote come AppImage portatile per Linux x86_64.
# Uso: scripts/build_appimage.sh [versione]
# Variabili opzionali:
#   APPIMAGETOOL=/percorso/appimagetool-x86_64.AppImage   (oppure AppRun estratto)
#   UNINOTE_SKIP_BUILD=1                                  (riusa target/release/uninote)

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${ROOT_DIR}/dist"
BUILD_DIR="${ROOT_DIR}/build/appimage"
TOOLS_DIR="${ROOT_DIR}/build/appimage-tools"
APP_ID="org.uninote.UniNote"
ARCH="x86_64"
APPIMAGETOOL_URL="${APPIMAGETOOL_URL:-https://github.com/AppImage/AppImageKit/releases/download/continuous/appimagetool-x86_64.AppImage}"
APPIMAGETOOL_SHA256="${APPIMAGETOOL_SHA256:-b90f4a8b18967545fda78a445b27680a1642f1ef9488ced28b65398f2be7add2}"

CARGO_VERSION="$(awk '/^\[workspace\.package\]/{f=1;next} /^\[/{f=0} f && /^version[[:space:]]*=/{gsub(/["[:space:]]/,"",$3); print $3; exit}' "${ROOT_DIR}/Cargo.toml")"
VERSION="${1:-${UNINOTE_VERSION:-${CARGO_VERSION}}}"
VERSION="${VERSION#v}"
if [[ -z "${VERSION}" ]]; then
    echo "ERRORE: impossibile determinare la versione da Cargo.toml" >&2
    exit 1
fi

DIST_NAME="uninote-v${VERSION}-linux-${ARCH}"
APP_DIR="${BUILD_DIR}/AppDir"
OUTPUT_FILE="${DIST_DIR}/${DIST_NAME}.AppImage"

echo "=== Compilazione AppImage UniNote v${VERSION} (${ARCH}) ==="
mkdir -p "${DIST_DIR}" "${BUILD_DIR}" "${TOOLS_DIR}"

# 1. Binario di release
if [[ "${UNINOTE_SKIP_BUILD:-0}" != "1" ]]; then
    echo "-> Compilazione binario release..."
    cargo build --release --locked --manifest-path "${ROOT_DIR}/Cargo.toml" -p uninote-app
fi
if [[ ! -x "${ROOT_DIR}/target/release/uninote" ]]; then
    echo "ERRORE: binario release non trovato in target/release/uninote" >&2
    exit 1
fi

# 2. Recupera appimagetool (eseguibile estratto, AppImage oppure download con SHA-256)
APPIMAGETOOL="${APPIMAGETOOL:-}"
if [[ -z "${APPIMAGETOOL}" ]]; then
    APPIMAGETOOL="${TOOLS_DIR}/appimagetool-${ARCH}.AppImage"
    if [[ ! -f "${APPIMAGETOOL}" ]]; then
        echo "-> Download appimagetool..."
        curl -fL --retry 3 -o "${APPIMAGETOOL}" "${APPIMAGETOOL_URL}"
        chmod +x "${APPIMAGETOOL}"
    fi
    echo "${APPIMAGETOOL_SHA256}  ${APPIMAGETOOL}" | sha256sum -c -
fi
if [[ ! -x "${APPIMAGETOOL}" ]]; then
    echo "ERRORE: appimagetool non eseguibile: ${APPIMAGETOOL}" >&2
    exit 1
fi

if [[ "${APPIMAGETOOL}" == *.AppImage ]]; then
    TOOL_EXTRACT_DIR="${TOOLS_DIR}/appimagetool-extracted"
    if [[ ! -x "${TOOL_EXTRACT_DIR}/squashfs-root/AppRun" ]]; then
        echo "-> Estrazione appimagetool..."
        rm -rf "${TOOL_EXTRACT_DIR}"
        mkdir -p "${TOOL_EXTRACT_DIR}"
        (cd "${TOOL_EXTRACT_DIR}" && "${APPIMAGETOOL}" --appimage-extract >/dev/null)
    fi
    APPIMAGETOOL_BIN="${TOOL_EXTRACT_DIR}/squashfs-root/AppRun"
else
    APPIMAGETOOL_BIN="${APPIMAGETOOL}"
fi
if [[ ! -x "${APPIMAGETOOL_BIN}" ]]; then
    echo "ERRORE: impossibile eseguire appimagetool (${APPIMAGETOOL_BIN})" >&2
    exit 1
fi

# 3. Prepara AppDir con binario e risorse FreeDesktop/XDG
echo "-> Preparazione AppDir..."
rm -rf "${APP_DIR}"
mkdir -p \
    "${APP_DIR}/usr/bin" \
    "${APP_DIR}/usr/lib" \
    "${APP_DIR}/usr/lib/gio/modules" \
    "${APP_DIR}/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders" \
    "${APP_DIR}/usr/share/applications" \
    "${APP_DIR}/usr/share/icons" \
    "${APP_DIR}/usr/share/metainfo" \
    "${APP_DIR}/usr/share/mime/packages" \
    "${APP_DIR}/usr/share/licenses/uninote" \
    "${APP_DIR}/usr/share/glib-2.0/schemas"

install -m 0755 "${ROOT_DIR}/target/release/uninote" "${APP_DIR}/usr/bin/uninote"
install -m 0644 "${ROOT_DIR}/data/${APP_ID}.desktop" "${APP_DIR}/${APP_ID}.desktop"
install -m 0644 "${ROOT_DIR}/data/${APP_ID}.desktop" "${APP_DIR}/usr/share/applications/${APP_ID}.desktop"
install -m 0644 "${ROOT_DIR}/data/${APP_ID}.metainfo.xml" "${APP_DIR}/usr/share/metainfo/${APP_ID}.metainfo.xml"
ln -sf "${APP_ID}.metainfo.xml" "${APP_DIR}/usr/share/metainfo/${APP_ID}.appdata.xml"
install -m 0644 "${ROOT_DIR}/data/${APP_ID}.xml" "${APP_DIR}/usr/share/mime/packages/${APP_ID}.xml"
install -m 0644 "${ROOT_DIR}/LICENSE" "${APP_DIR}/usr/share/licenses/uninote/LICENSE"
cp -a "${ROOT_DIR}/data/icons/hicolor" "${APP_DIR}/usr/share/icons/"
install -m 0644 "${ROOT_DIR}/data/icons/hicolor/512x512/apps/${APP_ID}.png" "${APP_DIR}/${APP_ID}.png"
ln -sf "${APP_ID}.png" "${APP_DIR}/.DirIcon"

# 4. Copia moduli GdkPixbuf, GIO e schemi GSettings
LOADER_DIR="$(pkg-config --variable=gdk_pixbuf_moduledir gdk-pixbuf-2.0 2>/dev/null || true)"
if [[ -z "${LOADER_DIR}" || ! -d "${LOADER_DIR}" ]]; then
    LOADER_DIR="$(find /usr/lib -type d -path '*/gdk-pixbuf-2.0/*/loaders' 2>/dev/null | head -n1 || true)"
fi
if [[ ! -d "${LOADER_DIR}" ]]; then
    echo "ERRORE: directory moduli GdkPixbuf non trovata" >&2
    exit 1
fi
cp -a "${LOADER_DIR}"/*.so "${APP_DIR}/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders/"

GIO_MODULE_DIR_SRC="$(pkg-config --variable=giomoduledir gio-2.0 2>/dev/null || true)"
if [[ -z "${GIO_MODULE_DIR_SRC}" || ! -d "${GIO_MODULE_DIR_SRC}" ]]; then
    GIO_MODULE_DIR_SRC="$(find /usr/lib -type d -path '*/gio/modules' 2>/dev/null | head -n1 || true)"
fi
if [[ -n "${GIO_MODULE_DIR_SRC}" && -d "${GIO_MODULE_DIR_SRC}" ]]; then
    cp -a "${GIO_MODULE_DIR_SRC}"/*.so "${APP_DIR}/usr/lib/gio/modules/" 2>/dev/null || true
fi

SCHEMA_DIR_SRC="$(pkg-config --variable=schemasdir gio-2.0 2>/dev/null || true)"
if [[ -z "${SCHEMA_DIR_SRC}" || ! -d "${SCHEMA_DIR_SRC}" ]]; then
    SCHEMA_DIR_SRC="/usr/share/glib-2.0/schemas"
fi
if [[ -d "${SCHEMA_DIR_SRC}" ]]; then
    cp "${SCHEMA_DIR_SRC}"/*.gschema.xml "${APP_DIR}/usr/share/glib-2.0/schemas/" 2>/dev/null || true
fi
if command -v glib-compile-schemas >/dev/null 2>&1 && [[ -d "${APP_DIR}/usr/share/glib-2.0/schemas" ]]; then
    glib-compile-schemas "${APP_DIR}/usr/share/glib-2.0/schemas" 2>/dev/null || true
fi

# Cache GdkPixbuf rigenerata a runtime da AppRun sostituendo @APPDIR@ con il mount corrente.
GDK_PIXBUF_QUERY="${GDK_PIXBUF_QUERY:-$(command -v gdk-pixbuf-query-loaders 2>/dev/null || true)}"
if [[ -z "${GDK_PIXBUF_QUERY}" ]]; then
    GDK_PIXBUF_QUERY="$(find /usr/lib -type f -name 'gdk-pixbuf-query-loaders' 2>/dev/null | head -n1 || true)"
fi
if [[ -n "${GDK_PIXBUF_QUERY}" && -x "${GDK_PIXBUF_QUERY}" ]]; then
    "${GDK_PIXBUF_QUERY}" "${APP_DIR}"/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders/*.so \
        | sed "s|${APP_DIR}|@APPDIR@|g" \
        > "${APP_DIR}/usr/lib/gdk-pixbuf-2.0/loaders.cache.in"
else
    echo "ERRORE: gdk-pixbuf-query-loaders non trovato" >&2
    exit 1
fi

# 5. Bundling delle librerie condivise (con excludelist AppImage standard)
is_excluded_lib() {
    case "$1" in
        ld-linux*.so.*|libanl.so.*|libBrokenLocale.so.*|libcidn.so.*|libc.so.*|libdl.so.*|libm.so.*|libmvec.so.*|\
        libnss_*.so.*|libpthread.so.*|libresolv.so.*|librt.so.*|libthread_db.so.*|libutil.so.*|\
        libstdc++.so.*|libgcc_s.so.*|libGL.so.*|libEGL.so.*|libGLdispatch.so.*|libGLX.so.*|libOpenGL.so.*|\
        libdrm.so.*|libglapi.so.*|libgbm.so.*|libxcb.so.*|libxcb-dri*.so.*|libX11.so.*|libX11-xcb.so.*|\
        libwayland-client.so.*|libasound.so.*|libfontconfig.so.*|libfreetype.so.*|libharfbuzz.so.*|\
        libcom_err.so.*|libexpat.so.*|libgpg-error.so.*|libICE.so.*|libSM.so.*|libusb-1.0.so.*|libuuid.so.*|\
        libz.so.*|libjack.so.*|libpipewire-0.3.so.*|libfribidi.so.*|libgmp.so.*)
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

declare -A BUNDLED_LIBS=()
add_dependencies_of() {
    local elf="$1"
    local soname lib_path
    while read -r soname lib_path; do
        [[ -n "${soname}" && -n "${lib_path}" ]] || continue
        if is_excluded_lib "${soname}"; then
            continue
        fi
        if [[ -z "${BUNDLED_LIBS[${soname}]:-}" ]]; then
            BUNDLED_LIBS["${soname}"]="${lib_path}"
        fi
    done < <(ldd "${elf}" 2>/dev/null | awk '/=> \// {print $1, $3}')
}

echo "-> Raccolta dipendenze runtime..."
add_dependencies_of "${APP_DIR}/usr/bin/uninote"
for plugin in "${APP_DIR}"/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders/*.so \
              "${APP_DIR}"/usr/lib/gio/modules/*.so; do
    [[ -f "${plugin}" ]] || continue
    add_dependencies_of "${plugin}"
done

for soname in "${!BUNDLED_LIBS[@]}"; do
    install -m 0755 "${BUNDLED_LIBS[${soname}]}" "${APP_DIR}/usr/lib/${soname}"
done
echo "   Librerie incluse: ${#BUNDLED_LIBS[@]}"

# 6. AppRun
cat > "${APP_DIR}/AppRun" << 'EOF'
#!/bin/sh
set -eu

if [ -z "${APPDIR:-}" ]; then
    APPDIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
fi
export APPDIR
export PATH="$APPDIR/usr/bin:$PATH"
export LD_LIBRARY_PATH="$APPDIR/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

if [ -n "${XDG_DATA_DIRS:-}" ]; then
    export XDG_DATA_DIRS="$APPDIR/usr/share:$XDG_DATA_DIRS"
else
    export XDG_DATA_DIRS="$APPDIR/usr/share:/usr/local/share:/usr/share"
fi
export GSETTINGS_SCHEMA_DIR="$APPDIR/usr/share/glib-2.0/schemas"
export GIO_MODULE_DIR="$APPDIR/usr/lib/gio/modules"

cache_dir="${XDG_CACHE_HOME:-${HOME:-/tmp}/.cache}/uninote"
if ! mkdir -p "${cache_dir}" 2>/dev/null; then
    cache_dir="${TMPDIR:-/tmp}/uninote-$(id -u 2>/dev/null || echo 0)"
    mkdir -p "${cache_dir}"
fi
pixbuf_cache="${cache_dir}/gdk-pixbuf-loaders.cache"
loaders_dir="$APPDIR/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders"
if [ ! -f "${pixbuf_cache}" ] || ! grep -qF "${loaders_dir}" "${pixbuf_cache}" 2>/dev/null; then
    if sed "s|@APPDIR@|${APPDIR}|g" "$APPDIR/usr/lib/gdk-pixbuf-2.0/loaders.cache.in" > "${pixbuf_cache}.tmp" 2>/dev/null; then
        mv -f "${pixbuf_cache}.tmp" "${pixbuf_cache}" || true
    fi
fi
if [ -f "${pixbuf_cache}" ]; then
    export GDK_PIXBUF_MODULE_FILE="${pixbuf_cache}"
fi

exec "$APPDIR/usr/bin/uninote" "$@"
EOF
chmod 0755 "${APP_DIR}/AppRun"

# 7. Generazione AppImage e checksum
echo "-> Generazione AppImage..."
rm -f "${OUTPUT_FILE}" "${OUTPUT_FILE}.sha256"
(
    cd "${BUILD_DIR}"
    ARCH="${ARCH}" "${APPIMAGETOOL_BIN}" "${APP_DIR}" "${OUTPUT_FILE}"
)
(
    cd "${DIST_DIR}"
    sha256sum "$(basename "${OUTPUT_FILE}")" > "$(basename "${OUTPUT_FILE}").sha256"
)

echo "=== AppImage generato con successo! ==="
echo "File: ${OUTPUT_FILE}"
echo "Checksum: ${OUTPUT_FILE}.sha256"
