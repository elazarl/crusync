#!/bin/sh
set -eu

install_crusync() {
    if [ "$(uname -s)" != Darwin ]; then
        echo "This installer requires macOS." >&2
        exit 1
    fi

    version=v0.1.0
    sha256=da2337db2a9c2399b63bc037104aaf465a74aa0555a58ec1624d22b4eea339df
    dir="$HOME/.local/bin"
    mkdir -p "$dir"
    tmp=$(mktemp -d "$dir/.crusync.XXXXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    curl -fsSL --proto '=https' --retry 3 \
        "https://github.com/elazarl/crusync/releases/download/$version/crusync-macos" \
        -o "$tmp/crusync"
    actual=$(shasum -a 256 "$tmp/crusync")
    if [ "${actual%% *}" != "$sha256" ]; then
        echo "Checksum mismatch. Installation stopped." >&2
        exit 1
    fi
    chmod 755 "$tmp/crusync"
    "$tmp/crusync" --help >/dev/null
    mv -f "$tmp/crusync" "$dir/crusync"
    echo "Installed crusync $version in $dir"
    case ":$PATH:" in
        *":$dir:"*) ;;
        *) echo 'Add this line to ~/.zshrc and run it in your current shell'
           echo 'export PATH="$HOME/.local/bin:$PATH"' ;;
    esac
    echo 'Using Claude Code? Run crusync --claude-md in your GitLab repo to add instructions to CLAUDE.md.'
}

install_crusync
