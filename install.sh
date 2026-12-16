#!/bin/sh
# KindCord installer for Linux and macOS.
#
# KindCord is a modified version of Vencord, rewritten in Rust, that works with
# Discord Phoenix (the Rust client) and Discord Electron.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/REFLEX60FPSMOBILE/KindCord/main/install.sh | sh
#   sh install.sh                  Install or update (latest GitHub release, else build from source)
#   sh install.sh --local          Install the build from this checkout (builds it if needed)
#   sh install.sh --from-source    Build from the GitHub repository and install
#   sh install.sh --status         Show what is installed
#   sh install.sh --uninstall      Remove KindCord (keeps settings and history)
#   sh install.sh --uninstall --purge   Also remove settings and history
#
# Options:
#   --no-desktop     Do not create application menu launchers
#   --help           Show this help
#
# Environment:
#   KINDCORD_INSTALL_DIR   install directory (default: ~/.local/opt/kindcord)
#   KINDCORD_BIN_DIR       directory of the `kindcord` command link (default: ~/.local/bin)
#   KINDCORD_REPO          GitHub repository (default: REFLEX60FPSMOBILE/KindCord)
#   KINDCORD_VERSION       release tag to download (default: latest release)

set -eu

REPO="${KINDCORD_REPO:-REFLEX60FPSMOBILE/KindCord}"
INSTALL_DIR="${KINDCORD_INSTALL_DIR:-$HOME/.local/opt/kindcord}"
BIN_DIR="${KINDCORD_BIN_DIR:-$HOME/.local/bin}"
BIN_LINK="$BIN_DIR/kindcord"
DESKTOP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
ICON_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/kindcord"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/kindcord"

MODE="install"
LOCAL=0
FROM_SOURCE=0
PURGE=0
NO_DESKTOP=0
OS_NAME="$(uname -s 2>/dev/null || echo unknown)"

SCRIPT_DIR=""
if [ -n "${0:-}" ] && [ -f "$0" ]; then
    SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
fi

log() {
    printf '[kindcord] %s\n' "$*"
}

fail() {
    printf '[kindcord] erreur : %s\n' "$*" >&2
    exit 1
}

usage() {
    sed -n '2,27p' "$0" 2>/dev/null | sed 's/^# \{0,1\}//' || cat <<'EOF'
KindCord installer. Options: --local, --from-source, --status, --uninstall, --purge, --no-desktop, --help
EOF
}

have() {
    command -v "$1" >/dev/null 2>&1
}

fetch() {
    # fetch <url> <destination>
    if have curl; then
        curl -fsSL "$1" -o "$2"
    elif have wget; then
        wget -qO "$2" "$1"
    else
        return 1
    fi
}

detect_target() {
    TARGET=""
    case "$OS_NAME" in
        Linux) os_part="linux" ;;
        Darwin) os_part="macos" ;;
        *) return 0 ;;
    esac
    arch="$(uname -m 2>/dev/null || echo unknown)"
    case "$arch" in
        x86_64|amd64) arch_part="x86_64" ;;
        aarch64|arm64) arch_part="aarch64" ;;
        *) return 0 ;;
    esac
    TARGET="$os_part-$arch_part"
}

show_status() {
    if [ -x "$INSTALL_DIR/bin/kindcord" ]; then
        log "KindCord est installé dans $INSTALL_DIR"
        "$INSTALL_DIR/bin/kindcord" --version 2>/dev/null || true
        if [ -e "$BIN_LINK" ]; then
            log "Commande : $BIN_LINK"
        else
            log "Commande : absente ($BIN_LINK)"
        fi
        if [ -f "$INSTALL_DIR/lib/libkindcord_inject.so" ]; then
            log "Pont clavier natif : $INSTALL_DIR/lib/libkindcord_inject.so"
        fi
        if [ -f "$DESKTOP_DIR/kindcord-phoenix.desktop" ]; then
            log "Lanceur Phoenix : $DESKTOP_DIR/kindcord-phoenix.desktop"
        fi
        if [ -f "$DESKTOP_DIR/kindcord-discord.desktop" ]; then
            log "Lanceur Discord : $DESKTOP_DIR/kindcord-discord.desktop"
        fi
        if [ -d "$CONFIG_DIR" ] || [ -d "$DATA_DIR" ]; then
            log "Réglages : $CONFIG_DIR/settings.json"
            log "Historique : $DATA_DIR/plugins/MessageLogger/messages.jsonl"
        fi
    else
        log "KindCord n'est pas installé (aucun binaire dans $INSTALL_DIR)."
    fi
}

uninstall() {
    rm -rf "$INSTALL_DIR"
    if [ -L "$BIN_LINK" ] || [ -f "$BIN_LINK" ]; then
        rm -f "$BIN_LINK"
    fi
    rm -f "$DESKTOP_DIR/kindcord-phoenix.desktop" \
          "$DESKTOP_DIR/kindcord-discord.desktop" \
          "$ICON_DIR/kindcord.svg"
    log "KindCord désinstallé de $INSTALL_DIR."
    if [ "$PURGE" = 1 ]; then
        rm -rf "$CONFIG_DIR" "$DATA_DIR"
        log "Réglages et historique supprimés ($CONFIG_DIR, $DATA_DIR)."
    else
        log "Réglages et historique conservés ($CONFIG_DIR, $DATA_DIR)."
        log "Utilisez --uninstall --purge pour tout supprimer."
    fi
}

build_from_source() {
    # build_from_source <source dir>
    src="$1"
    have cargo || fail "Rust (cargo) est requis pour compiler depuis les sources. Installez-le depuis https://rustup.rs puis relancez."
    log "Compilation de KindCord depuis les sources (quelques minutes)…"
    (cd "$src" && cargo build --release) || fail "la compilation a échoué."
    [ -f "$src/target/release/kindcord" ] || fail "binaire kindcord introuvable après compilation."
    [ -f "$src/target/release/libkindcord_inject.so" ] || fail "libkindcord_inject.so introuvable après compilation (Linux requis pour le pont clavier)."
    cp "$src/target/release/kindcord" "$STAGE/bin/kindcord"
    cp "$src/target/release/libkindcord_inject.so" "$STAGE/lib/libkindcord_inject.so"
    if [ -f "$src/assets/kindcord.svg" ]; then
        cp "$src/assets/kindcord.svg" "$STAGE/share/kindcord.svg"
    fi
}

prepare_source_and_build() {
    if [ -n "$SCRIPT_DIR" ] && [ -f "$SCRIPT_DIR/Cargo.toml" ] && [ -d "$SCRIPT_DIR/crates" ]; then
        build_from_source "$SCRIPT_DIR"
        return
    fi
    have git || fail "git est requis pour compiler depuis les sources (ou installez une version publiée)."
    log "Téléchargement des sources depuis https://github.com/$REPO.git"
    git clone --depth 1 "https://github.com/$REPO.git" "$WORK_DIR/src" >/dev/null 2>&1 \
        || fail "clonage du dépôt impossible."
    build_from_source "$WORK_DIR/src"
}

prepare_stage() {
    detect_target
    if [ "$LOCAL" = 1 ]; then
        if [ -z "$SCRIPT_DIR" ] || [ ! -f "$SCRIPT_DIR/Cargo.toml" ]; then
            fail "--local doit être lancé depuis le dossier du projet KindCord (sh ./install.sh --local)."
        fi
        build_from_source "$SCRIPT_DIR"
        return
    fi

    if [ "$FROM_SOURCE" = 0 ] && [ -n "$TARGET" ]; then
        if [ -n "${KINDCORD_VERSION:-}" ]; then
            base="https://github.com/$REPO/releases/download/$KINDCORD_VERSION"
        else
            base="https://github.com/$REPO/releases/latest/download"
        fi
        url="$base/kindcord-$TARGET.tar.gz"
        log "Téléchargement de $url"
        if fetch "$url" "$WORK_DIR/archive.tar.gz" 2>/dev/null; then
            mkdir -p "$WORK_DIR/extract"
            if tar -xzf "$WORK_DIR/archive.tar.gz" -C "$WORK_DIR/extract" \
                && [ -f "$WORK_DIR/extract/bin/kindcord" ] \
                && [ -f "$WORK_DIR/extract/lib/libkindcord_inject.so" ]; then
                cp -R "$WORK_DIR/extract/." "$STAGE/"
                log "Version téléchargée ($TARGET)."
                return
            fi
            log "Archive de version invalide ; compilation depuis les sources."
        else
            log "Aucune version publiée pour ${TARGET} ; compilation depuis les sources."
        fi
    fi

    prepare_source_and_build
}

write_desktop_entry() {
    # write_desktop_entry <file name> <label> <extra args for `run`>
    target="$DESKTOP_DIR/$1"
    label="$2"
    extra="$3"
    cat > "$target.new" <<EOF
[Desktop Entry]
Type=Application
Name=$label
Comment=Discord avec les plugins KindCord (compatible Phoenix et Electron)
Exec="$INSTALL_DIR/bin/kindcord" run $extra
Icon=kindcord
Terminal=false
Categories=Network;InstantMessaging;
StartupNotify=true
EOF
    mv -f "$target.new" "$target"
}

install_payload() {
    [ -f "$STAGE/bin/kindcord" ] || fail "binaire kindcord manquant dans la préparation."
    [ -f "$STAGE/lib/libkindcord_inject.so" ] || fail "libkindcord_inject.so manquant dans la préparation."

    mkdir -p "$INSTALL_DIR/bin" "$INSTALL_DIR/lib" "$INSTALL_DIR/share"
    cp "$STAGE/bin/kindcord" "$INSTALL_DIR/bin/.kindcord.new"
    chmod 755 "$INSTALL_DIR/bin/.kindcord.new"
    mv -f "$INSTALL_DIR/bin/.kindcord.new" "$INSTALL_DIR/bin/kindcord"

    cp "$STAGE/lib/libkindcord_inject.so" "$INSTALL_DIR/lib/.libkindcord_inject.so.new"
    chmod 755 "$INSTALL_DIR/lib/.libkindcord_inject.so.new"
    mv -f "$INSTALL_DIR/lib/.libkindcord_inject.so.new" "$INSTALL_DIR/lib/libkindcord_inject.so"

    if [ -f "$STAGE/share/kindcord.svg" ]; then
        cp "$STAGE/share/kindcord.svg" "$INSTALL_DIR/share/kindcord.svg"
        mkdir -p "$ICON_DIR"
        cp "$STAGE/share/kindcord.svg" "$ICON_DIR/kindcord.svg"
    fi

    mkdir -p "$BIN_DIR"
    ln -sfn "$INSTALL_DIR/bin/kindcord" "$BIN_LINK"

    if [ "$NO_DESKTOP" = 0 ] && [ "$OS_NAME" = "Linux" ]; then
        mkdir -p "$DESKTOP_DIR"
        write_desktop_entry "kindcord-phoenix.desktop" "Discord Phoenix (KindCord)" "--kind phoenix"
        write_desktop_entry "kindcord-discord.desktop" "Discord (KindCord)" "--kind electron"
    fi

    log "KindCord installé dans $INSTALL_DIR"
    log "Commande : $BIN_LINK (ajoutez $BIN_DIR à votre PATH s'il n'y est pas déjà)."
    case ":$PATH:" in
        *":$BIN_DIR:"*) ;;
        *) log "Attention : $BIN_DIR n'est pas dans le PATH de cette session." ;;
    esac
    if [ "$OS_NAME" = "Linux" ] && [ "$NO_DESKTOP" = 0 ]; then
        log "Lanceurs ajoutés au menu d'applications : « Discord Phoenix (KindCord) » et « Discord (KindCord) »."
    fi
    log "Premier lancement : « kindcord run » (la CA locale est créée automatiquement)."
}

parse_args() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --local) LOCAL=1 ;;
            --from-source) FROM_SOURCE=1 ;;
            --uninstall) MODE="uninstall" ;;
            --status) MODE="status" ;;
            --purge) PURGE=1 ;;
            --no-desktop) NO_DESKTOP=1 ;;
            -h|--help) usage; exit 0 ;;
            *) fail "option inconnue : $1 (utilisez --help)." ;;
        esac
        shift
    done
    if [ "$PURGE" = 1 ] && [ "$MODE" != "uninstall" ]; then
        fail "--purge s'utilise avec --uninstall."
    fi
    if [ "$LOCAL" = 1 ] && [ "$FROM_SOURCE" = 1 ]; then
        fail "--local et --from-source ne se combinent pas."
    fi
}

main() {
    parse_args "$@"
    case "$MODE" in
        uninstall)
            uninstall
            exit 0
            ;;
        status)
            show_status
            exit 0
            ;;
    esac

    WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/kindcord-install.XXXXXX")" || fail "impossible de créer un dossier temporaire."
    STAGE="$WORK_DIR/stage"
    mkdir -p "$STAGE/bin" "$STAGE/lib" "$STAGE/share"
    trap 'rm -rf "$WORK_DIR"' 0 1 2 3 15

    prepare_stage
    install_payload
}

main "$@"
