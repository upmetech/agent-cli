#!/bin/sh
# Keep the call at the end so a partial download cannot start installation.
install_agent_cli() (
    set -eu
    umask 077
    case "$(uname -s)-$(uname -m)" in
        Darwin-arm64) asset=agent-cli-darwin-arm64 ;;
        Linux-x86_64) asset=agent-cli-linux-amd64 ;;
        *) echo "Supported platforms: macOS ARM64 and Linux x86_64" >&2; exit 1 ;;
    esac
    case ${HOME:-} in
        /*) bin="$HOME/.local/bin" ;;
        *) echo "Set HOME to an absolute path" >&2; exit 1 ;;
    esac
    target="$bin/agent-cli"
    if [ -L "$target" ] || { [ -e "$target" ] && [ ! -f "$target" ]; }; then
        echo "Expected a regular file at $target" >&2
        exit 1
    fi
    mkdir -p "$bin"
    stage=$(mktemp -d "$bin/.agent-cli.XXXXXXXX")
    trap 'rm -rf "$stage"' EXIT
    trap 'exit 1' HUP INT TERM
    base=https://github.com/upmetech/agent-cli/releases/latest/download
    for file in checksums.txt "$asset"; do
        curl -q --proto '=https' --proto-redir '=https' -fsSL --retry 3 \
            -o "$stage/$file" "$base/$file"
    done
    expected=$(awk -v name="$asset" '$2 == name { count++; hash=$1 }
        END { if (count==1 && length(hash)==64 && hash ~ /^[0-9a-f]+$/) print hash }' "$stage/checksums.txt")
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum <"$stage/$asset")
    else
        actual=$(shasum -a 256 <"$stage/$asset")
    fi
    if [ -z "$expected" ] || [ "${actual%% *}" != "$expected" ]; then
        echo "Missing, duplicate or incorrect SHA-256 for $asset" >&2
        exit 1
    fi
    chmod 755 "$stage/$asset"
    mv -f "$stage/$asset" "$target"
    echo "Installed $target"
    case ":$PATH:" in
        *":$bin:"*) ;;
        *) echo 'Add to your shell profile: export PATH="$HOME/.local/bin:$PATH"' ;;
    esac
)
install_agent_cli
