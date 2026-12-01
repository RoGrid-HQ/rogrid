#!/usr/bin/env sh
set -eu

REPO="RoGrid-HQ/rogrid"
INSTALL_DIR="${ROGRID_INSTALL_DIR:-$HOME/.local/bin}"

detect_os() {
    case "$(uname -s)" in
        Linux*)  echo "linux" ;;
        Darwin*) echo "macos" ;;
        *)
            echo "Unsupported OS: $(uname -s). Use scripts/install.ps1 on Windows." >&2
            exit 1
            ;;
    esac
}

detect_arch() {
    case "$(uname -m)" in
        x86_64|amd64)   echo "x86_64" ;;
        arm64|aarch64)  echo "aarch64" ;;
        *)
            echo "Unsupported architecture: $(uname -m)" >&2
            exit 1
            ;;
    esac
}

require_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "Error: required command '$1' not found in PATH." >&2
        exit 1
    fi
}

require_cmd curl
require_cmd unzip

OS="$(detect_os)"
ARCH="$(detect_arch)"

if [ "$OS" = "linux" ] && [ "$ARCH" != "x86_64" ]; then
    echo "Prebuilt Linux binaries are currently available for x86_64. Install via: cargo install rogrid" >&2
    exit 1
fi

if [ -n "${ROGRID_VERSION:-}" ]; then
    VERSION="${ROGRID_VERSION#v}"
else
    TAG="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
        | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n 1)"
    if [ -z "$TAG" ]; then
        echo "Error: could not determine latest RoGrid release version." >&2
        exit 1
    fi
    VERSION="${TAG#v}"
fi

ASSET="rogrid-${VERSION}-${OS}-${ARCH}.zip"
BASE_URL="https://github.com/${REPO}/releases/download/v${VERSION}"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Downloading RoGrid v${VERSION} (${OS}-${ARCH})..."
curl -fsSL "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}"

if curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt" 2>/dev/null; then
    EXPECTED="$(grep " ${ASSET}\$" "${TMP_DIR}/SHA256SUMS.txt" | awk '{print $1}' || true)"
    if [ -n "$EXPECTED" ]; then
        if command -v sha256sum >/dev/null 2>&1; then
            ACTUAL="$(sha256sum "${TMP_DIR}/${ASSET}" | awk '{print $1}')"
        elif command -v shasum >/dev/null 2>&1; then
            ACTUAL="$(shasum -a 256 "${TMP_DIR}/${ASSET}" | awk '{print $1}')"
        else
            ACTUAL=""
        fi
        if [ -n "$ACTUAL" ] && [ "$ACTUAL" != "$EXPECTED" ]; then
            echo "Error: SHA-256 checksum mismatch for ${ASSET}!" >&2
            exit 1
        fi
    fi
fi

mkdir -p "$INSTALL_DIR"
unzip -o -q "${TMP_DIR}/${ASSET}" -d "$INSTALL_DIR"
chmod +x "${INSTALL_DIR}/rogrid"

echo "Installed rogrid v${VERSION} to ${INSTALL_DIR}/rogrid"
case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        echo ""
        echo "Add ${INSTALL_DIR} to your PATH to run 'rogrid' from anywhere:"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac
