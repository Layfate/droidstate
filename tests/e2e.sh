#!/usr/bin/env bash
# End-to-end test against a real device or emulator:
#   capture -> apply -> drift -> undo -> capture, and the two captures must match.
# Usage: DS=target/release/droidstate tests/e2e.sh
set -euo pipefail

DS="${DS:-target/debug/droidstate}"
PROFILE="$(dirname "$0")/e2e/droidstate.toml"
WORK="$(mktemp -d)"
export DROIDSTATE_HOME="$WORK/home"
trap 'rm -rf "$WORK"' EXIT

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }

step "device"
"$DS" devices

step "capture baseline"
"$DS" capture -o "$WORK/before.toml"
"$DS" -f "$WORK/before.toml" drift

step "plan"
"$DS" -f "$PROFILE" plan

step "apply"
"$DS" -f "$PROFILE" apply --yes

step "drift after apply (must be in sync)"
"$DS" -f "$PROFILE" drift

step "drift is detected"
adb shell settings put global window_animation_scale 1.0
if "$DS" -f "$PROFILE" drift; then
  echo "expected drift to exit non-zero" >&2
  exit 1
else
  code=$?
  [ "$code" -eq 2 ] || { echo "expected exit 2, got $code" >&2; exit 1; }
fi
"$DS" -f "$PROFILE" apply --yes

step "undo every snapshot"
while "$DS" undo --list | grep -q ' active '; do
  "$DS" undo --yes
done

step "device is back to the baseline"
"$DS" capture -o "$WORK/after.toml"
diff -u "$WORK/before.toml" "$WORK/after.toml"
"$DS" -f "$WORK/before.toml" drift

step "re-running undo is a no-op"
"$DS" undo --yes

echo
echo "e2e passed"
