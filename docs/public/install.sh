#!/bin/sh
# Dream Installer for Linux & macOS (POSIX sh — works with bash, zsh, fish, dash)
# Usage:
#   curl -fsSL https://magi8101.github.io/Dream/install.sh | sh
#   curl -fsSL https://magi8101.github.io/Dream/install.sh | sh -s -- --version v0.5.1
#   curl -fsSL https://magi8101.github.io/Dream/install.sh | sh -s -- --uninstall
#
# Environment overrides:
#   DREAM_VERSION=v0.5.1           Install a specific release tag (default: latest)
#   DREAM_INSTALL_DIR=~/.local/bin Override destination directory
#   DREAM_NO_MODIFY_PATH=1         Skip modifying shell profile files

set -eu

REPO="magi8101/Dream"
INSTALL_DIR="${DREAM_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${DREAM_VERSION:-}"
NO_MODIFY_PATH="${DREAM_NO_MODIFY_PATH:-0}"
UNINSTALL=0

while [ $# -gt 0 ]; do
  case "$1" in
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    --version)
      if [ $# -lt 2 ]; then
        printf 'dream installer: --version requires a tag (e.g. v0.5.1)\n' >&2
        exit 2
      fi
      VERSION="$2"
      shift 2
      ;;
    --dir)
      if [ $# -lt 2 ]; then
        printf 'dream installer: --dir requires a directory path\n' >&2
        exit 2
      fi
      INSTALL_DIR="$2"
      shift 2
      ;;
    --no-modify-path)
      NO_MODIFY_PATH=1
      shift
      ;;
    -h|--help)
      cat <<'EOF'
Dream Installer (Linux & macOS)

USAGE:
  install.sh [--version <tag>] [--dir <path>] [--no-modify-path] [--uninstall]

Installs the unified `dream` binary (GPUI desktop IDE + embedded `dream -nw` TUI),
verifies its SHA-256 checksum against SHA256SUMS.txt, and adds ~/.local/bin to your
shell PATH (bash, zsh, fish, or sh) if not already present.
EOF
      exit 0
      ;;
    *)
      printf 'dream installer: unknown option: %s\n' "$1" >&2
      exit 2
      ;;
  esac
done

if [ "$UNINSTALL" -eq 1 ]; then
  if [ -x "$INSTALL_DIR/dream" ]; then
    "$INSTALL_DIR/dream" --uninstall-desktop >/dev/null 2>&1 || true
  fi
  rm -f "$INSTALL_DIR/dream"
  rm -f "$HOME/.local/share/applications/dream.desktop"
  rm -f "$HOME/.local/share/icons/hicolor/scalable/apps/dream.svg"
  rm -f "$HOME/.local/share/kio/servicemenus/dream.desktop"
  rm -f "$HOME/.local/share/nautilus/scripts/Open with Dream"
  rm -rf "$HOME/Applications/Dream.app" "$HOME/Library/Services/Open with Dream.workflow"
  printf 'Removed %s/dream and desktop integration\n' "$INSTALL_DIR"
  exit 0
fi

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    printf 'dream installer: required command not found: %s\n' "$1" >&2
    exit 1
  fi
}

need_cmd curl
need_cmd uname

OS_RAW="$(uname -s)"
ARCH_RAW="$(uname -m)"

case "$OS_RAW" in
  Linux)  OS="linux" ;;
  Darwin) OS="macos" ;;
  *)
    printf 'dream installer: unsupported OS: %s\n' "$OS_RAW" >&2
    exit 1
    ;;
esac

case "$ARCH_RAW" in
  x86_64|amd64)  ARCH="x86_64" ;;
  arm64|aarch64) ARCH="aarch64" ;;
  *)
    printf 'dream installer: unsupported architecture: %s\n' "$ARCH_RAW" >&2
    exit 1
    ;;
esac

if [ "$OS" = "linux" ] && [ "$ARCH" != "x86_64" ]; then
  printf 'dream installer: prebuilt Linux binaries currently target x86_64 (found %s).\n' "$ARCH_RAW" >&2
  printf 'Build from source: cargo build --release --manifest-path crates/dream-ui/Cargo.toml\n' >&2
  exit 1
fi

if [ -z "$VERSION" ]; then
  printf 'Resolving latest Dream release...\n'
  EFFECTIVE_URL="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
  VERSION="${EFFECTIVE_URL##*/}"
fi

# Strictly validate tag format (prevents path traversal or malformed release tags)
if ! printf '%s' "$VERSION" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'; then
  printf 'dream installer: invalid release tag (expected vX.Y.Z, got: %s)\n' "$VERSION" >&2
  exit 2
fi

ASSET="dream-${VERSION}-${ARCH}-${OS}"
BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"

TMP_DIR="$(mktemp -d 2>/dev/null || mktemp -d -t dream-install)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

printf 'Downloading %s...\n' "$ASSET"
curl -fL --proto '=https' --tlsv1.2 --progress-bar "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}"
curl -fsSL --proto '=https' --tlsv1.2 "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

EXPECTED_SHA="$(awk -v target="$ASSET" '$2 == target || $2 == "*" target { print $1; exit }' "${TMP_DIR}/SHA256SUMS.txt")"
if [ -z "$EXPECTED_SHA" ]; then
  printf 'dream installer: %s not found in SHA256SUMS.txt\n' "$ASSET" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_SHA="$(sha256sum "${TMP_DIR}/${ASSET}" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL_SHA="$(shasum -a 256 "${TMP_DIR}/${ASSET}" | awk '{ print $1 }')"
else
  printf 'dream installer: neither sha256sum nor shasum found to verify download\n' >&2
  exit 1
fi

if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  printf 'dream installer: SHA-256 mismatch!\n  expected: %s\n  actual:   %s\n' "$EXPECTED_SHA" "$ACTUAL_SHA" >&2
  exit 1
fi
printf 'Verified SHA-256: %s\n' "$ACTUAL_SHA"

mkdir -p "$INSTALL_DIR"
chmod 0755 "${TMP_DIR}/${ASSET}"
mv -f "${TMP_DIR}/${ASSET}" "${INSTALL_DIR}/dream"

# Register user-scoped desktop launcher, icon & "Open with Dream" (auto-skips on headless SSH)
"${INSTALL_DIR}/dream" --install-desktop >/dev/null 2>&1 || true

# Add INSTALL_DIR to shell PATH idempotently when not already on PATH
append_path_line() {
  rc_file="$1"
  line="$2"
  mkdir -p "$(dirname "$rc_file")"
  if [ -f "$rc_file" ] && grep -F "$INSTALL_DIR" "$rc_file" >/dev/null 2>&1; then
    return 0
  fi
  printf '\n# Added by Dream installer\n%s\n' "$line" >> "$rc_file"
  printf 'Updated %s\n' "$rc_file"
}

PATH_UPDATED=0
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*)
    ;;
  *)
    if [ "$NO_MODIFY_PATH" != "1" ]; then
      USER_SHELL="$(basename "${SHELL:-sh}")"
      POSIX_LINE="export PATH=\"${INSTALL_DIR}:\$PATH\""
      case "$USER_SHELL" in
        bash)
          append_path_line "$HOME/.bashrc" "$POSIX_LINE"
          if [ "$OS" = "macos" ] || [ -f "$HOME/.bash_profile" ]; then
            append_path_line "$HOME/.bash_profile" "$POSIX_LINE"
          fi
          PATH_UPDATED=1
          ;;
        zsh)
          append_path_line "${ZDOTDIR:-$HOME}/.zshrc" "$POSIX_LINE"
          PATH_UPDATED=1
          ;;
        fish)
          append_path_line "$HOME/.config/fish/config.fish" "fish_add_path \"${INSTALL_DIR}\""
          PATH_UPDATED=1
          ;;
        *)
          append_path_line "$HOME/.profile" "$POSIX_LINE"
          PATH_UPDATED=1
          ;;
      esac
    fi
    ;;
esac

printf '\nInstalled Dream to %s/dream\n' "$INSTALL_DIR"
"${INSTALL_DIR}/dream" --version || true

if [ "$PATH_UPDATED" -eq 1 ]; then
  printf '\nRestart your terminal (or run: export PATH="%s:$PATH") then run:\n' "$INSTALL_DIR"
else
  printf '\nRun anywhere:\n'
fi
printf '  dream .            # Open desktop IDE\n'
printf '  dream -nw README   # Open terminal editor\n'
printf '  dream --update     # Self-update the unified binary anytime\n'
