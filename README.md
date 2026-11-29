<p align="center">
  <img src="assets/logo.png" alt="droidstate logo" width="200">
</p>

# droidstate

**Your phone's setup, as code.** Describe an Android device in one TOML file — which
packages to remove or disable, which apps to install, settings, permissions, app-ops
and default apps — and droidstate makes the device match it over ADB. No root.

```
$ droidstate plan
droidstate Pixel 8 · Android 15 (SDK 35)  37081FDJH00ABC
profile: droidstate:fast-animations + droidstate:private-dns-quad9 + droidstate.toml

  apps to install
    + acr.browser.lightning                         absent -> installed from F-Droid
    + de.markusfisch.android.binaryeye              absent -> installed from F-Droid

  packages
    - com.google.android.apps.youtube.music         enabled -> removed
    - com.google.android.youtube                    enabled -> disabled

  settings
    ~ global/animator_duration_scale                (unset) -> 0.5
    ~ global/private_dns_mode                       (unset) -> hostname
    ~ global/private_dns_specifier                  (unset) -> dns.quad9.net
    ~ system/screen_off_timeout                     30000 -> 120000

  permissions
    - com.android.chrome ACCESS_FINE_LOCATION       granted -> denied
    + de.markusfisch.android.binaryeye CAMERA       (new install) -> granted

  app-ops
    ~ com.google.android.youtube RUN_IN_BACKGROUND  default -> ignore

  default apps
    ~ browser                                       com.android.chrome -> acr.browser.lightning

Plan: 12 changes (2 app installs, 2 packages, 4 settings, 2 permissions, 1 app-op, 1 default app)
```

Then `droidstate apply` makes those changes, verifies the result, and saves an undo
snapshot. `droidstate drift` tells you when an OTA update or a curious relative put
things back. `droidstate undo` reverts the last run, step by step.

## Why

Debloat scripts and ADB one-liners are fire-and-forget: they run commands, forget what
they did, can't tell you what changed since, and can't put your setup back on a new
phone. droidstate keeps the *desired state* instead, the way Terraform or a Brewfile
does:

| | debloat scripts | droidstate |
|---|---|---|
| Shows what will change before changing it | — | `plan` |
| Only touches what differs; safe to re-run | — | yes |
| Notices when the device drifts (OTA, factory reset) | — | `drift` (exit code 2) |
| Undo | sometimes, for packages | every change: packages, settings, permissions, app-ops, default apps, dark mode, battery |
| Same setup on a new phone | re-run and hope | `apply` |
| Shareable, composable profiles | copy-paste lists | `extends = ["droidstate:private-dns-quad9", "../family.toml"]` |
| Guards against bricking | rarely | critical-package list, broad-glob guard, device guards |

It complements tools like Shizuku rather than replacing them: Shizuku gives apps
ADB-level access on the phone; droidstate is the reproducible configuration layer you
keep in git.

## Install

