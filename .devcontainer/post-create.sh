#!/usr/bin/env bash
# Standardized devcontainer post-create (rendered by remoteclip init-devcontainer).
# Install required user tools; fail creation if the baseline is incomplete.
# --tools-only repairs tools without the account or shell configuration below.
set -uo pipefail

# CRLF self-heal (Windows checkouts can inject \r).
if grep -q $'\r' < <(head -1 "$0"); then sed -i 's/\r$//' "$0"; exec bash "$0" "$@"; fi

DEV_HOME="${HOME:?}"
WORKSPACE_DIR="${CONTAINER_WORKSPACE_FOLDER:-$(pwd)}"

log() { printf '[post-create] %s\n' "$*"; }
step() { log "--- $1 ---"; }

case ${1:-} in ''|--tools-only) ;; *) exit 2 ;; esac
# shellcheck source=.devcontainer/tool-versions.sh
source "$(dirname "$0")/tool-versions.sh" || exit 1
# Keep downloads and the version probes away from workspace settings.
download_dir=$(mktemp -d) || exit 1
trap 'rm -rf -- "$download_dir"' EXIT
cd "$download_dir" || exit 1
export WRANGLER_SEND_METRICS=false

case "$(uname -m)" in
  x86_64|amd64)  ARCH=x64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *)             ARCH="" ;;
esac
# pin_sha256 <TOOL> — the pinned checksum of TOOL for this architecture.
pin_sha256() {
  case "$1-$ARCH" in
    PNPM-x64)     printf '%s' "$PNPM_SHA256_X64" ;;
    PNPM-arm64)   printf '%s' "$PNPM_SHA256_ARM64" ;;
    UV-x64)       printf '%s' "$UV_SHA256_X64" ;;
    UV-arm64)     printf '%s' "$UV_SHA256_ARM64" ;;
    CLAUDE-x64)   printf '%s' "$CLAUDE_SHA256_X64" ;;
    CLAUDE-arm64) printf '%s' "$CLAUDE_SHA256_ARM64" ;;
  esac
}
# fetch_verified <url> <sha256> <dest> — download, then keep the file only if the
# checksum matches.
fetch_verified() {
  [ -n "$2" ] || { log "no pinned checksum for $(uname -m)"; return 1; }
  curl -fsSL --retry 3 --retry-delay 2 "$1" -o "$3" || { log "download failed: $1"; return 1; }
  if ! printf '%s  %s\n' "$2" "$3" | sha256sum -c --status; then
    log "CHECKSUM MISMATCH for $1; not installed"
    rm -f "$3"
    return 1
  fi
}

export PNPM_HOME="${DEV_HOME}/.local/share/pnpm"
# Match the shell block below. Never let a stale shadow copy hide a newer
# incoming tool or overwrite a different installation at the target path.
tool_path="${PNPM_HOME}/bin:${DEV_HOME}/.local/bin:${PNPM_HOME}:${PATH}"
for tool in pnpm uv uvx claude wrangler; do
  case "$tool" in
    pnpm|wrangler) target="${PNPM_HOME}/bin/$tool" ;;
    *) target="${DEV_HOME}/.local/bin/$tool" ;;
  esac
  incoming=$(type -P "$tool" || true)
  selected=$(PATH="$tool_path" type -P "$tool" || true)
  if [[ ( -n $incoming && ! $incoming -ef $selected ) ||
        ( -x $target && ! $target -ef $selected ) ]]; then
    log "Conflicting $tool installations; resolve PATH before provisioning" >&2
    exit 1
  fi
done
export PATH="$tool_path"
mkdir -p "${DEV_HOME}/.local/bin" "${PNPM_HOME}/bin"
# Belt-and-suspenders: the pnpm store is a named volume. The image pre-creates it
# vscode-owned, but an older root-owned volume from a prior build would EACCES the
# first `pnpm add -g`. Reclaim it (best-effort; no-op when already correct).
if [[ ${1:-} != --tools-only && ! -w ${PNPM_HOME}/store ]]; then
  sudo chown -R "$(id -u):$(id -g)" "${PNPM_HOME}/store" 2>/dev/null || true
fi

