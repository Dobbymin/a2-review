#!/usr/bin/env bash
set -euo pipefail
test_root=$(mktemp -d "$(cd /tmp && pwd -P)/a2review-install-test.XXXXXXXX")
trap 'rm -rf "$test_root"' EXIT
installer=$(cd -- "$(dirname "$0")" && pwd)/install-release.sh
export HOME=$test_root/home CARGO_INSTALL_ROOT=$test_root/cargo
export XDG_CONFIG_HOME=$test_root/home/.config
export PATH=$test_root/mock:$CARGO_INSTALL_ROOT/bin:/usr/bin:/bin
export FIXTURES=$test_root/official
mkdir -p "$HOME/.config/a2review" "$CARGO_INSTALL_ROOT/bin" "$FIXTURES" "$test_root/mock"
printf 'preserve this config\n' > "$HOME/.config/a2review/config.toml"
case "$(uname -s):$(uname -m)" in
  Darwin:arm64) asset=a2review-aarch64-apple-darwin; hash() { shasum -a 256 "$1"; } ;;
  Linux:x86_64) asset=a2review-x86_64-unknown-linux-gnu; hash() { sha256sum "$1"; } ;;
  Linux:aarch64|Linux:arm64) asset=a2review-aarch64-unknown-linux-gnu; hash() { sha256sum "$1"; } ;;
  *) printf 'Skipped unsupported release target\n'; exit 0 ;;
esac
export asset
export destination=$CARGO_INSTALL_ROOT/bin/a2review
old_binary() {
  cat > "$destination" <<'MOCK'
#!/usr/bin/env bash
case "$*" in
  '--version') echo 'a2review 1.0.0' ;;
  'daemon status')
    case "$(uname -s)" in
      Darwin) if [[ "${SCENARIO:-}" == daemon_busy ]]; then echo 'loaded (io.a2review.daemon)'; else echo 'not loaded (io.a2review.daemon)'; fi ;;
      Linux) if [[ "${SCENARIO:-}" == daemon_busy ]]; then echo 'loaded / active (a2review.timer)'; else echo 'not-found / inactive (a2review.timer)'; fi ;;
    esac ;;
  *) exit 1 ;;
esac
MOCK
  chmod +x "$destination"
}

cat > "$FIXTURES/$asset" <<'MOCK'
#!/usr/bin/env bash
[[ "$*" == '--version' ]] || exit 1
[[ "${SCENARIO:-}" != fails_after_swap || "$0" != "$destination" ]] || exit 1
echo "a2review ${CANDIDATE_VERSION:-1.1.0}"
if [[ "${SCENARIO:-}" == bad_version_exit ||
  "${SCENARIO:-}" == bad_installed_version_exit && "$0" == "$destination" ]]; then exit 9; fi
MOCK

generate_manifest() {
  local binary manifest
  binary=$(hash "$FIXTURES/$asset")
  printf '%s  %s\n' "${binary%% *}" "$asset" > "$FIXTURES/SHA256SUMS"
  manifest=$(hash "$FIXTURES/SHA256SUMS")
  export BINARY_DIGEST=${binary%% *} MANIFEST_DIGEST=${manifest%% *}
}
generate_manifest

cat > "$test_root/mock/gh" <<'MOCK'
#!/usr/bin/env bash
set -eu
case "$1" in
  api)
    [[ "$*" == *repos/Dobbymin/a2-review/releases/latest* ]] || exit 1
    printf '%s\n' "${TAG:-v1.1.0}" "sha256:$BINARY_DIGEST" "sha256:$MANIFEST_DIGEST"
    ;;
  release)
    [[ -d "$CARGO_INSTALL_ROOT/bin/.a2review-install.lock/installing" ]] || exit 1
    [[ "$2" == download && "$*" == *--pattern*SHA256SUMS* ]] || exit 1
    while [[ "$1" != --dir ]]; do shift; done
    cp "$FIXTURES/$asset" "$FIXTURES/SHA256SUMS" "$2/"
    if [[ "${SCENARIO:-}" == bad_binary ]]; then printf 'tampered\n' >> "$2/$asset"; fi
    if [[ "${SCENARIO:-}" == bad_manifest ]]; then printf '# tampered\n' >> "$2/SHA256SUMS"; fi
    ;;
  *) exit 1 ;;
esac
MOCK
cat > "$test_root/mock/systemctl" <<'MOCK'
#!/usr/bin/env bash
[[ "$*" == '--user show --property=LoadState,ActiveState a2review.service' ]] || exit 1
printf 'LoadState=not-found\nActiveState=inactive\n'
MOCK
cat > "$test_root/mock/pgrep" <<'MOCK'
#!/usr/bin/env bash
[[ "${SCENARIO:-}" == busy ]]
MOCK
chmod +x "$test_root/mock/"*

expect_rejection() {
  local scenario=$1 reason=$2
  if SCENARIO="$scenario" bash "$installer" > "$test_root/out" 2>&1; then
    printf 'Expected %s to reject\n' "$scenario" >&2
    exit 1
  fi
  grep -F "$reason" "$test_root/out" >/dev/null
  [[ "$("$destination" --version)" == 'a2review 1.0.0' ]]
}

old_binary
expect_rejection busy 'Close all'
expect_rejection daemon_busy 'before migrating'
expect_rejection bad_binary 'Binary digest mismatch'
expect_rejection bad_manifest 'Manifest digest mismatch'
expect_rejection fails_after_swap 'Restoring previous state'
expect_rejection bad_version_exit 'staged binary failed'
expect_rejection bad_installed_version_exit 'Restoring previous state'
CANDIDATE_VERSION=9.9.9 expect_rejection mismatched_version 'staged binary failed'
TAG=v0.9.0 expect_rejection older_release 'installed version is newer'
lock=$CARGO_INSTALL_ROOT/bin/.a2review-install.lock
mkdir "$lock"
expect_rejection busy_installer 'Another installation is running'
[[ -d "$lock" ]]
rmdir "$lock"

ln "$destination" "$test_root/mock/a2review"
expect_rejection wrong_path 'a2review on PATH is not at this Cargo bin path'
rm "$test_root/mock/a2review"

# Cargo builds with review admission can leave the runtime marker behind.
touch "$CARGO_INSTALL_ROOT/bin/.a2review-running.lock"
bash "$installer" >/dev/null
[[ "$("$destination" --version)" == 'a2review 1.1.0' ]]
[[ -f "$CARGO_INSTALL_ROOT/bin/.a2review-running.lock" ]]
[[ "$(cat "$HOME/.config/a2review/config.toml")" == 'preserve this config' ]]
[[ ! -e "$CARGO_INSTALL_ROOT/bin/.a2review-install.lock" ]]
rm "$destination"
bash "$installer" >/dev/null
[[ "$("$destination" --version)" == 'a2review 1.1.0' ]]
printf 'Release installation fixtures passed\n'
