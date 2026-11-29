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

step "wait for the device to settle"
# A freshly booted emulator keeps changing itself for a while (setup wizard
# hands over to the launcher, NFC and other services get toggled). Wait
# until two captures 20 seconds apart agree before taking the baseline.
"$DS" capture -o "$WORK/prev.toml"
settled=""
for _ in $(seq 1 30); do
  sleep 20
  "$DS" capture -o "$WORK/before.toml" --overwrite 2>/dev/null
  if cmp -s "$WORK/prev.toml" "$WORK/before.toml"; then settled=1; break; fi
  diff "$WORK/prev.toml" "$WORK/before.toml" | grep '^[<>]' || true
  cp "$WORK/before.toml" "$WORK/prev.toml"
done
[ -n "$settled" ] || { echo "device never settled" >&2; exit 1; }

step "capture baseline"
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