Download a binary for Windows, macOS or Linux from
[Releases](https://github.com/Layfate/Droidstate/releases), or build it:

```sh
cargo install --git https://github.com/Layfate/Droidstate
```

You also need Android [platform-tools](https://developer.android.com/tools/releases/platform-tools)
(for the adb server; droidstate starts it for you if it isn't running) and USB or
wireless debugging enabled on the phone.

## Quick start

```sh
droidstate devices                      # is the phone visible?
droidstate capture -o droidstate.toml   # write down the phone as it is now
# ...edit droidstate.toml...
droidstate plan                         # what would change
droidstate apply                        # do it (asks first)
droidstate drift                        # later: still in sync?
droidstate undo                         # changed your mind
```

Prefer a clean slate? `droidstate init` writes a commented starter file.

Wireless debugging (Android 11+):

```sh
droidstate pair 192.168.1.20:37099 123456   # "Pair device with pairing code" screen
droidstate connect 192.168.1.20:41235       # the port on the Wireless debugging screen
```

## The profile

```toml
# Start from built-in or local profiles; later ones (and this file) win.
extends = ["droidstate:fast-animations", "droidstate:private-dns-quad9"]

# Optional: refuse to apply this file to an incompatible device.
[device]
manufacturer = "Google"
model = ["Pixel 8", "Pixel 8 Pro"]
min_sdk = 30
abi = ["arm64-v8a"]                     # device must run one of these CPU ABIs
features = ["android.hardware.nfc"]     # device must have all of these

[packages]
remove  = ["com.facebook.appmanager", "com.samsung.android.bixby.*"]  # hidden for your user
disable = ["com.google.android.youtube"]                               # frozen in place
enable  = ["com.samsung.android.bixby.wakeup"]                         # exact names beat globs

[install]
"org.fossify.gallery" = "fdroid"                                       # latest from f-droid.org
"com.example.app"     = { apk = "apps/example.apk" }                   # local file
"com.example.split"   = { apk = ["apps/base.apk", "apps/split_config.arm64_v8a.apk"] }  # or a folder
"com.example.other"   = { url = "https://example.com/x.apk", sha256 = "9f86d0…" }
"com.whatsapp"        = "manual"                                       # must be present; never fetched
# Pin the signing certificate on any source (`droidstate inspect app.apk` prints it):
"acr.browser.lightning" = { fdroid = true, cert = "fe63eb794a51ef486d2ab633ed87628c8f7df656fca2d97cb2182610a38aca3b" }

[settings.global]
private_dns_mode = "hostname"
private_dns_specifier = "dns.quad9.net"
[settings.system]
screen_off_timeout = 120000
[settings.secure]
some_key = { unset = true }

[permissions."org.fossify.gallery"]
grant  = ["READ_MEDIA_IMAGES"]          # android.permission. prefix optional
revoke = ["ACCESS_FINE_LOCATION"]

[appops."com.google.android.youtube"]
RUN_IN_BACKGROUND = "ignore"            # allow | ignore | deny | default | foreground

[roles]
browser = "org.mozilla.fennec_fdroid"   # browser | dialer | sms | home | assistant | full role id

[display]
dark_mode = "on"                        # on | off | auto

[battery]
unrestricted = ["org.thoughtcrime.securesms", "com.nextcloud.client"]  # exempt from battery optimization
optimized = ["com.example.app"]                                         # back under battery optimization
```

**Dark mode and battery.** `dark_mode` goes through `cmd uimode night`, which applies
immediately (writing the `ui_night_mode` setting directly often doesn't take effect
until a reboot). `unrestricted` is Settings > Battery > *Unrestricted*: the app is left
out of Doze and App Standby, which keeps messengers and sync apps alive. Apps the system
image exempts can't be put back under optimization over adb, so the plan skips them with
a note. To *restrict* an app instead, use `[appops."<pkg>"] RUN_ANY_IN_BACKGROUND = "ignore"`.

**Installs are checked before they happen.** Every APK is opened and inspected first:
its package name must match the profile entry, its minimum SDK must fit the device, its
native code must match one of the device's CPU ABIs (`ro.product.cpu.abilist`, which
includes ABIs the device runs through translation), and hardware it marks as required
must be present. With `cert`, the APK's signing certificate (read from the v3/v2
signature block, or v1 for old APKs) must match the pin; Android then verifies that
signature during install, so a swapped or tampered APK can't get through. Local APKs are
checked during `plan`; downloads are checked right after they arrive, before installing.
Only a missing hardware feature can be overridden with `--force`. When F-Droid builds an
app once per CPU, droidstate skips builds that don't fit and takes the next one. After
an install without a pin, `apply` prints the signer so you can paste it into the profile.

```
$ droidstate inspect app-release.apk
app-release.apk
  package     org.example.app
  version     2.4.1 (code 2041)
  sdk         min 26, target 35
  abis        arm64-v8a, x86_64
  requires    android.hardware.camera
  signer      3f1c7ffbfc802f79250bc6a7ac432361eff88ebd9bf30674e896719ac5ed1216
```

**Removing vs disabling.** `remove` runs `pm uninstall -k --user 0`: the app disappears
for your user but stays on the system image, so `undo`, `enable`, or a factory reset
brings it back. `disable` freezes it in place and is the most conservative choice.
Removing an app *you* installed deletes its APK (data is kept), so droidstate warns
that undo can't reinstall it.

**Merging.** Files apply in order — parents from `extends` first, then the file itself —
and for any single package, setting, permission, app-op or role the last file to
mention it wins. In package lists an exact name always beats a glob. Within one file,
contradictions (the same package in `remove` and `disable`, a permission both granted
and revoked) are errors.

### Built-in profiles

```
$ droidstate profiles
droidstate:fast-animations         Halve all system animation durations
droidstate:no-animations           Turn system animations off entirely
droidstate:private-dns-quad9       Encrypted DNS-over-TLS via Quad9
droidstate:private-dns-cloudflare  Encrypted DNS-over-TLS via Cloudflare 1.1.1.1
droidstate:private-dns-adguard     Encrypted DNS-over-TLS via AdGuard DNS
droidstate:private-dns-mullvad     Encrypted DNS-over-TLS via Mullvad DNS
droidstate:facebook-preinstalls    Disable OEM-preloaded Facebook services
droidstate:google-extras           Disable optional Google consumer apps
droidstate:samsung-extras          Disable Bixby, Game Launcher, AR Emoji, ...
```

Debloat profiles only ever *disable*, so they are one `undo` away. They live in
[`profiles/`](profiles); new ones are very welcome (see Contributing).

## Safety

droidstate is built to be hard to hurt yourself with:

- **Plan first.** `apply` always shows the plan and asks (unless `--yes`).
- **Critical packages are protected.** Removing or disabling things like SystemUI,
  Settings, the keyboard, the launcher, WebView, Play services, telephony, permission
  and package installers, or adb's own shell is refused unless you pass `--force`.
  Globs silently skip them, along with resource overlays and system providers.
- **Broad globs are refused.** A pattern that would change more than 25 packages
  (say, `com.android.*`) blocks the plan until you list what you mean.
- **Device guards.** `[device]` stops a Samsung profile from landing on a Pixel.
- **Undo for everything.** Each change's inverse is computed from the device's state at
  plan time and journaled *as it happens*, so even an interrupted run can be undone.
  Undo skips steps that are already in effect, so it is safe to run twice.
- **Verify after apply.** The device is re-read after every apply and anything that
  didn't stick is reported.
- **Shared profiles can't run commands.** Every package, setting, permission and op name
  is validated against a strict character set and shell-quoted; APK URLs must be
  `https://` and can be pinned by SHA-256.
- **Installs can't be swapped.** Package name, SDK, CPU and hardware are checked before
  install, and a `cert` pin ties each app to its signer.
- **Hardware guards.** `[device] abi` and `features` keep a profile off devices it
  doesn't fit; `drift` exits `1` (not `0`) when a check is blocked.

## Automation

`drift` exits `0` when in sync, `2` on drift and `1` when the check is blocked, and `plan --json` / `drift --json`
print machine-readable plans, so droidstate slots into scripts, cron jobs and CI device
farms:

```sh
droidstate drift || droidstate apply --yes   # self-healing test device
```

Useful environment variables: `ANDROID_SERIAL` (default device), `ADB_SERVER_SOCKET` /
`ANDROID_ADB_SERVER_PORT` (non-default adb server), `DROIDSTATE_HOME` (where undo
snapshots are kept; defaults to your OS's local data directory), and
`DROIDSTATE_TRACE=1` (log every adb command with timings), and `DROIDSTATE_PARALLEL`
(how many adb streams to read with at once; default 4, `1` to disable).

## How it works

droidstate speaks the adb server's own socket protocol on port 5037 (the same one the
`adb` command uses), so USB, Wi-Fi and pairing work exactly as they do for adb, without
parsing `adb` output. Commands run over the v2 shell protocol, which keeps stdout,
stderr and real exit codes apart. State is read with `cmd package`, `settings`,
`dumpsys package`, `cmd appops` and `cmd role`. Each of those starts a process on the
phone, so reads are batched: permissions for many apps come from one
`dumpsys package packages`, and per-item reads (app-ops, roles, settings, package
lists) run on several adb streams at once. A 40-app profile plans in about a second
(`DROIDSTATE_PARALLEL=1` turns the parallel reads off). The parsers are tested against real
output captured from an Android 15 emulator, and CI runs the full
capture → apply → drift → undo cycle on an emulator and checks that the phone ends up
byte-for-byte where it started.

Requires Android 7+ (Android 10+ for default-app roles).

## Roadmap

- An on-device companion app (via Shizuku) so `apply` works without a computer
- More state: notification channels, `device_config` flags, quick settings tiles, wallpaper
- A community profile index with per-model debloat lists
- Multi-device apply for families and device farms

## Contributing

Issues and PRs are welcome — especially profiles for specific phones. A good profile
disables rather than removes, comments every package with what it is, and has been
tried on a real device. Run `cargo test` before sending a PR; `tests/e2e.sh` runs the
full cycle against a connected emulator.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
