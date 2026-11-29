# Changelog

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