# Run fully non-interactively, even when invoked by hand from a TTY. pnpm's
# build-script approval prompt (and any installer prompt) reads from stdin; with
# our `>/dev/null` redirects the question is invisible, so on a TTY it blocks the
# script forever (observed: `pnpm add -g wrangler` hung indefinitely). Detaching
# stdin makes a manual `bash post-create.sh` behave like the devcontainer CLI run
# (which already has no TTY), so pnpm proceeds with its non-interactive defaults.
exec </dev/null

# --- pnpm (pinned standalone binary; corepack was removed from Node 25+) -------
keep() {
  local result=0
  current "$@" || result=$?
  if (( result > 1 )); then
    log "Cannot identify $1 version; refusing to replace it" >&2
    exit 1
  fi
  return "$result"
}

step "pnpm"
if keep pnpm "$PNPM_VERSION"; then
  log "pnpm meets minimum"
else
  if fetch_verified "https://github.com/pnpm/pnpm/releases/download/v${PNPM_VERSION}/pnpm-linux-${ARCH}.tar.gz" \
       "$(pin_sha256 PNPM)" "$download_dir/pnpm.tgz" \
     && tar -xzf "$download_dir/pnpm.tgz" -C "$download_dir" \
     && SHELL=bash "$download_dir/pnpm" setup --force --no-modify-path >/dev/null 2>&1 \
     && [ "$("${PNPM_HOME}/bin/pnpm" --version 2>/dev/null)" = "$PNPM_VERSION" ]; then
    log "pnpm $PNPM_VERSION installed"
  else
    log "pnpm install FAILED" >&2
    exit 1
  fi
fi

# --- uv (+ uvx), pinned binary ---------------------------------------------------
step "uv"
uv_arch="x86_64"; [ "$ARCH" = arm64 ] && uv_arch="aarch64"
missing_uv=()
for tool in uv uvx; do
  keep "$tool" "$UV_VERSION" || missing_uv+=("$download_dir/uv-${uv_arch}-unknown-linux-gnu/$tool")
