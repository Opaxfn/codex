#!/bin/sh
# Builds the CLI and installs it as `t3cli`.
set -eu
cd "$(dirname "$0")/.."
export CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_PROFILE_DEV_DEBUG=0
cargo build --bin codex
share="$HOME/.local/share/t3cli"
mkdir -p "$share" "$HOME/.local/bin"
cp target/debug/codex "$share/codex.new"
strip -S -x "$share/codex.new"
if [ "$(uname)" = Darwin ]; then codesign --force --sign - "$share/codex.new"; fi
# Renaming leaves sessions that are already running untouched.
mv "$share/codex.new" "$share/codex"
printf '#!/bin/sh\nexec "%s" t3 "$@"\n' "$share/codex" > "$HOME/.local/bin/t3cli"
chmod +x "$HOME/.local/bin/t3cli"
"$HOME/.local/bin/t3cli" --list-envs
