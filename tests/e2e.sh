#!/usr/bin/env bash
# End-to-end test against a real device or emulator:
#   capture -> apply -> drift -> undo -> capture, and the two captures must match.
# Usage: DS=target/release/droidstate tests/e2e.sh
#
# E2E_PROFILE=full (default) uses tests/e2e/droidstate.toml, which needs
# Android 11+ and checks the Android 14+ features too; E2E_PROFILE=compat
# uses tests/e2e/compat.toml, for older emulators (Android 8+).
# With more than one device attached, pick the test device with ANDROID_SERIAL
# (both adb and droidstate honor it); the script refuses to guess.
set -euo pipefail

DS="${DS:-target/debug/droidstate}"
if [ -z "${ANDROID_SERIAL:-}" ]; then
  n="$(adb devices | awk 'NR > 1 && $2 == "device"' | wc -l)"
  if [ "$n" -ne 1 ]; then
    echo "$n devices attached; set ANDROID_SERIAL to the one to test on" >&2
    exit 1
  fi
fi
E2E_PROFILE="${E2E_PROFILE:-full}"
case "$E2E_PROFILE" in
  full) PROFILE="$(dirname "$0")/e2e/droidstate.toml" ;;
  compat) PROFILE="$(dirname "$0")/e2e/compat.toml" ;;
  *) echo "E2E_PROFILE must be full or compat, not $E2E_PROFILE" >&2; exit 1 ;;
