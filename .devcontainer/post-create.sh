#!/usr/bin/env bash
# Standardized devcontainer post-create (rendered by remoteclip init-devcontainer).
# Idempotent and re-run-safe — runs on every create/rebuild. Each step is
# independent and non-fatal: a failure is logged but never aborts the script.
# Installs the per-USER baseline tools (the system tools are baked into the
# image). pnpm-only — we never use npm.
set -uo pipefail

# CRLF self-heal (Windows checkouts can inject \r).
if grep -q $'\r' < <(head -1 "$0"); then sed -i 's/\r$//' "$0"; exec bash "$0" "$@"; fi

DEV_USER="${_REMOTE_USER:-${USER:-vscode}}"
DEV_HOME="$(eval echo "~${DEV_USER}")"
WORKSPACE_DIR="${CONTAINER_WORKSPACE_FOLDER:-$(pwd)}"

log() { printf '[post-create] %s\n' "$*"; }
step() { log "--- $1 ---"; }

# --- Pinned per-user tools -------------------------------------------------------
# Every rebuild installs exactly these versions. Direct downloads are verified
# against the SHA-256 for each architecture; a mismatch installs nothing. To
# update, change a version and its checksums together, copying the checksums from
# the upstream release (GitHub release asset digest, or Claude Code's
# manifest.json for that version). Prefer a release that is at least a week old.
PNPM_VERSION=12.26.0
PNPM_SHA256_X64=1b27412c9d86763b5722a6e563c34f894e9ddcfa8f613d8778a476633b4e4402
PNPM_SHA256_ARM64=321767eb7939c3d09577fed77d1c0c1b0802b690000f301382ea0b9297e01c2e
UV_VERSION=0.13.12
UV_SHA256_X64=0bc2e0afabc7791518b20545e54bc5dec8c401b4063ce4b5060133a73210f8ee
UV_SHA256_ARM64=33566e9a9736a658745e843cae59e9d749c46b370ec1a96394a1bbae4cfc64bc
CLAUDE_VERSION=2.1.332
CLAUDE_SHA256_X64=a2df1f41bb00250992926420d0063f89b127cb81abdd284dbefb80c50ff1d026
CLAUDE_SHA256_ARM64=50c305fcb8912851ce774429131d94ed6f84edbe3d8d0ed7a59dade5d893acc0
WRANGLER_VERSION=4.171.0
PLAYWRIGHT_VERSION=1.65.2
PUPPETEER_VERSION=26.0.0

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
export PLAYWRIGHT_BROWSERS_PATH="${PLAYWRIGHT_BROWSERS_PATH:-${DEV_HOME}/.cache/ms-playwright}"
export PATH="${DEV_HOME}/.local/bin:${PNPM_HOME}/bin:${PNPM_HOME}:${PATH}"
mkdir -p "${DEV_HOME}/.local/bin" "${PNPM_HOME}/bin" "${PLAYWRIGHT_BROWSERS_PATH}"
# Belt-and-suspenders: the pnpm store is a named volume. The image pre-creates it
# vscode-owned, but an older root-owned volume from a prior build would EACCES the
# first `pnpm add -g`. Reclaim it (best-effort; no-op when already correct).
sudo chown -R "$(id -u):$(id -g)" "${PNPM_HOME}" 2>/dev/null || true

# Run fully non-interactively, even when invoked by hand from a TTY. pnpm's
# build-script approval prompt (and any installer prompt) reads from stdin; with
# our `>/dev/null` redirects the question is invisible, so on a TTY it blocks the
# script forever (observed: `pnpm add -g wrangler` hung indefinitely). Detaching
# stdin makes a manual `bash post-create.sh` behave like the devcontainer CLI run
# (which already has no TTY), so pnpm proceeds with its non-interactive defaults.
exec </dev/null

# --- pnpm (pinned standalone binary; corepack was removed from Node 25+) -------
step "pnpm"
if [ "$("${PNPM_HOME}/bin/pnpm" --version 2>/dev/null)" = "$PNPM_VERSION" ]; then
  log "pnpm $PNPM_VERSION present"
else
  tmp="$(mktemp -d)"
  if fetch_verified "https://github.com/pnpm/pnpm/releases/download/v${PNPM_VERSION}/pnpm-linux-${ARCH}.tar.gz" \
       "$(pin_sha256 PNPM)" "$tmp/pnpm.tgz" \
     && tar -xzf "$tmp/pnpm.tgz" -C "$tmp" \
     && SHELL=bash "$tmp/pnpm" setup --force >/dev/null 2>&1 \
     && [ "$("${PNPM_HOME}/bin/pnpm" --version 2>/dev/null)" = "$PNPM_VERSION" ]; then
    log "pnpm $PNPM_VERSION installed"
  else
    log "pnpm $PNPM_VERSION install FAILED (non-fatal); on PATH: $(pnpm --version 2>/dev/null || echo none)"
  fi
  rm -rf "$tmp"
fi

# --- uv (+ uvx), pinned binary ---------------------------------------------------
step "uv"
if grep -Eq "^uv ${UV_VERSION//./\\.}( |$)" <<<"$("${DEV_HOME}/.local/bin/uv" --version 2>/dev/null)"; then
  log "uv $UV_VERSION present"
