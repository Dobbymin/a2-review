#!/usr/bin/env bash
# Install the latest stable official A2Review release in the existing Cargo bin directory.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'a2review install: %s\n' "$*" >&2; exit 1; }
repo=Dobbymin/a2-review
uid=$(id -u)
[[ "$uid" != 0 ]] || die 'Run as your regular user, not root.'
[[ "${HOME:-}" == /* ]] || die 'HOME must be an absolute path.'
case "$(uname -s):$(uname -m)" in
  Darwin:arm64) target=aarch64-apple-darwin ;;
  Linux:x86_64) target=x86_64-unknown-linux-gnu ;;
  Linux:aarch64|Linux:arm64) target=aarch64-unknown-linux-gnu ;;
  *) die 'This OS or architecture is not supported.' ;;
esac
command -v gh >/dev/null || die 'Install GitHub CLI first.'
command -v pgrep >/dev/null || die 'Cannot check for running A2Review processes.'

root=${CARGO_INSTALL_ROOT:-${CARGO_HOME:-"$HOME/.cargo"}}
[[ "$root" == /* ]] || die 'The Cargo install root must be absolute.'
bindir=$root/bin
destination=$bindir/a2review
validate_destination() {
  local current
  current=$(command -v a2review || true)
  [[ -z "$current" || "$current" == "$destination" ]] ||
    die 'The a2review on PATH is not at this Cargo bin path. Set CARGO_INSTALL_ROOT to the existing installation root.'
  [[ ! -L "$bindir" && ! -L "$destination" ]] || die 'Refusing a symbolic-link installation.'
  if [[ -e "$destination" ]]; then
    [[ -f "$destination" && -O "$destination" && -x "$destination" ]] ||
      die 'The existing binary is not an executable regular file owned by this user.'
  fi
}

require_idle() {
  local status
  if pgrep -u "$uid" -x a2review >/dev/null; then
    die 'Close all A2Review sessions before migrating. Nothing was changed.'
  else
    status=$?
    [[ "$status" == 1 ]] || die 'Cannot check for running A2Review processes.'
  fi
  if [[ -e "$destination" ]]; then
    local observed
    observed=$("$destination" daemon status) || die 'Cannot confirm that the daemon is stopped.'
    case "$target" in
      *-apple-darwin)
        [[ "$observed" == 'not loaded (io.a2review.daemon)' ]] ||
          die 'Unload the A2Review LaunchAgent before migrating; its definition will not be changed.'
        ;;
      *-linux-gnu)
        case "$observed" in
          'not-found / inactive (a2review.timer)'|'loaded / inactive (a2review.timer)') ;;
          *) die 'Stop the A2Review timer before migrating; its definition will not be changed.' ;;
        esac
        status=0
        observed=$(systemctl --user show --property=LoadState,ActiveState a2review.service 2>/dev/null) || status=$?
        observed=$(printf '%s\n' "$observed" | sort)
        [[ "$status" == 0 || "$status" == 4 && "$observed" == 'ActiveState=inactive'$'\n''LoadState=not-found' ]] ||
          die 'Cannot confirm that the A2Review service is inactive.'
        [[ "$observed" == 'ActiveState=inactive'$'\n''LoadState=not-found' || "$observed" == 'ActiveState=inactive'$'\n''LoadState=loaded' ]] ||
          die 'Wait for the A2Review service to finish before migrating.'
        ;;
    esac
  fi
}

validate_destination
require_idle
mkdir -p "$bindir"
[[ -d "$bindir" && -O "$bindir" && ! -L "$bindir" && -w "$bindir" ]] ||
  die 'The Cargo bin directory is not writable and owned by this user.'
case "$target" in
  *-apple-darwin) mode=$(stat -f %Lp "$bindir") ;;
  *-linux-gnu) mode=$(stat -c %a "$bindir") ;;
esac
[[ "$mode" =~ ^[0-7]{3,4}$ && "$bindir" == "$(cd -- "$bindir" && pwd -P)" ]] &&
  (( (8#$mode & 022) == 0 )) ||
  die 'The Cargo bin directory must be a canonical path without group or public write permission.'
lock=$bindir/.a2review-install.lock
mkdir "$lock" || die 'Another installation is running or has not been cleaned up.'
work=
installing=false
restore=false
had_binary=false
cleanup() {
  local result=$?
  trap - EXIT
  if "$restore"; then
    if "$had_binary"; then
      if ! mv -f "$work/previous" "$destination"; then
        printf 'Could not restore the previous binary. Backup: %s/previous\n' "$work" >&2
        exit 1
      fi
    else
      rm -f "$destination"
    fi
  fi
  if [[ -n "$work" ]]; then rm -rf "$work"; fi
  if "$installing"; then rmdir "$lock/installing"; fi
  rmdir "$lock"
  exit "$result"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
mkdir "$lock/installing" || die 'Cannot mark this initial installation as in progress.'
installing=true
validate_destination
asset=a2review-$target
map=$(GH_PROMPT_DISABLED=1 gh api --hostname github.com "repos/$repo/releases/latest" --jq '
  select(.draft == false and .prerelease == false) |
  .tag_name as $tag |
  [$tag, ([.assets[] | select(.name == "'"$asset"'") | .digest] | if length == 1 then .[0] else "" end),
   ([.assets[] | select(.name == "SHA256SUMS") | .digest] | if length == 1 then .[0] else "" end)] | .[] | strings
') || die 'Cannot read the official stable release.'
{ read -r tag && read -r binary_digest && read -r manifest_digest && ! read -r extra; } <<< "$map" ||
  die 'The official release is missing required metadata.'
stable='(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)'
[[ "$tag" =~ ^v$stable$ && "$binary_digest" =~ ^sha256:[0-9a-f]{64}$ && "$manifest_digest" =~ ^sha256:[0-9a-f]{64}$ ]] ||
  die 'The release version or asset digests are invalid.'

if [[ -f "$destination" ]]; then
  installed=$("$destination" --version) || die 'Cannot identify the existing installation.'
  [[ "$installed" =~ ^a2review\ $stable$ ]] || die 'Cannot identify the existing version.'
  installed=${installed#a2review }
  offered=${tag#v}
  IFS=. read -r -a local_parts <<< "$installed"
  IFS=. read -r -a release_parts <<< "$offered"
  for i in 0 1 2; do
    local_part=${local_parts[$i]}
    release_part=${release_parts[$i]}
    if (( ${#local_part} > ${#release_part} )) ||
      { (( ${#local_part} == ${#release_part} )) && [[ "$local_part" > "$release_part" ]]; }; then
      die 'The installed version is newer than the official stable release.'
    fi
    if [[ "$local_part" != "$release_part" ]]; then break; fi
  done
fi

work=$(mktemp -d "$bindir/.a2review-install.XXXXXXXX")
[[ -d "$work" ]] || die 'Cannot stage files beside the installed binary.'
GH_PROMPT_DISABLED=1 gh release download --repo "github.com/$repo" "$tag" \
  --pattern "$asset" --pattern SHA256SUMS --dir "$work" ||
  die 'Cannot download release assets.'
case "$target" in
  *-apple-darwin) hash() { shasum -a 256 "$1"; } ;;
  *-linux-gnu) hash() { sha256sum "$1"; } ;;
esac
[[ -f "$work/SHA256SUMS" && ! -L "$work/SHA256SUMS" && -f "$work/$asset" && ! -L "$work/$asset" ]] ||
  die 'Expected regular release assets were not downloaded.'
manifest=$(hash "$work/SHA256SUMS") || die 'Cannot hash the manifest.'
[[ "sha256:${manifest%% *}" == "$manifest_digest" ]] || die 'Manifest digest mismatch.'
expected=$(awk -v asset="$asset" '$NF == asset || $NF == "*" asset { found++; value=$1 } END { if (found != 1) exit 1; print value }' "$work/SHA256SUMS") ||
  die 'The manifest does not identify this binary exactly once.'
digest=$(hash "$work/$asset") || die 'Cannot hash the binary.'
[[ "${digest%% *}" == "$expected" && "sha256:$expected" == "$binary_digest" ]] ||
  die 'Binary digest mismatch.'
chmod 755 "$work/$asset"
version=$("$work/$asset" --version) && [[ "$version" == "a2review ${tag#v}" ]] ||
  die 'The staged binary failed its version check.'
require_idle
validate_destination
if [[ -e "$destination" ]]; then
  cp -p "$destination" "$work/previous"
  had_binary=true
fi
restore=true
mv -f "$work/$asset" "$destination"
version=$("$destination" --version) && [[ "$version" == "a2review ${tag#v}" ]] ||
  die 'The installed binary failed its version check. Restoring previous state.'
restore=false
printf 'Installed a2review %s at %s\nUse a2review update for future updates.\n' "${tag#v}" "$destination"
