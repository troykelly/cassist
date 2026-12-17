#!/usr/bin/env bash
# No network, personal settings, or installed tools required.
set -euo pipefail
# shellcheck source=.devcontainer/tool-versions.sh
source "$(dirname "$0")/tool-versions.sh"
base=$(mktemp -d)
trap 'rm -rf -- "$base"' EXIT
export HOME="$base" PATH="$base:/usr/bin:/bin"
for name in pnpm uv uvx claude wrangler; do
  printf '%s\n' '#!/bin/sh' "[ \"\$1\" = --version ] || exit 1" 'echo 99.1.0' > "$base/$name"
  chmod +x "$base/$name"
done
printf '%s\n' '#!/bin/sh' 'exit 1' > "$base/curl"
chmod +x "$base/curl"
check_user_tools
bash .devcontainer/post-create.sh --tools-only >/dev/null
[[ ! -e $base/.claude && ! -e $base/.gitconfig && ! -e $base/.bashrc ]]
printf '%s\n' '#!/bin/sh' 'echo 4.9.0' > "$base/wrangler"
if check_user_tools 2>/dev/null; then echo 'Accepted outdated Wrangler' >&2; exit 1; fi
if bash .devcontainer/post-create.sh --tools-only >/dev/null 2>&1; then
  echo 'Failed installation returned success' >&2
  exit 1
fi

# A stale shadow must not replace the newer incoming pnpm, even if both
# pass the minimum.
printf '%s\n' '#!/bin/sh' 'echo 99.1.0' > "$base/wrangler"
shadow="$base/.local/share/pnpm/bin/pnpm"
printf '%s\n' '#!/bin/sh' 'echo 98.0.0' > "$shadow"
chmod +x "$shadow"
if bash .devcontainer/post-create.sh --tools-only >/dev/null 2>&1; then
  echo 'Accepted conflicting pnpm paths' >&2
  exit 1
fi
[[ $("$shadow" --version) == 98.0.0 ]]
