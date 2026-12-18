<div align="center">

<img src="assets/logo.png" alt="droidstate logo" width="180">

# droidstate

### Your phone's setup, as code.

Describe an Android device in one TOML file and droidstate makes the device match it over ADB.<br>
Plan it, apply it, catch drift, undo anything. **No root.**

[![CI](https://github.com/Layfate/droidstate/actions/workflows/ci.yml/badge.svg)](https://github.com/Layfate/droidstate/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Layfate/droidstate?color=3ddc84)](https://github.com/Layfate/droidstate/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/Layfate/droidstate/total?color=3ddc84)](https://github.com/Layfate/droidstate/releases)
[![License](https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-blue)](#-license)
<br>
[![Rust](https://img.shields.io/badge/made%20with-Rust-dea584?logo=rust&logoColor=white)](https://www.rust-lang.org)
[![Android](https://img.shields.io/badge/Android-7%2B-3ddc84?logo=android&logoColor=white)](#%EF%B8%8F-how-it-works)
[![Platforms](https://img.shields.io/badge/runs%20on-Windows%20%7C%20macOS%20%7C%20Linux-555)](https://github.com/Layfate/droidstate/releases/latest)

[**Install**](#-install) · [**Quick start**](#-quick-start) · [**The profile**](#-the-profile) · [**Safety**](#%EF%B8%8F-safety) · [**Automation**](#-automation) · [**Roadmap**](#%EF%B8%8F-roadmap)

</div>

---

```console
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

## ✨ Features

<table>
<tr>
<td width="50%" valign="top">

**📋 Plan before anything changes**<br>
See every change, with the device's current value next to the new one.

**🔁 Idempotent and drift-aware**<br>
Only what differs is touched. `drift` exits `2` when an OTA or a factory reset undid your setup.

**⏪ Undo for everything**<br>
Packages, settings, permissions, app-ops, default apps, dark mode, battery, keyboard, notifications, feature flags, Quick Settings. Journaled as it happens.

**🧩 Composable profiles**<br>
`extends` built-in or shared profiles; the last file to mention something wins.

**📱 One profile, many phones**<br>
`--all-devices` plans every attached phone in parallel, asks once, and keeps a separate undo for each.

</td>
<td width="50%" valign="top">

**📦 Trustworthy installs**<br>
F-Droid, local APKs (including splits) or pinned URLs. Each APK is inspected and can be pinned to its signer.

**🛡️ Hard to brick**<br>
Critical-package list, broad-glob guard, device and hardware guards, post-apply verification.

**📸 Capture and compare**<br>
Write down a phone as it is today, replay it on the next one, and see exactly how two phones differ.

**⚡ Fast, native adb**<br>
Speaks the adb server protocol directly. A 40-app profile plans in about a second.

**🚩 Flags and Quick Settings**<br>
Pin `device_config` feature flags (and stop the server from resetting them), and lay out the Quick Settings tiles.

</td>
</tr>
</table>

## 🤔 Why

Debloat scripts and ADB one-liners are fire-and-forget: they run commands, forget what
they did, can't tell you what changed since, and can't put your setup back on a new
phone. droidstate keeps the *desired state* instead, the way Terraform or a Brewfile
does:

| | Debloat scripts | droidstate |
|---|:---:|:---:|
| Shows what will change before changing it | ❌ | ✅ `plan` |
| Only touches what differs; safe to re-run | ❌ | ✅ |
| Notices when the device drifts (OTA, factory reset) | ❌ | ✅ `drift` |
| Undo | sometimes, for packages | ✅ every change |
| Same setup on a new phone | re-run and hope | ✅ `apply` |
| Shareable, composable profiles | copy-paste lists | ✅ `extends` |
| Guards against bricking | rarely | ✅ |

It complements tools like Shizuku rather than replacing them: Shizuku gives apps
ADB-level access on the phone; droidstate is the reproducible configuration layer you
keep in git.

## 📥 Install

**Prebuilt binaries** for Windows, macOS and Linux (x86_64 and ARM64) are on the
[Releases](https://github.com/Layfate/droidstate/releases/latest) page. Each archive has
signed build provenance, so you can check it was built from this repository:

```sh
gh attestation verify droidstate-v0.4.1-x86_64-unknown-linux-gnu.tar.gz -R Layfate/droidstate
```

**From source** (Rust 1.88+):

```sh
cargo install --git https://github.com/Layfate/droidstate
```

You also need:

- Android [platform-tools](https://developer.android.com/tools/releases/platform-tools)
  for the adb server (droidstate starts it for you if it isn't running)
- USB or wireless debugging enabled on the phone

## 🚀 Quick start

```sh
droidstate devices                      # is the phone visible?
droidstate capture -o droidstate.toml   # write down the phone as it is now
# ...edit droidstate.toml...
droidstate plan                         # what would change
droidstate apply                        # do it (asks first)
droidstate drift                        # later: still in sync?
droidstate undo                         # changed your mind
```

Moving to a new phone? `droidstate capture --portable -o phone.toml` on the old one,
`droidstate -f phone.toml apply` on the new one, then `droidstate compare phone.toml`
to see anything that didn't carry over.

Prefer a clean slate? `droidstate init` writes a commented starter file.

<details>
<summary><b>📶 Wireless debugging (Android 11+)</b></summary>

<br>

```sh
droidstate pair 192.168.1.20:37099 123456   # "Pair device with pairing code" screen
droidstate connect 192.168.1.20:41235       # the port on the Wireless debugging screen
```

</details>

<details>
<summary><b>📱 Several devices at once</b></summary>

<br>

`plan`, `apply`, `drift` and `undo` take `--all-devices`, or several serials
(`-s A -s B` or `-s A,B`). Every device is read in parallel and gets its own plan; `apply`
asks once for all of them, then reports each device as it finishes.

```console
$ droidstate apply --all-devices
...
  R58N12ABCDE    SM-S911B · Android 14 (SDK 34)   9 change(s)
  37081FDJH00ABC Pixel 8 · Android 15 (SDK 35)    in sync
  0123456789AB   Lenovo TB-X606F · Android 10     blocked: 1 problem(s)

Apply to 1 device(s) (skipping 1 blocked or unreachable)? [y/N]
```

- A device whose plan is blocked (a `[device]` guard that doesn't fit, a missing app) or
  that can't be reached is skipped; the others still go ahead.
- Each device gets its own undo snapshot, as if it had been run alone; `undo --all-devices`
  reverts the latest one on each.
- An APK is downloaded once and installed on every device that needs it.
- A phone attached over USB and Wi-Fi at once is only worked on once.
- `drift --all-devices` exits `1` if any device is blocked or unreachable, else `2` if any
  drifted, else `0`. `--json` prints one entry per device.

`DROIDSTATE_DEVICES` sets how many devices are worked on at the same time (default 8).

</details>

<details>
<summary><b>⌨️ All commands</b></summary>

<br>

| Command | What it does |
|---|---|
| `plan` | Show what `apply` would change (`--json` for machines) |
| `apply` | Make the device match the profile; shows the plan and asks first |
| `drift` | Exit `0` in sync, `2` drifted, `1` blocked |
| `undo` | Undo the most recent apply (`--list`, or a snapshot id) |
| ↳ `--all-devices` | Run any of the four above on every attached device (or give several `-s`) |
| `capture` | Write a profile describing the device as it is now (`--portable` for other phones) |
| `compare` | Show what differs between two devices, two profiles, or a device and a profile |
| `validate` | Check a profile for mistakes without touching a device |
| `init` | Write a commented starter `droidstate.toml` |
| `profiles` | List built-in profiles, or print one |
| `inspect` | Show what's inside APK files, including the signer to pin |
| `devices` · `connect` · `disconnect` · `pair` | Manage USB and wireless devices |

</details>

## 📝 The profile

One file describes the whole device. Every table is optional.

| Table | Manages | Applied with |
|---|---|---|
| `extends` | Built-in or local parent profiles | merged in order |
| `[device]` | Guards: manufacturer, model, SDK range, CPU ABI, hardware | checked before anything runs |
| `[packages]` | `remove` / `disable` / `enable`, with `*` globs | `cmd package` |
| `[install]` | Apps from F-Droid, local APKs, HTTPS URLs, or `manual` | package installer session |
| `[settings.*]` | `global`, `secure` and `system` settings | `settings` |
| `[permissions]` | Runtime permission grants and revokes | `pm grant` / `pm revoke` |
| `[appops]` | App-op modes | `cmd appops` |
| `[roles]` | Default apps: browser, dialer, SMS, home, assistant | `cmd role` |
| `[display]` | Dark mode | `cmd uimode` |
| `[battery]` | Battery optimization exemptions | `cmd deviceidle` |
| `[input]` | The default keyboard | `ime` |
| `[notifications]` | Do Not Disturb, notification access, Do Not Disturb access | `cmd notification` |
| `[device_config]` | Feature flags, and whether the server may overwrite them | `device_config` |
| `[quick_settings]` | The Quick Settings tiles, in order | `cmd statusbar` |

<details open>
<summary><b>📄 Full example</b></summary>

<br>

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

[input]
keyboard = "dev.patrickgold.florisboard"   # a package, or "package/.Service" if it has several

[notifications]
do_not_disturb = "off"                             # off | priority | alarms | silence
access = ["nodomain.freeyourgadget.gadgetbridge"]  # may read notifications (watches, KDE Connect)
no_access = ["com.example.nosy"]
dnd_access = ["com.example.bedtime"]               # may turn Do Not Disturb on and off

[device_config]
sync = "disabled"                       # keep Google Play services from resetting flags (Android 12+)
[device_config.activity_manager]
max_cached_processes = 64               # [device_config.<namespace>] flag = value
[device_config.privacy]
location_indicators_enabled = true

[quick_settings]
tiles = ["internet", "bt", "flashlight", "dnd", "dark", "rotation",
         "custom(org.fossify.gallery/.QsTile)"]   # an app's tile, or just "package/.Service"
```

</details>

<details>
<summary><b>🔍 Installs are checked before they happen</b></summary>

<br>

Every APK is opened and inspected first: its package name must match the profile entry,
its minimum SDK must fit the device, its native code must match one of the device's CPU
ABIs (`ro.product.cpu.abilist`, which includes ABIs the device runs through translation),
and hardware it marks as required must be present. With `cert`, the APK's signing
certificate (read from the v3/v2 signature block, or v1 for old APKs) must match the pin;
Android then verifies that signature during install, so a swapped or tampered APK can't
get through.

Local APKs are checked during `plan`; downloads are checked right after they arrive,
before installing. Only a missing hardware feature can be overridden with `--force`.
When F-Droid builds an app once per CPU, droidstate skips builds that don't fit and takes
the next one. After an install without a pin, `apply` prints the signer so you can paste
it into the profile.

```console
$ droidstate inspect app-release.apk
app-release.apk
  package     org.example.app
  version     2.4.1 (code 2041)
  sdk         min 26, target 35
  abis        arm64-v8a, x86_64
  requires    android.hardware.camera
  signer      3f1c7ffbfc802f79250bc6a7ac432361eff88ebd9bf30674e896719ac5ed1216
```

</details>

<details>
<summary><b>🗑️ Removing vs disabling</b></summary>

<br>

`remove` runs `pm uninstall -k --user 0`: the app disappears for your user but stays on
the system image, so `undo`, `enable`, or a factory reset brings it back. `disable`
freezes it in place and is the most conservative choice. Removing an app *you* installed
deletes its APK (data is kept), so droidstate warns that undo can't reinstall it.

</details>

<details>
<summary><b>🌙 Dark mode and battery</b></summary>

<br>

`dark_mode` goes through `cmd uimode night`, which applies immediately (writing the
`ui_night_mode` setting directly often doesn't take effect until a reboot).

`unrestricted` is Settings › Battery › *Unrestricted*: the app is left out of Doze and
App Standby, which keeps messengers and sync apps alive. Apps the system image exempts
can't be put back under optimization over adb, so the plan skips them with a note. To
*restrict* an app instead, use `[appops."<pkg>"] RUN_ANY_IN_BACKGROUND = "ignore"`.

</details>

<details>
<summary><b>⌨️ Keyboard and notifications</b></summary>

<br>

`keyboard` takes the app's package name; droidstate finds its input method, enables it
and makes it the default (`ime enable` + `ime set`). It works for a keyboard the same
profile installs: the input method is looked up right after the install. Undo restores
the previous keyboard and disables the new one again if it wasn't enabled before.

`access` is *notification access* (Settings › Notifications › Device & app notifications),
which smartwatch apps, KDE Connect and automation tools need. `dnd_access` lets an app
turn Do Not Disturb on and off (apps with notification access can do that anyway, so
only other apps need it). `do_not_disturb` sets the mode itself; schedules and
other apps can change it later, which `drift` will report.

Per-channel notification settings (muting one kind of notification from one app) are
not managed: Android has no supported way to change another app's channels over adb.

</details>

<details>
<summary><b>🚩 Feature flags and Quick Settings</b></summary>

<br>

`[device_config.<namespace>]` sets Android's server-controlled feature flags
(`device_config put`, Android 10+). Booleans are written `true` / `false`, the way
Android reads them, and `{ unset = true }` deletes a flag. On phones with Google Play
services, the server pushes its own values over local flags from time to time; that shows
up as drift, and `sync = "disabled"` stops it (`device_config
set_sync_disabled_for_tests persistent`, Android 12+). `"until_reboot"` disables it until
the next restart and `"enabled"` turns it back on. From Android 16, adb may only write
flags in the namespaces Android allowlists for it; a flag outside them fails with
`Permission denial for flag ...`. Flags aren't captured, since most of the
hundreds on a phone are the server's; a disabled sync is.

`[quick_settings] tiles` is the whole layout, in order. Stock tiles use SystemUI's names
(`internet`, `bt`, `flashlight`, `dnd`, `airplane`, `rotation`, `battery`, `dark`,
`location`, `hotspot`, `cast`, ...; `capture` writes your current ones down). App tiles
are `custom(package/.Service)`. On Android 14 and newer SystemUI writes back over direct
changes to the `sysui_qs_tiles` setting, so droidstate goes through SystemUI itself
(`cmd statusbar set-tiles`). Android silently drops tiles it doesn't know and ignores
layouts with fewer than six tiles; the plan warns about short layouts, and `apply`'s
verification reports a tile that didn't stick. Tiles of apps that aren't installed are
left out with a note. Tile names differ between phone makers, so `capture --portable`
leaves the layout out.

</details>

<details>
<summary><b>🔀 Comparing</b></summary>

<br>

`compare` takes any two of: a profile file, a device serial, or `device` (the selected
device, which is also the default for the second side).

```console
$ droidstate compare old-pixel.toml
A old-pixel.toml
B Pixel 9 · Android 16 (SDK 36)  4B021FDJH00XYZ

different
  apps to install
    org.fossify.gallery                 installed                    not installed
  settings
    global/animator_duration_scale      0.5                          1.0
  keyboard
    keyboard                            dev.patrickgold.florisboard  com.google.android.inputmethod.latin

14 more thing(s) on B that A doesn't mention (--all lists them)

Compared: 3 differences (1 app install, 1 setting, 1 keyboard)
```

- **Two devices** compare everything `capture` records (`--all-settings` for every setting).
- **A device and a profile** compare what the profile mentions, like `drift`, but side by
  side and read-only. Globs are expanded against the device.
- **Two profiles** also list what only one of them mentions.

It exits `0` when the two sides match and `2` when they differ; `--json` prints the rows.

</details>

<details>
<summary><b>🧬 How profiles merge</b></summary>

<br>

Files apply in order (parents from `extends` first, then the file itself), and for any
single package, setting, permission, app-op or role the last file to mention it wins.
In package lists an exact name always beats a glob. Within one file, contradictions
(the same package in `remove` and `disable`, a permission both granted and revoked) are
errors.

</details>

### 📚 Built-in profiles

| Profile | What it does |
|---|---|
| `droidstate:fast-animations` | Halve all system animation durations |
| `droidstate:no-animations` | Turn system animations off entirely |
| `droidstate:private-dns-quad9` | Encrypted DNS-over-TLS via Quad9 |
| `droidstate:private-dns-cloudflare` | Encrypted DNS-over-TLS via Cloudflare 1.1.1.1 |
| `droidstate:private-dns-adguard` | Encrypted DNS-over-TLS via AdGuard DNS |
| `droidstate:private-dns-mullvad` | Encrypted DNS-over-TLS via Mullvad DNS |
| `droidstate:facebook-preinstalls` | Disable OEM-preloaded Facebook services |
| `droidstate:google-extras` | Disable optional Google consumer apps |
| `droidstate:samsung-extras` | Disable Bixby, Game Launcher, AR Emoji, ... |

Debloat profiles only ever *disable*, so they are one `undo` away. They live in
[`profiles/`](profiles); new ones are very welcome (see [Contributing](#-contributing)).

## 🛡️ Safety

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
- **Pulled cables are fine.** If the device drops off mid-run, droidstate waits 45 seconds
  for it. If it doesn't come back, the run stops and keeps what it did in the snapshot; a
  command whose result was lost in the drop is journaled too, so undo still covers it.
- **Verify after apply.** The device is re-read after every apply and anything that
  didn't stick is reported.
- **Shared profiles can't run commands.** Every package, setting, permission and op name
  is validated against a strict character set and shell-quoted; APK URLs must be
  `https://` and can be pinned by SHA-256.
- **Installs can't be swapped.** Package name, SDK, CPU and hardware are checked before
  install, and a `cert` pin ties each app to its signer.
- **Hardware guards.** `[device] abi` and `features` keep a profile off devices it
  doesn't fit; `drift` exits `1` (not `0`) when a check is blocked.

## 🤖 Automation

`plan --json` and `drift --json` print machine-readable plans, and `drift` has
script-friendly exit codes, so droidstate slots into scripts, cron jobs and CI device farms:

```sh
droidstate drift || droidstate apply --yes   # self-healing test device
droidstate drift --all-devices --json        # a whole shelf of devices
```

| `drift` exit code | Meaning |
|:---:|---|
| `0` | Device matches the profile |
| `2` | Device drifted |
| `1` | Check was blocked (guard, bad profile, unreachable device) |

<details>
<summary><b>🔧 Environment variables</b></summary>

<br>

| Variable | Purpose |
|---|---|
| `ANDROID_SERIAL` | Default device |
| `ADB_SERVER_SOCKET` / `ANDROID_ADB_SERVER_PORT` | Non-default adb server |
| `DROIDSTATE_HOME` | Where undo snapshots are kept (default: your OS's local data directory) |
| `DROIDSTATE_TRACE=1` | Log every adb command with timings |
| `DROIDSTATE_PARALLEL` | How many adb streams to read with at once (default 4, `1` to disable) |
| `DROIDSTATE_DEVICES` | How many devices `--all-devices` works on at once (default 8) |

</details>

## ⚙️ How it works

droidstate speaks the adb server's own socket protocol on port 5037 (the same one the
`adb` command uses), so USB, Wi-Fi and pairing work exactly as they do for adb, without
parsing `adb` output. Commands run over the v2 shell protocol, which keeps stdout,
stderr and real exit codes apart.

<details>
<summary><b>More detail</b></summary>

<br>

State is read with `cmd package`, `settings`, `dumpsys package`, `cmd appops`,
`cmd role`, `cmd uimode`, `cmd deviceidle`, `ime`, `cmd notification` and `device_config`. Each of those starts a process on the
phone, so reads are batched: permissions for many apps come from one
`dumpsys package packages`, and per-item reads (app-ops, roles, settings, package
lists) run on several adb streams at once. A 40-app profile plans in about a second
(`DROIDSTATE_PARALLEL=1` turns the parallel reads off).

The parsers are tested against real output captured from an Android 15 emulator, and CI
runs the full capture → apply → drift → undo cycle on Android 8 to 16 emulators, drops
the adb connection in the middle of an apply, and checks that the phone ends up
byte-for-byte where it started.

</details>

**Requires** Android 7+ (Android 10+ for default-app roles and `device_config` flags,
Android 12+ for turning off flag sync). The [compatibility matrix](docs/compatibility.md)
lists which Android versions and features CI tests, and the physical devices that have
been verified.

## 🗺️ Roadmap

- [x] Packages, installs, settings, permissions, app-ops and default apps
- [x] Signed, inspected installs with signer pins and split APKs
- [x] Dark mode and battery optimization
- [x] Default keyboard, Do Not Disturb and notification access
- [x] `compare` for devices and profiles; portable captures
- [x] `device_config` feature flags and the Quick Settings layout
- [x] Multi-device plan, apply, drift and undo for families and device farms
- [ ] Verified on physical Pixel, Samsung, Xiaomi/HyperOS and other phones
      ([help wanted](docs/compatibility.md#verifying-a-device))
- [ ] Android TV profiles (TV home screens are already on the critical list); Fire TV and
      Quest once someone can test on the hardware
- [ ] An on-device companion app (via Shizuku) so `apply` works without a computer
- [ ] Wallpaper (`cmd wallpaper` can only dim it; setting one needs the companion app)
- [ ] A community profile index with per-model debloat lists

## 🤝 Contributing

Issues and PRs are welcome, especially **device reports** (run the
[verification steps](docs/compatibility.md#verifying-a-device) on your phone and fill in
the form) and **profiles for specific phones**. A good profile:

- disables rather than removes,
- comments every package with what it is,
- has been tried on a real device.

Run `cargo test` before sending a PR; `tests/e2e.sh` runs the full cycle against a
connected emulator (`E2E_PROFILE=compat` for Android 8 to 10). Security problems go
through [SECURITY.md](SECURITY.md), not public issues.

## 📄 License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

---

<div align="center">

If droidstate saved your setup, consider giving it a ⭐

</div>
