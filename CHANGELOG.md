# Changelog

## [Unreleased]

### Added
- `[display] dark_mode = "on" | "off" | "auto"`, applied with `cmd uimode night` so it
  takes effect immediately; captured and undone like everything else.
- `[battery] unrestricted` / `optimized` package lists: exempt apps from battery
  optimization (Doze) or put them back. Apps the system exempts are skipped with a note.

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
