#!/usr/bin/env bash
# Minimums for existing tools; exact versions for new installs. Refresh both
# GitHub release asset digests or Claude's manifest.json with each version.
PNPM_VERSION=12.29.0
PNPM_SHA256_X64=a53b536f534d100d1b1d7e7409495910bd52b2014a73156ae1dd463db8b61eaf
PNPM_SHA256_ARM64=62da1af9a1f23233c9871b5501cfc5ba380d985f9e584018871314d7359780e2
UV_VERSION=0.13.17
UV_SHA256_X64=aed32e5d7f83da8d91dc5cd266791282eb2c4d0393ae825d26786d1cf72ac55c
UV_SHA256_ARM64=2eefc2d3869caf3d37b709ac7c06b5edf41fedae286a0c0d98f62ee20f8980b4
CLAUDE_VERSION=2.1.351
CLAUDE_SHA256_X64=cfd667c3c11e5d8678bc2230a69553bd3941332fb163b201dca7187584440850
CLAUDE_SHA256_ARM64=32892dd1415644a5d5ddf9ff3ff0a362ae8f33d93f35a6bbd01abbe520e3b8d9
WRANGLER_VERSION=4.171.0

current() {
  local output
  command -v "$1" >/dev/null || return 1
  output=$("$1" --version 2>/dev/null) || return 2
  [[ $output =~ ^(uvx?\ )?([0-9]+\.[0-9]+\.[0-9]+)($|[[:space:]]) ]] || return 2
  local major minor patch min_major min_minor min_patch
  IFS=. read -r major minor patch <<< "${BASH_REMATCH[2]}"
  IFS=. read -r min_major min_minor min_patch <<< "$2"
  (( major > min_major || (major == min_major && (minor > min_minor ||
      (minor == min_minor && patch >= min_patch))) ))
}

check_user_tools() {
  local tool minimum failed=0
  for tool in pnpm uv uvx claude wrangler; do
    case $tool in
      pnpm) minimum=$PNPM_VERSION ;;
      uv|uvx) minimum=$UV_VERSION ;;
      claude) minimum=$CLAUDE_VERSION ;;
      wrangler) minimum=$WRANGLER_VERSION ;;
    esac
    if ! current "$tool" "$minimum"; then
      echo "Missing, broken or outdated: $tool (need $minimum or newer)" >&2
      failed=1
    fi
  done
  return "$failed"
}