esac
full() { [ "$E2E_PROFILE" = full ]; }
# Inside the repo, not /tmp: background shells on Windows can map /tmp
# differently from the native tools, and files there went missing.
WORK="$(cd "$(dirname "$0")/.." && pwd)/target/e2e-work"
rm -rf "$WORK"; mkdir -p "$WORK"
export DROIDSTATE_HOME="$WORK/home"
cleanup() {
  code=$?
  if [ "$code" -ne 0 ]; then
    # Leave the device as we found it even when a step failed.
    echo "e2e failed (exit $code); undoing whatever was applied" >&2
    for _ in 1 2 3; do "$DS" undo --yes >/dev/null 2>&1 || true; done
    if "$DS" undo --list 2>/dev/null | grep -q ' active '; then
      # Keep the snapshots so the device can still be put back by hand.
      echo "undo did not finish; snapshots kept in $DROIDSTATE_HOME" >&2
      return
    fi
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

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

step "a portable capture has no device guard and replays cleanly"
"$DS" capture --portable -o "$WORK/portable.toml"
if grep -q '^\[device\]' "$WORK/portable.toml"; then echo "portable capture has a [device] guard" >&2; exit 1; fi
"$DS" -f "$WORK/portable.toml" drift

step "incompatible or mis-signed APKs are refused at plan time"
BLOCKED="$(dirname "$0")/e2e/blocked.toml"
set +e
out="$("$DS" -f "$BLOCKED" plan 2>&1)"; code=$?
set -e
echo "$out"
[ "$code" -eq 1 ] || { echo "expected exit 1 from a blocked plan, got $code" >&2; exit 1; }
for want in "only for riscv64" "android.hardware.nfc" "SDK 99" "com.example.bank" "but the profile pins"; do
  grep -q "$want" <<<"$out" || { echo "blocked plan should mention: $want" >&2; exit 1; }
done
if "$DS" -f "$BLOCKED" apply --yes; then echo "blocked apply must fail" >&2; exit 1; fi
for pkg in dev.droidstate.fixture.native dev.droidstate.fixture.future com.example.bank; do
  if adb shell cmd package list packages "$pkg" | grep -q .; then
    echo "$pkg must not have been installed" >&2; exit 1
  fi
done

step "the connection drops mid-apply, and undo still restores everything"
# Kick the device's adb connection every few seconds while apply runs, the
# way a loose cable or a Wi-Fi blip would. Whatever apply managed to do,
# including commands whose result was lost, must be in its snapshots, so
# undoing them all brings the device back to the baseline.
"$DS" -f "$PROFILE" apply --yes > "$WORK/dropped.log" 2>&1 &
apply_pid=$!
kicks=0
# Start once apply has changed something: a small profile can finish in
# under a second, before a drop on a timer would land.
while kill -0 "$apply_pid" 2>/dev/null && ! grep -q '✓' "$WORK/dropped.log"; do
  sleep 0.1
done
while kill -0 "$apply_pid" 2>/dev/null; do
  adb reconnect > /dev/null 2>&1 || true
  kicks=$((kicks + 1))
  sleep 3
done
set +e; wait "$apply_pid"; code=$?; set -e
cat "$WORK/dropped.log"
echo "apply exited $code after $kicks connection drop(s)"
[ "$kicks" -gt 0 ] || { echo "apply finished before the connection could be dropped" >&2; exit 1; }
timeout 120 adb wait-for-device
"$DS" undo --list
while "$DS" undo --list | grep -q ' active '; do
  "$DS" undo --yes
done
"$DS" capture -o "$WORK/after-drop.toml"
diff -u "$WORK/before.toml" "$WORK/after-drop.toml"
"$DS" -f "$WORK/before.toml" drift

step "plan"
"$DS" -f "$PROFILE" plan

step "apply"
"$DS" -f "$PROFILE" apply --yes

step "drift after apply (must be in sync)"
"$DS" -f "$PROFILE" drift

step "compare agrees: the profile and the device match"
"$DS" compare "$PROFILE"

if full; then
step "the new keyboard is the default, and notification settings took"
adb shell settings get secure default_input_method | tee "$WORK/ime.txt"
grep -q '^rkr.simplekeyboard.inputmethod/' "$WORK/ime.txt"
[ "$(adb shell settings get global zen_mode | tr -d '\r')" = "1" ] || { echo "Do Not Disturb should be priority" >&2; exit 1; }

step "device_config and Quick Settings took"
[ "$(adb shell device_config get exo droidstate_e2e_probe | tr -d '\r')" = "true" ] || { echo "flag exo/droidstate_e2e_probe should be true" >&2; exit 1; }
[ "$(adb shell device_config get_sync_disabled_for_tests | tr -d '\r')" = "persistent" ] || { echo "device_config sync should be disabled" >&2; exit 1; }
adb shell settings get secure sysui_qs_tiles | tee "$WORK/tiles.txt"
grep -q '^flashlight,internet,bt,dnd,airplane,rotation,battery' "$WORK/tiles.txt"
fi

step "--all-devices agrees (one device attached)"
"$DS" -f "$PROFILE" drift --all-devices

step "split APK went in as one package with both parts"
adb shell pm path dev.droidstate.fixture.split | tee "$WORK/split.txt"
grep -q "base.apk" "$WORK/split.txt" && grep -q "split_config.xxhdpi.apk" "$WORK/split.txt"

step "drift is detected"
adb shell settings put global window_animation_scale 1.0
if "$DS" -f "$PROFILE" drift; then
  echo "expected drift to exit non-zero" >&2
  exit 1
else
  code=$?
  [ "$code" -eq 2 ] || { echo "expected exit 2, got $code" >&2; exit 1; }
fi
set +e
out="$("$DS" compare "$PROFILE")"; code=$?
set -e
echo "$out"
[ "$code" -eq 2 ] || { echo "expected compare to exit 2, got $code" >&2; exit 1; }
grep -q "global/window_animation_scale" <<<"$out" || { echo "compare should show the drifted setting" >&2; exit 1; }
"$DS" -f "$PROFILE" apply --yes

step "undo every snapshot"
while "$DS" undo --list | grep -q ' active '; do
  "$DS" undo --yes
done

step "device is back to the baseline"
"$DS" capture -o "$WORK/after.toml"
diff -u "$WORK/before.toml" "$WORK/after.toml"
"$DS" -f "$WORK/before.toml" drift
"$DS" compare "$WORK/before.toml"

if full; then
step "the flag is gone and sync is back on"
[ "$(adb shell device_config get exo droidstate_e2e_probe | tr -d '\r')" = "null" ] || { echo "flag exo/droidstate_e2e_probe should be unset" >&2; exit 1; }
[ "$(adb shell device_config get_sync_disabled_for_tests | tr -d '\r')" = "none" ] || { echo "device_config sync should be enabled again" >&2; exit 1; }
fi

step "re-running undo is a no-op"
"$DS" undo --yes

echo
echo "e2e passed"
