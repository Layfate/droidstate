# Device compatibility

What droidstate is known to work on, how that is known, and how to add a
device to the list.

Every result here comes from somewhere you can check: a CI run, or a device
report linked from the table. Nothing is listed as working because it
*should* work.

## Android versions

droidstate refuses devices older than Android 7 (it needs adb's v2 shell
protocol). Above that, CI runs the full end-to-end cycle on a stock
`google_apis` x86_64 emulator for each version marked below, on every push
and pull request (the `e2e` jobs in [`ci.yml`](../.github/workflows/ci.yml)):

> capture → apply → drift → compare → undo, with the adb connection dropped
> repeatedly in the middle of an `apply`, and the device must end up
> byte-for-byte where it started.

| Android | API | Status |
|---|:---:|---|
| 16 | 36 | ✅ CI, full profile |
| 15 | 35 | ✅ CI, full profile |
| 14 | 34 | Not tested |
| 13 | 33 | ✅ CI, compat profile |
| 12L | 32 | Not tested |
| 12 | 31 | ✅ CI, compat profile |
| 11 | 30 | Not tested |
| 10 | 29 | ✅ CI, compat profile |
| 8.1 – 9 | 27 – 28 | Not tested |
| 8.0 | 26 | ✅ CI, compat profile |
| 7.0 – 7.1 | 24 – 25 | Allowed, not tested |
| 6 and older | ≤ 23 | Refused |

The **full profile** ([`tests/e2e/droidstate.toml`](../tests/e2e/droidstate.toml))
touches every kind of state droidstate manages, including F-Droid installs,
default apps, the keyboard, notifications, feature flags and Quick Settings.
The **compat profile** ([`tests/e2e/compat.toml`](../tests/e2e/compat.toml))
covers what every Android 8+ image has: package disable, local and split APK
installs with signer pins, settings, runtime permissions, app-ops and battery
exemptions.

### Features by Android version

"Enforced" minimums are checked by droidstate itself: a plan that needs a
newer Android is blocked with a message saying so. Other features aren't
version-gated in the code; the CI column is the evidence for them.

| Profile table | Minimum Android | Tested in CI on |
|---|---|---|
| `[packages]` | 7 | 8.0, 10, 12, 13, 15, 16 |
| `[install]`: local APKs and splits, signer pins | 7 | 8.0, 10, 12, 13, 15, 16 |
| `[install]`: F-Droid | 7 | 15, 16 |
| `[settings.*]` | 7 | 8.0, 10, 12, 13, 15, 16 |
| `[permissions]` | 7 | 8.0, 10, 12, 13, 15, 16 |
| `[appops]` | 7 | 8.0, 10, 12, 13, 15, 16 |
| `[battery]` | 7 | 8.0, 10, 12, 13, 15, 16 |
| `[roles]` (default apps) | 10 (`cmd role`) | 15, 16 |
| `[display] dark_mode` | 10 for a system-wide dark theme | 15, 16 |
| `[input] keyboard` | 7 | 15, 16 |
| `[notifications]` | 7 | 15, 16 |
| `[device_config.*]` flags | 10, enforced; 16 allows only allowlisted namespaces | 15, 16 |
| `[device_config] sync` | 12, enforced | 15, 16 |
| `[quick_settings]` | 7 | 15, 16 |
| Undo after a dropped connection | 7 | 8.0, 10, 12, 13, 15, 16 |

## Phones and tablets

Emulators run stock Android. Phone makers change system apps, settings and
sometimes how adb commands behave, so physical devices are tracked
separately. **None has been verified yet**: this is where reports go.

| Maker / software | Device | Android | Result | Report |
|---|---|---|---|---|
| Google Pixel | | | Not yet verified | |
| Samsung (One UI) | | | Not yet verified | |
| Xiaomi / Redmi / POCO (HyperOS, MIUI) | | | Not yet verified | |
| OnePlus (OxygenOS) | | | Not yet verified | |
| Motorola | | | Not yet verified | |
| Other | | | | |

### Known setup by maker

- **Xiaomi, Redmi and POCO (HyperOS and MIUI):** besides *USB debugging*,
  turn on *USB debugging (Security settings)* and *Install via USB* in
  Developer options. Without the first, Android refuses permission grants and
  settings changes over adb; without the second, it refuses installs. The
  phone may ask you to sign in to a Mi account to turn them on.

## Verifying a device

Use a phone you don't mind resetting, or one with a backup. Everything below
is undoable, and the last step checks that it was.

1. **Baseline.** `droidstate capture -o before.toml`
2. **Plan and apply** your own profile, or
   [`tests/e2e/compat.toml`](../tests/e2e/compat.toml) from a clone of this
   repository (it only installs two tiny test apps and changes a few
   settings):
   ```sh
   droidstate -f tests/e2e/compat.toml plan
   droidstate -f tests/e2e/compat.toml apply
   ```
   Note anything reported as failed, or still pending after apply.
3. **Drift.** `droidstate -f tests/e2e/compat.toml drift` must exit `0`.
4. **Undo with a disconnect.** Apply again after `droidstate undo`, and pull
   the USB cable (or turn Wi-Fi off, for wireless debugging) while `apply` is
   running. droidstate waits 45 seconds for the device to come back, then
   stops and keeps what it did in a snapshot. Reconnect, then run
   `droidstate undo` until `droidstate undo --list` shows nothing active.
5. **Back where it started.** `droidstate -f before.toml drift` must exit
   `0`, and `droidstate compare before.toml` must show no differences.

Then [open a device report](https://github.com/Layfate/droidstate/issues/new?template=device-report.yml)
with the results. The form asks for the details above, and a debloat profile
that worked on the phone is welcome as a pull request to
[`profiles/`](../profiles).