else
  tmp="$(mktemp -d)"
  uv_arch="x86_64"; [ "$ARCH" = arm64 ] && uv_arch="aarch64"
  if fetch_verified "https://github.com/astral-sh/uv/releases/download/${UV_VERSION}/uv-${uv_arch}-unknown-linux-gnu.tar.gz" \
       "$(pin_sha256 UV)" "$tmp/uv.tgz" \
     && tar -xzf "$tmp/uv.tgz" -C "$tmp" \
     && install -m 0755 "$tmp/uv-${uv_arch}-unknown-linux-gnu/uv" "$tmp/uv-${uv_arch}-unknown-linux-gnu/uvx" "${DEV_HOME}/.local/bin/"; then
    log "uv $UV_VERSION installed"
  else
    log "uv $UV_VERSION install FAILED (non-fatal)"
  fi
  rm -rf "$tmp"
fi

# --- Claude Code CLI (pinned native binary -> ~/.local/bin/claude) -------------
# The verified bytes are placed in Claude Code's own native layout
# (~/.local/share/claude/versions/<version>, launcher symlink ~/.local/bin/claude),
# so nothing unverified is ever run and `claude update` still works afterwards.
# post-create always converges this copy to the pin. remoteclip `install`
# separately keeps the fleet's agent CLIs in /usr/local/bin at the newest release.
step "claude"
claude_dir="${DEV_HOME}/.local/share/claude/versions"
claude_link="${DEV_HOME}/.local/bin/claude"
if [ "$(readlink "$claude_link" 2>/dev/null)" = "${claude_dir}/${CLAUDE_VERSION}" ] \
   && printf '%s  %s\n' "$(pin_sha256 CLAUDE)" "${claude_dir}/${CLAUDE_VERSION}" | sha256sum -c --status 2>/dev/null; then
  log "claude $CLAUDE_VERSION present"
else
  tmp="$(mktemp -d)"
  if fetch_verified "https://downloads.claude.ai/claude-code-releases/${CLAUDE_VERSION}/linux-${ARCH}/claude" \
       "$(pin_sha256 CLAUDE)" "$tmp/claude" \
     && mkdir -p "$claude_dir" \
     && install -m 0755 "$tmp/claude" "${claude_dir}/.${CLAUDE_VERSION}.tmp" \
     && mv -f "${claude_dir}/.${CLAUDE_VERSION}.tmp" "${claude_dir}/${CLAUDE_VERSION}" \
     && ln -sfn "${claude_dir}/${CLAUDE_VERSION}" "${claude_link}.tmp" \
     && mv -Tf "${claude_link}.tmp" "$claude_link" \
     && [ "$("$claude_link" --version 2>/dev/null | awk '{print $1}')" = "$CLAUDE_VERSION" ]; then
    log "claude $CLAUDE_VERSION installed"
  else
    rm -f "${claude_dir}/.${CLAUDE_VERSION}.tmp" "${claude_link}.tmp"
    log "claude $CLAUDE_VERSION install FAILED (non-fatal)"
  fi
  rm -rf "$tmp"
fi

# --- Cloudflare wrangler, Playwright, Puppeteer (pnpm global, exact versions) ---
# Puppeteer uses the system chromium (env baked into the image). Playwright uses
# its own Chromium engine (native on arm64), installed by the pinned playwright —
# never `pnpm dlx`, which would fetch the newest release. No --with-deps: the apt
# `chromium` package already provides the shared libs.
step "wrangler + playwright + puppeteer"
pnpm_log="$(mktemp)"
if pnpm add -g "wrangler@${WRANGLER_VERSION}" "playwright@${PLAYWRIGHT_VERSION}" \
     "@playwright/test@${PLAYWRIGHT_VERSION}" "puppeteer@${PUPPETEER_VERSION}" >"$pnpm_log" 2>&1; then
  log "wrangler $(wrangler --version 2>/dev/null | tail -1 || echo '?'), playwright ${PLAYWRIGHT_VERSION}, puppeteer ${PUPPETEER_VERSION} installed"
else
  log "pnpm add -g (wrangler, playwright, puppeteer) FAILED (non-fatal); pnpm output:"
  sed 's/^/[post-create]   /' "$pnpm_log" >&2
fi
rm -f "$pnpm_log"
if playwright install chromium >/dev/null 2>&1; then
  log "playwright chromium engine installed"
else
  log "playwright install chromium FAILED (non-fatal)"
fi

# --- Claude Code container config (non-interactive) ---------------------------
step "claude config"
mkdir -p "${DEV_HOME}/.claude"
settings="${DEV_HOME}/.claude/settings.json"
desired='{"permissions":{"defaultMode":"bypassPermissions"}}'
if [ -f "$settings" ]; then
  tmp="$(mktemp)"
  jq -s '.[0] * .[1]' "$settings" <(printf '%s' "$desired") > "$tmp" 2>/dev/null && mv "$tmp" "$settings" || rm -f "$tmp"
else
  printf '%s\n' "$desired" | jq '.' > "$settings" 2>/dev/null || true
fi
prefs="${DEV_HOME}/.claude.json"
prefs_desired='{"hasCompletedOnboarding":true,"hasAcknowledgedCostThreshold":true}'
if [ -f "$prefs" ]; then
  tmp="$(mktemp)"
  jq -s '.[0] * .[1]' "$prefs" <(printf '%s' "$prefs_desired") > "$tmp" 2>/dev/null && mv "$tmp" "$prefs" || rm -f "$tmp"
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
