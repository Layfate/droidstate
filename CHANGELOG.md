# Changelog

## [0.4.1] - 2026-12-18

### Security
- serde_json 1.0.157 (from 1.0.154): fixes RUSTSEC-2026-0649 (a `RawValue` built from a
  `Map` skipped validation) and RUSTSEC-2026-0650 (stack overflow on deeply nested
  input). 0.4.0's `Cargo.lock` was updated on December 11; this release ships it, and
  `Cargo.toml` now requires the fixed version.
- serde 1.0.230 and sha2 0.11.3: the versions 0.4.0 locked (serde 1.0.229, sha2 0.11.2)
  have been yanked from crates.io.
- Release archives come with signed build provenance (`gh attestation verify <file> -R
  Layfate/droidstate`). The release workflow is read-only except for the job that
  publishes, and CI checks dependencies against the RustSec advisory database
  (cargo-deny) on every push.

### Fixed
- A device that disconnects mid-`apply` and doesn't come back within 45 seconds now
  stops the run at once, with a message saying what to do next. It used to wait another
  45 seconds (up to several minutes, with read retries) for every remaining change, and
  then fail verification without a summary. `undo` stops the same way and keeps every
  step it didn't finish for the next run.
- A command whose result was lost when the connection dropped (the cable came out after
  the command reached the phone) is now journaled in the undo snapshot. It used to be
  left out, so `undo` couldn't revert it if it had taken effect. Undo checks each step
  against the device first, so a command that never ran is skipped.
- Disabling and re-enabling a package works on Android 8.x: it fails there with
  `Unknown command: disable-user`, because only `pm` has these commands before
  Android 9. droidstate now uses `pm`, which is the same command from Android 9 on.
- A captured profile with a debug Quick Settings tile such as `dbg:mem` (emulators and
  debug builds have them) can be read back. `:` used to be refused in tile names.
- The end-to-end test's feature flag is in the `exo` namespace: Android 16 refuses adb
  writes to flags outside an allowlist. The README says so.
- A change that fails with a Java exception now shows the exception's message, such as
  `java.lang.SecurityException: ...`, not only `Exception occurred while executing`.

### Changed
- `rust-version = "1.88"` is declared in `Cargo.toml` and checked in CI.
- CI runs the end-to-end cycle on Android 8.0, 10, 12, 13, 15 and 16 emulators (only 15
  before), and drops the adb connection in the middle of an `apply` to check that undo
  still restores the device. See [docs/compatibility.md](docs/compatibility.md).
- GitHub Actions updated to versions that run on Node.js 24 and pinned to commits.

## [0.4.0] - 2026-11-30

### Added
- Multi-device runs: `plan`, `apply`, `drift` and `undo` take `--all-devices`, or
  several serials (`-s A -s B` / `-s A,B`). Devices are read in parallel, `apply` asks
  once for all of them, blocked or unreachable devices are skipped while the rest go
  ahead, and each device keeps its own undo snapshot. A summary line per device closes
  every run; `--json` prints one entry per device. `drift` exits `1` if any device is
  blocked or unreachable, else `2` if any drifted. `DROIDSTATE_DEVICES` sets how many
  devices are worked on at once (default 8).
- `[device_config.<namespace>]`: Android feature flags (`device_config`, Android 10+),
  planned, verified, compared and undone like settings. `[device_config] sync =
  "disabled" | "until_reboot" | "enabled"` controls whether Google Play services may
  overwrite them (Android 12+); a plan that sets flags with sync on says so.
- `[quick_settings] tiles`: the Quick Settings layout, in order, set through SystemUI
  (`cmd statusbar set-tiles`), because Android 14+ writes back over direct edits to
  `sysui_qs_tiles`. App tiles are `custom(package/.Service)`. Tiles of apps that aren't
  installed are left out with a note, and layouts under six tiles get a warning.
- `capture` records the tile layout (not with `--portable`) and a disabled flag sync.

### Changed
- Undo snapshots are kept per hardware serial *and* `android_id`. Devices that share a
  serial (identical emulators, and cheap phones and TV boxes that all report
  `0123456789ABCDEF`) used to share one undo history. Snapshots from 0.3 and older are
  still found and undone.
