#!/bin/sh
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home with spaces" FIXTURES="$tmp/assets"
mkdir -p "$tmp/bin" "$FIXTURES"
export PATH="$tmp/bin:$PATH"

cat >"$tmp/bin/uname" <<'SCRIPT'
#!/bin/sh
case "$1" in
  -s) echo "$SYSTEM" ;;
  -m) echo "$CPU" ;;
  *) exit 1 ;;
esac
SCRIPT
cat >"$tmp/bin/curl" <<'SCRIPT'
#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output) output=$2; shift ;;
    https://github.com/upmetech/agent-cli/releases/latest/download/*) asset=${1##*/} ;;
  esac
  shift
done
cp "$FIXTURES/$asset" "$output"
SCRIPT
chmod +x "$tmp/bin/"*
darwin=agent-cli-darwin-arm64
linux=agent-cli-linux-amd64
echo mac >"$FIXTURES/$darwin"
echo linux >"$FIXTURES/$linux"
(cd "$FIXTURES" && shasum -a 256 "$darwin" "$linux" >checksums.txt)
target="$HOME/.local/bin/agent-cli"
export SYSTEM=Darwin CPU=arm64
sh <install.sh
test -x "$target"
cmp "$target" "$FIXTURES/$darwin"
export SYSTEM=Linux CPU=x86_64
sh <install.sh
cmp "$target" "$FIXTURES/$linux"
cp "$target" "$tmp/original"
reject() {
    if sh <install.sh 2>"$tmp/error"; then echo "Unexpected install success" >&2; exit 1; fi
    cmp "$target" "$tmp/original"
}
CPU=aarch64 reject
cp "$FIXTURES/checksums.txt" "$tmp/sums"
cat "$tmp/sums" >>"$FIXTURES/checksums.txt"
reject
head -n 1 "$tmp/sums" >"$FIXTURES/checksums.txt"
reject
cp "$tmp/sums" "$FIXTURES/checksums.txt"
echo corrupt >"$FIXTURES/$linux"
reject
rm "$FIXTURES/$linux"
reject
test "$(ls -A "$HOME/.local/bin")" = agent-cli
echo "Installer tests passed"