done
if (( ! ${#missing_uv[@]} )); then
  log "uv and uvx meet minimum"
else
  if fetch_verified "https://github.com/astral-sh/uv/releases/download/${UV_VERSION}/uv-${uv_arch}-unknown-linux-gnu.tar.gz" \
       "$(pin_sha256 UV)" "$download_dir/uv.tgz" \
     && tar -xzf "$download_dir/uv.tgz" -C "$download_dir" \
     && install -m 0755 "${missing_uv[@]}" "${DEV_HOME}/.local/bin/"; then
    log "uv $UV_VERSION installed"
  else
    log "uv install FAILED" >&2
    exit 1
  fi
fi

# --- Claude Code CLI (pinned native binary -> ~/.local/bin/claude) -------------
# The verified bytes are placed in Claude Code's own native layout
# (~/.local/share/claude/versions/<version>, launcher symlink ~/.local/bin/claude),
# so nothing unverified is ever run and `claude update` still works afterwards.
# Keep newer tools on PATH. remoteclip `install`
# separately keeps the fleet's agent CLIs in /usr/local/bin at the newest release.
step "claude"
claude_dir="${DEV_HOME}/.local/share/claude/versions"
claude_link="${DEV_HOME}/.local/bin/claude"
if keep claude "$CLAUDE_VERSION"; then
  log "claude meets minimum"
else
  if fetch_verified "https://downloads.claude.ai/claude-code-releases/${CLAUDE_VERSION}/linux-${ARCH}/claude" \
       "$(pin_sha256 CLAUDE)" "$download_dir/claude" \
     && mkdir -p "$claude_dir" \
     && install -m 0755 "$download_dir/claude" "${claude_dir}/.${CLAUDE_VERSION}.tmp" \
     && mv -f "${claude_dir}/.${CLAUDE_VERSION}.tmp" "${claude_dir}/${CLAUDE_VERSION}" \
     && ln -sfn "${claude_dir}/${CLAUDE_VERSION}" "${claude_link}.tmp" \
     && mv -Tf "${claude_link}.tmp" "$claude_link" \
     && [ "$("$claude_link" --version 2>/dev/null | awk '{print $1}')" = "$CLAUDE_VERSION" ]; then
    log "claude $CLAUDE_VERSION installed"
  else
    rm -f "${claude_dir}/.${CLAUDE_VERSION}.tmp" "${claude_link}.tmp"
    log "claude install FAILED" >&2
    exit 1
  fi
fi

# Do not re-pin a newer global installation. Browser test libraries belong
# to their consuming project, not the baseline.
step "wrangler"
if ! keep wrangler "$WRANGLER_VERSION"; then
  pnpm add -g "wrangler@${WRANGLER_VERSION}" </dev/null >/dev/null 2>&1 || {
    log "wrangler install FAILED" >&2
    exit 1
  }
fi
check_user_tools || exit 1
if [[ ${1:-} == --tools-only ]]; then exit 0; fi

# --- Claude Code container config (non-interactive) ---------------------------
step "claude config"
mkdir -p "${DEV_HOME}/.claude"
settings="${DEV_HOME}/.claude/settings.json"
desired='{"permissions":{"defaultMode":"bypassPermissions"}}'
if [ -f "$settings" ]; then
  tmp="$(mktemp)"
  if ! jq -s '.[0] * .[1]' "$settings" <(printf '%s' "$desired") > "$tmp" 2>/dev/null || ! mv "$tmp" "$settings"; then rm -f "$tmp"; fi
else
  printf '%s\n' "$desired" | jq '.' > "$settings" 2>/dev/null || true
fi
prefs="${DEV_HOME}/.claude.json"
prefs_desired='{"hasCompletedOnboarding":true,"hasAcknowledgedCostThreshold":true}'
if [ -f "$prefs" ]; then
  tmp="$(mktemp)"
  if ! jq -s '.[0] * .[1]' "$prefs" <(printf '%s' "$prefs_desired") > "$tmp" 2>/dev/null || ! mv "$tmp" "$prefs"; then rm -f "$tmp"; fi
else
  printf '%s\n' "$prefs_desired" | jq '.' > "$prefs" 2>/dev/null || true
fi

# --- git safe.directory -------------------------------------------------------
git config --global --add safe.directory "$WORKSPACE_DIR" 2>/dev/null || true

# --- Shell rc block: make the baseline tools resolvable in non-login shells ----
# remoteclip attaches via `docker exec /bin/zsh` (a non-login shell), so the
# tool PATHs must be exported from ~/.zshrc / ~/.bashrc, not just /etc/profile.
step "shell rc"
BEGIN_MARK="# >>> remoteclip-devcontainer >>>"
END_MARK="# <<< remoteclip-devcontainer <<<"
read -r -d '' RC_BLOCK <<'EOF' || true
# >>> remoteclip-devcontainer >>>
# Node (defense-in-depth: the node feature also wires nvm into the system rc
# files, but make the agent's non-login shell self-sufficient regardless).
export NVM_DIR="${NVM_DIR:-/usr/local/share/nvm}"
[ -s "$NVM_DIR/nvm.sh" ] && . "$NVM_DIR/nvm.sh" >/dev/null 2>&1
case ":$PATH:" in *":$NVM_DIR/current/bin:"*) ;; *) [ -d "$NVM_DIR/current/bin" ] && export PATH="$NVM_DIR/current/bin:$PATH";; esac
export PNPM_HOME="$HOME/.local/share/pnpm"
case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) export PATH="$HOME/.local/bin:$PATH";; esac
# The pinned pnpm (post-create) must win over the node feature's bin, which
# nvm.sh and pnpm's own rc lines may already have put first: move it to the front.
_rc_path=":$PATH:"; _rc_path="${_rc_path//:$PNPM_HOME\/bin:/:}"; _rc_path="${_rc_path#:}"
export PATH="$PNPM_HOME/bin:${_rc_path%:}"; unset _rc_path
case ":$PATH:" in *":$PNPM_HOME:"*) ;; *) export PATH="$PATH:$PNPM_HOME";; esac
export PUPPETEER_SKIP_DOWNLOAD=true
export PUPPETEER_EXECUTABLE_PATH=/usr/bin/chromium
export PLAYWRIGHT_BROWSERS_PATH="$HOME/.cache/ms-playwright"
if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
  export GITHUB_TOKEN="$(gh auth token 2>/dev/null)"
fi
# <<< remoteclip-devcontainer <<<
EOF
for rc in "${DEV_HOME}/.zshrc" "${DEV_HOME}/.bashrc"; do
  [ -f "$rc" ] || touch "$rc"
  if grep -qF "$BEGIN_MARK" "$rc" 2>/dev/null; then
    sed -i "/$BEGIN_MARK/,/$END_MARK/d" "$rc"
  fi
  printf '%s\n' "$RC_BLOCK" >> "$rc"
done

log "post-create complete"