- When one run installs the same APK on several devices, it is downloaded once.

### Fixed
- A few messages (the keyboard error, the warning about removing an app you installed,
  the battery note, and `compare --help`) had long runs of spaces in the middle.
- `device_config delete` and other commands that print `Failed to ...` with exit code 0
  are now reported as failures.

## [0.3.0] - 2026-11-29

### Added
- `droidstate compare A [B]`: what differs between two devices, two profiles, or a
  device and a profile, side by side. Each side is a profile file, a device serial, or
  `device`. Exits `0` when they match and `2` when they differ; `--json`, `--all`,
  `--all-settings`.
- `capture --portable`: no `[device]` guard, and apps are looked up on F-Droid, so the
  capture sets up a different phone.
- `[input] keyboard`: the default keyboard, by package (or `package/.Service`). Works for
  a keyboard installed by the same profile; undo restores the previous one.
- `[notifications]`: `do_not_disturb` (off / priority / alarms / silence), `access` /
  `no_access` (notification access) and `dnd_access` / `no_dnd_access`.
- `[display] dark_mode = "on" | "off" | "auto"`, applied with `cmd uimode night` so it
  takes effect immediately; captured and undone like everything else.
- `[battery] unrestricted` / `optimized` package lists: exempt apps from battery
  optimization (Doze) or put them back. Apps the system exempts are skipped with a note.
- `capture` records the keyboard and notification settings too.

### Changed
- Android TV, Google TV, Fire TV and Quest home screens (and Android TV Settings) are on
  the critical-package list, so a glob can't remove them.
- `capture` reads settings and default apps in parallel.

## [0.2.0] - 2026-11-29

### Added
- APK inspection before every install: package name, min SDK, CPU ABIs
  (including translated ones), required hardware, and signing certificate
  (APK Signature Scheme v3/v2, or v1). Local APKs are checked during `plan`.
- `cert = "<sha256>"` signer pins on any install source (`fdroid`, `apk`, `url`).
  `apply` prints the signer of unpinned installs so they can be pinned.
- Split APKs: `apk = ["base.apk", "split.apk"]` or a folder, installed in one
  package-installer session that is abandoned on any failure.
- `[device] abi` and `features` hardware guards.
- `droidstate inspect <apk>...` shows package, versions, SDK range, ABIs,
  required features and the signer, with a ready-to-paste profile line.
- Download progress for APKs; F-Droid builds for the wrong CPU are skipped
  before installing anything.

### Changed
- `plan` is about 2x faster on a 40-app profile (1.9 s -> 0.9 s on an emulator; more
  over Wi-Fi): permissions for many apps come from one `dumpsys package packages`
  (apps it can't fully answer for, like shared-user system apps, are still read one
  by one), and app-ops, roles, settings and package lists are read in parallel.
  Plans are identical to before. `DROIDSTATE_PARALLEL` controls the parallelism (default 4). Read-only queries are
  retried when the device drops a stream; changes are never retried.
- `plan` and `drift` exit `1` when the plan is blocked, and a blocked plan no
  longer claims the device "matches the profile".
- `{ fdroid = true }` and `{ manual = true }` table forms, so they can carry a pin.

### Fixed
- A download whose connection goes quiet now fails after 60 seconds and is retried,
  instead of hanging for up to 30 minutes.

## [0.1.0] - 2026-11-29

First release.

- `plan`, `apply`, `drift`, `undo`, `capture`, `validate`, `init` and `profiles` commands.
- Manages packages (remove for user, disable, enable, with `*` globs), app installs
  (F-Droid, local APK, pinned HTTPS URL), `global`/`secure`/`system` settings,
  runtime permissions, app-ops and default-app roles.
- Profiles compose with `extends`, including nine built-in profiles (animations,
  private DNS providers, Facebook/Google/Samsung extras).
- Undo snapshots journaled during apply; undo is idempotent.
- Safety: critical-package protection, broad-glob guard, device guards, input
  validation and shell quoting for shared profiles, post-apply verification.
- Native adb server protocol client (USB and wireless), plus `devices`, `connect`,
  `disconnect` and `pair`.
