//! Everything droidstate knows about Android itself: how to read state from
//! `cmd package`, `settings`, `dumpsys`, `cmd appops` and `cmd role`, and the
//! [`Action`]s that change it.
//!
//! Profiles are shared between people, so every name that ends up in a shell
//! command is validated against a strict character set *and* single-quoted.

use crate::adb::{AdbServer, ShellOutput};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

// ---------------------------------------------------------------- validation

/// Quote a string for the device's POSIX shell.
pub fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn all_chars(s: &str, ok: impl Fn(char) -> bool) -> bool {
    !s.is_empty() && s.chars().all(ok)
}

/// Java-style package name. `allow_glob` permits `*` wildcards.
pub fn valid_package(s: &str, allow_glob: bool) -> bool {
    all_chars(s, |c| {
        c.is_ascii_alphanumeric() || c == '_' || c == '.' || (allow_glob && c == '*')
    }) && !s.starts_with('.')
}

pub fn valid_setting_key(s: &str) -> bool {
    all_chars(s, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | ':' | '/')
    })
}

pub fn valid_permission(s: &str) -> bool {
    all_chars(s, |c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

pub fn valid_appop(s: &str) -> bool {
    all_chars(s, |c| {
        c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'
    })
}

pub const APPOP_MODES: &[&str] = &["allow", "ignore", "deny", "default", "foreground"];

/// `CAMERA` -> `android.permission.CAMERA`; dotted names pass through.
pub fn normalize_permission(s: &str) -> String {
    if s.contains('.') {
        s.to_string()
    } else {
        format!("android.permission.{s}")
    }
}

/// Short role names users actually type, mapped to Android role ids.
pub const ROLE_ALIASES: &[(&str, &str)] = &[
    ("browser", "android.app.role.BROWSER"),
    ("dialer", "android.app.role.DIALER"),
    ("sms", "android.app.role.SMS"),
    ("home", "android.app.role.HOME"),
    ("launcher", "android.app.role.HOME"),
    ("assistant", "android.app.role.ASSISTANT"),
    ("call-screening", "android.app.role.CALL_SCREENING"),
    ("emergency", "android.app.role.EMERGENCY"),
    ("notes", "android.app.role.NOTES"),
    ("wallet", "android.app.role.WALLET"),
];

pub fn normalize_role(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    ROLE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == lower)
        .map(|(_, id)| id.to_string())
        .unwrap_or_else(|| s.to_string())
}

pub fn role_alias(id: &str) -> &str {
    ROLE_ALIASES
        .iter()
        .find(|(_, rid)| *rid == id)
        .map(|(alias, _)| *alias)
        .unwrap_or(id)
}

/// Simple `*` glob matching for package patterns.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(idx) => rest = &rest[idx + part.len()..],
                None => return false,
            }
        }
    }
    true
}

// --------------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Namespace {
    Global,
    Secure,
    System,
}

impl Namespace {
    pub const ALL: [Namespace; 3] = [Namespace::Global, Namespace::Secure, Namespace::System];
    pub fn as_str(self) -> &'static str {
        match self {
            Namespace::Global => "global",
            Namespace::Secure => "secure",
            Namespace::System => "system",
        }
    }
}

impl fmt::Display for Namespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// The adb serial used to reach the device (may be an ip:port).
    pub serial: String,
    /// `ro.serialno`: stable across USB and wireless connections.
    pub hardware_serial: String,
    pub manufacturer: String,
    pub model: String,
    pub sdk: u32,
    pub release: String,
    /// `ro.product.cpu.abilist`, best first. Includes ABIs the device can
    /// run through translation (e.g. arm64-v8a on x86_64 emulators).
    #[serde(default)]
    pub abis: Vec<String>,
}

impl DeviceInfo {
    pub fn from_getprop(serial: &str, props: &BTreeMap<String, String>) -> Self {
        let p = |k: &str| props.get(k).cloned().unwrap_or_default();
        DeviceInfo {
            serial: serial.to_string(),
            hardware_serial: p("ro.serialno"),
            manufacturer: p("ro.product.manufacturer"),
            model: p("ro.product.model"),
            sdk: p("ro.build.version.sdk").parse().unwrap_or(0),
            release: p("ro.build.version.release"),
            abis: p("ro.product.cpu.abilist")
                .split(',')
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_string)
                .collect(),
        }
    }

    /// A key for per-device snapshot storage.
    pub fn storage_key(&self) -> String {
        let raw = if self.hardware_serial.is_empty() {
            &self.serial
        } else {
            &self.hardware_serial
        };
        raw.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    pub fn label(&self) -> String {
        let name = if self.model.is_empty() {
            "Android device"
        } else {
            &self.model
        };
        format!("{name} · Android {} (SDK {})", self.release, self.sdk)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PkgState {
    /// Not on the device at all.
    Absent,
    /// On the system image but uninstalled for user 0 (`pm uninstall --user 0`).
    Removed,
    Disabled,
    Enabled,
}

impl fmt::Display for PkgState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PkgState::Absent => "absent",
            PkgState::Removed => "removed",
            PkgState::Disabled => "disabled",
            PkgState::Enabled => "enabled",
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct PackageInventory {
    /// Every package the device knows, including ones removed for the user.
    pub known: BTreeSet<String>,
    /// Installed for user 0.
    pub installed: BTreeSet<String>,
    pub disabled: BTreeSet<String>,
    /// Installed for user 0 and not part of the system image.
    pub third_party: BTreeSet<String>,
    /// Part of the system image (whether or not removed for the user).
    pub system: BTreeSet<String>,
}

impl PackageInventory {
    pub fn state(&self, pkg: &str) -> PkgState {
        if self.installed.contains(pkg) {
            if self.disabled.contains(pkg) {
                PkgState::Disabled
            } else {
                PkgState::Enabled
            }
        } else if self.system.contains(pkg) {
            PkgState::Removed
        } else {
            // A user app "removed" with `uninstall -k --user 0` leaves only
            // its data behind; the APK is gone, so it counts as absent.
            PkgState::Absent
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PkgPermissions {
    pub requested: BTreeSet<String>,
    /// Permission -> granted, for user 0 (runtime) plus install-time ones.
    pub granted: BTreeMap<String, bool>,
}

impl PkgPermissions {
    pub fn is_granted(&self, perm: &str) -> bool {
        self.granted.get(perm).copied().unwrap_or(false)
    }
}

// ------------------------------------------------------------------- parsing

pub fn parse_package_list(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("package:"))
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// `getprop` prints `[key]: [value]` lines.
pub fn parse_getprop(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let (k, v) = l.split_once("]: [")?;
            Some((
                k.strip_prefix('[')?.to_string(),
                v.strip_suffix(']')?.to_string(),
            ))
        })
        .collect()
}

/// `settings list <ns>` prints `key=value` lines.
pub fn parse_settings_list(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| valid_setting_key(k))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Pull requested and granted permissions for `pkg` out of
/// `dumpsys package <pkg>`. Returns `None` if the package block is missing.
pub fn parse_dumpsys_permissions(text: &str, pkg: &str) -> Option<PkgPermissions> {
    parse_permission_block(text, pkg).map(|(p, _)| p)
}

/// Like [`parse_dumpsys_permissions`] for the all-packages dump
/// (`dumpsys package packages`). That dump has no "requested permissions"
/// list, and apps sharing a user ID list no permissions of their own, so
/// the second value says whether this block can be trusted on its own.
pub fn parse_full_dump_permissions(text: &str, pkg: &str) -> Option<(PkgPermissions, bool)> {
    parse_permission_block(text, pkg)
}

fn parse_permission_block(text: &str, pkg: &str) -> Option<(PkgPermissions, bool)> {
    let header = format!("Package [{pkg}]");
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim_start().starts_with(&header))?;
    let base = indent_of(lines[start]);
    let block: Vec<&str> = lines[start + 1..]
        .iter()
        .take_while(|l| l.trim().is_empty() || indent_of(l) > base)
        .copied()
        .collect();

    let mut out = PkgPermissions::default();
    // Which list are we inside, and at what indent did it start?
    #[derive(PartialEq)]
    enum Sec {
        None,
        Requested,
        Install,
        Runtime,
    }
    let mut sec = Sec::None;
    let mut sec_indent = 0;
    let mut user0 = false;
    let mut shared_user = false;
    let mut has_lists = false;
    for line in block {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("sharedUser=") {
            shared_user = true;
        }
        if matches!(t, "install permissions:" | "runtime permissions:") {
            has_lists = true;
        }
        let ind = indent_of(line);
        if sec != Sec::None && ind <= sec_indent {
            sec = Sec::None;
        }
        if let Some(rest) = t.strip_prefix("User ") {
            user0 = rest.starts_with("0:");
            continue;
        }
        match t {
            "requested permissions:" => {
                sec = Sec::Requested;
                sec_indent = ind;
                continue;
            }
            "install permissions:" => {
                sec = Sec::Install;
                sec_indent = ind;
                continue;
            }
            "runtime permissions:" => {
                sec = Sec::Runtime;
                sec_indent = ind;
                continue;
            }
            _ => {}
        }
        match sec {
            Sec::Requested => {
                // "android.permission.CAMERA" or "...: restricted=true"
                let name = t.split([':', ' ', ',']).next().unwrap_or("");
                if valid_permission(name) {
                    out.requested.insert(name.to_string());
                }
            }
            Sec::Install | Sec::Runtime => {
                if sec == Sec::Runtime && !user0 {
                    continue;
                }
                if let Some((name, rest)) = t.split_once(": granted=") {
                    let granted = rest.starts_with("true");
                    out.granted.insert(name.to_string(), granted);
                }
            }
            Sec::None => {}
        }
    }
    Some((out, has_lists && !shared_user))
}

/// `cmd appops get <pkg> <OP>` prints e.g.
/// `RUN_IN_BACKGROUND: ignore; time=+1d2h ago` or `No operations.`
/// A per-uid mode (`Uid mode: OP: ignore`) is used when there is no
/// package mode, because it is what the system enforces.
pub fn parse_appop(text: &str, op: &str) -> String {
    let prefix = format!("{op}: ");
    let mut uid_mode = None;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Uid mode: ") {
            if let Some(m) = rest.strip_prefix(&prefix) {
                uid_mode = Some(mode_word(m));
            }
            continue;
        }
        if let Some(m) = t.strip_prefix(&prefix) {
            return mode_word(m);
        }
    }
    uid_mode.unwrap_or_else(|| "default".to_string())
}

fn mode_word(s: &str) -> String {
    s.split([';', ' '])
        .next()
        .unwrap_or("default")
        .trim()
        .to_string()
}

/// `cmd role get-role-holders` prints holders separated by `;` or newlines.
pub fn parse_role_holders(text: &str) -> Vec<String> {
    text.split([';', '\n'])
        .map(str::trim)
        .filter(|s| valid_package(s, false))
        .map(str::to_string)
        .collect()
}

/// `cmd uimode night` prints `Night mode: yes`.
pub fn parse_night_mode(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let m = l.trim().strip_prefix("Night mode:")?.trim();
        (!m.is_empty() && m.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .then(|| m.to_string())
    })
}

/// How a `cmd uimode night` word reads in a plan.
pub fn night_mode_label(mode: &str) -> &str {
    match mode {
        "yes" => "on",
        "no" => "off",
        other => other,
    }
}

/// Apps exempt from battery optimization (Settings > Battery > Unrestricted).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PowerWhitelist {
    /// Added by the user (or adb); can be removed.
    pub user: BTreeSet<String>,
    /// Exempted by the system image; adb can't take these out.
    pub system: BTreeSet<String>,
}

impl PowerWhitelist {
    pub fn contains(&self, pkg: &str) -> bool {
        self.user.contains(pkg) || self.system.contains(pkg)
    }
}

/// `cmd deviceidle whitelist` prints `user,pkg,uid` / `system,pkg,uid`
/// lines. `system-excidle` is a different list (exempt only from light idle
/// in some cases) and isn't what Settings shows as "Unrestricted".
pub fn parse_power_whitelist(text: &str) -> PowerWhitelist {
    let mut w = PowerWhitelist::default();
    for line in text.lines() {
        let mut parts = line.trim().split(',');
        let (Some(kind), Some(pkg)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !valid_package(pkg, false) {
            continue;
        }
        match kind {
            "user" => w.user.insert(pkg.to_string()),
            "system" => w.system.insert(pkg.to_string()),
            _ => false,
        };
    }
    w
}

// ------------------------------------------------------------------- actions

/// Where an app to install comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    /// Latest suggested version from f-droid.org.
    Fdroid,
    /// Local APK files: one APK, or a base APK plus its splits (relative
    /// paths resolve against the profile file; a folder means every .apk in it).
    Apk { paths: Vec<String> },
    /// An APK downloaded over HTTPS, optionally pinned by SHA-256.
    Url { url: String, sha256: Option<String> },
    /// Must already be installed; droidstate never fetches it.
    Manual,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Fdroid => f.write_str("F-Droid"),
            Source::Apk { paths } => {
                let name = |p: &String| {
                    std::path::Path::new(p)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.clone())
                };
                match paths.as_slice() {
                    [one] => write!(f, "{}", name(one)),
                    [first, rest @ ..] => write!(f, "{} + {} split(s)", name(first), rest.len()),
                    [] => f.write_str("(no files)"),
                }
            }
            Source::Url { url, .. } => write!(f, "{url}"),
            Source::Manual => f.write_str("manual"),
        }
    }
}

/// One concrete change to a device. Every plan step and every undo entry is
/// a list of these, so they are serialized into snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum Action {
    /// `pm uninstall -k --user 0`: hides a system app; reversible.
    RemoveForUser {
        package: String,
    },
    /// `cmd package install-existing`: brings a removed system app back.
    RestoreForUser {
        package: String,
    },
    Disable {
        package: String,
    },
    Enable {
        package: String,
    },
    InstallApk {
        package: String,
        source: Source,
        /// Required SHA-256 of the signing certificate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cert: Option<String>,
    },
    /// Full uninstall; only ever used to undo an install droidstate did.
    Uninstall {
        package: String,
    },
    PutSetting {
        namespace: Namespace,
        key: String,
        value: String,
    },
    DeleteSetting {
        namespace: Namespace,
        key: String,
    },
    Grant {
        package: String,
        permission: String,
    },
    Revoke {
        package: String,
        permission: String,
    },
    SetAppop {
        package: String,
        op: String,
        mode: String,
    },
    AddRoleHolder {
        role: String,
        package: String,
    },
    RemoveRoleHolder {
        role: String,
        package: String,
    },
    /// `cmd uimode night <mode>`: dark theme on, off or automatic.
    SetNightMode {
        mode: String,
    },
    /// `cmd deviceidle whitelist +pkg`: exempt from battery optimization.
    BatteryUnrestrict {
        package: String,
    },
    /// `cmd deviceidle whitelist -pkg`: back under battery optimization.
    BatteryOptimize {
        package: String,
    },
}

impl Action {
    /// The shell command for this action, or `None` for [`Action::InstallApk`]
    /// which streams an APK instead.
    pub fn command(&self) -> Option<String> {
        Some(match self {
            Action::RemoveForUser { package } => {
                format!("cmd package uninstall -k --user 0 {}", q(package))
            }
            Action::RestoreForUser { package } => {
                format!("cmd package install-existing --user 0 {}", q(package))
            }
            Action::Disable { package } => {
                format!("cmd package disable-user --user 0 {}", q(package))
            }
            Action::Enable { package } => format!("cmd package enable --user 0 {}", q(package)),
            Action::InstallApk { .. } => return None,
            Action::Uninstall { package } => format!("cmd package uninstall {}", q(package)),
            Action::PutSetting {
                namespace,
                key,
                value,
            } => format!("settings put {namespace} {} {}", q(key), q(value)),
            Action::DeleteSetting { namespace, key } => {
                format!("settings delete {namespace} {}", q(key))
            }
            Action::Grant {
                package,
                permission,
            } => format!("pm grant --user 0 {} {}", q(package), q(permission)),
            Action::Revoke {
                package,
                permission,
            } => format!("pm revoke --user 0 {} {}", q(package), q(permission)),
            Action::SetAppop { package, op, mode } => {
                format!(
                    "cmd appops set --user 0 {} {} {}",
                    q(package),
                    q(op),
                    q(mode)
                )
            }
            Action::AddRoleHolder { role, package } => {
                format!(
                    "cmd role add-role-holder --user 0 {} {}",
                    q(role),
                    q(package)
                )
            }
            Action::RemoveRoleHolder { role, package } => {
                format!(
                    "cmd role remove-role-holder --user 0 {} {}",
                    q(role),
                    q(package)
                )
            }
            Action::SetNightMode { mode } => format!("cmd uimode night {}", q(mode)),
            Action::BatteryUnrestrict { package } => {
                format!("cmd deviceidle whitelist {}", q(&format!("+{package}")))
            }
            Action::BatteryOptimize { package } => {
                format!("cmd deviceidle whitelist {}", q(&format!("-{package}")))
            }
        })
    }

    /// The app this action is about, if any.
    pub fn target_package(&self) -> Option<&str> {
        match self {
            Action::RemoveForUser { package }
            | Action::RestoreForUser { package }
            | Action::Disable { package }
            | Action::Enable { package }
            | Action::InstallApk { package, .. }
            | Action::Uninstall { package }
            | Action::Grant { package, .. }
            | Action::Revoke { package, .. }
            | Action::SetAppop { package, .. }
            | Action::AddRoleHolder { package, .. }
            | Action::RemoveRoleHolder { package, .. }
            | Action::BatteryUnrestrict { package }
            | Action::BatteryOptimize { package } => Some(package),
            Action::PutSetting { .. }
            | Action::DeleteSetting { .. }
            | Action::SetNightMode { .. } => None,
        }
    }

    /// Short human description, used in snapshots and progress output.
    pub fn describe(&self) -> String {
        match self {
            Action::RemoveForUser { package } => format!("remove {package}"),
            Action::RestoreForUser { package } => format!("restore {package}"),
            Action::Disable { package } => format!("disable {package}"),
            Action::Enable { package } => format!("enable {package}"),
            Action::InstallApk {
                package, source, ..
            } => format!("install {package} from {source}"),
            Action::Uninstall { package } => format!("uninstall {package}"),
            Action::PutSetting {
                namespace,
                key,
                value,
            } => format!("set {namespace}/{key} = {value}"),
            Action::DeleteSetting { namespace, key } => format!("unset {namespace}/{key}"),
            Action::Grant {
                package,
                permission,
            } => format!("grant {permission} to {package}"),
            Action::Revoke {
                package,
                permission,
            } => format!("revoke {permission} from {package}"),
            Action::SetAppop { package, op, mode } => format!("appop {op}={mode} for {package}"),
            Action::AddRoleHolder { role, package } => {
                format!("make {package} the {} app", role_alias(role))
            }
            Action::RemoveRoleHolder { role, package } => {
                format!("remove {package} as {} app", role_alias(role))
            }
            Action::SetNightMode { mode } => format!("dark mode {}", night_mode_label(mode)),
            Action::BatteryUnrestrict { package } => {
                format!("exempt {package} from battery optimization")
            }
            Action::BatteryOptimize { package } => {
                format!("put {package} back under battery optimization")
            }
        }
    }
}

/// Did a command that should change state actually fail? Android tools are
/// inconsistent: some exit non-zero, some print `Failure [...]` with exit 0.
pub fn output_failed(out: &ShellOutput) -> Option<String> {
    let text = out.combined();
    let bad = out.exit_code != 0
        || text.lines().any(|l| {
            let l = l.trim_start();
            l.starts_with("Failure")
                || l.starts_with("Error")
                || l.starts_with("Exception")
                || l.starts_with("java.lang.")
                || l.contains("Exception occurred")
                || l.contains("Exception: ")
                || l.starts_with("Unknown package")
                || l.starts_with("Bad argument")
        });
    bad.then(|| {
        if text.is_empty() {
            format!("exit code {}", out.exit_code)
        } else {
            text
        }
    })
}

// -------------------------------------------------------------------- target

/// What droidstate needs from a device. [`AdbTarget`] is the real one; tests
/// use an in-memory fake.
pub trait Target {
    fn info(&self) -> Result<DeviceInfo>;
    fn packages(&self) -> Result<PackageInventory>;
    fn settings(&self, ns: Namespace) -> Result<BTreeMap<String, String>>;
    /// `None` when the package isn't installed.
    fn permissions(&self, pkg: &str) -> Result<Option<PkgPermissions>>;
    fn appop(&self, pkg: &str, op: &str) -> Result<String>;
    fn role_holders(&self, role: &str) -> Result<Vec<String>>;
    /// `cmd uimode night`: yes, no, auto, custom_schedule, ...
    fn night_mode(&self) -> Result<String>;
    /// Apps exempt from battery optimization.
    fn power_whitelist(&self) -> Result<PowerWhitelist>;
    /// Run any action except [`Action::InstallApk`].
    fn run(&self, action: &Action) -> Result<()>;
    /// Install one APK, or a base APK plus splits (in one session).
    fn install(&self, apks: &[Vec<u8>]) -> Result<()>;
    /// `cmd package list features`: hardware and software features.
    fn features(&self) -> Result<BTreeSet<String>>;

    // Batched reads. The defaults just loop; AdbTarget overrides them to
    // use one big dump or parallel streams, which is what makes `plan` fast.

    /// Settings for several namespaces.
    fn settings_many(
        &self,
        ns: &[Namespace],
    ) -> Result<BTreeMap<Namespace, BTreeMap<String, String>>> {
        ns.iter().map(|n| Ok((*n, self.settings(*n)?))).collect()
    }

    /// Permission state for each package in `wanted` (package -> the
    /// permissions the profile cares about). `None` = not installed.
    fn permissions_many(
        &self,
        wanted: &BTreeMap<String, BTreeSet<String>>,
    ) -> Result<BTreeMap<String, Option<PkgPermissions>>> {
        wanted
            .keys()
            .map(|p| Ok((p.clone(), self.permissions(p)?)))
            .collect()
    }

    /// App-op modes for (package, op) pairs, one result per pair.
    fn appops_many(&self, pairs: &[(String, String)]) -> Vec<Result<String>> {
        pairs.iter().map(|(p, o)| self.appop(p, o)).collect()
    }

    /// Role holders for each role, one result per role.
    fn role_holders_many(&self, roles: &[String]) -> Vec<Result<Vec<String>>> {
        roles.iter().map(|r| self.role_holders(r)).collect()
    }
}

/// How many adb streams to run at once for per-item reads. Each `cmd` or
/// `dumpsys` on the device costs a process start (100-500 ms); running a
/// few side by side uses the phone's other cores. `DROIDSTATE_PARALLEL=1`
/// turns it off.
pub fn parallelism() -> usize {
    std::env::var("DROIDSTATE_PARALLEL")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n: &usize| *n >= 1)
        .unwrap_or(4)
        .min(16)
}

/// Run `f` over `items` on up to `workers` threads, keeping order.
pub fn parallel_map<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    if items.len() <= 1 || workers <= 1 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..workers.min(items.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= items.len() {
                        break;
                    }
                    let r = f(&items[i]);
                    *slots[i].lock().unwrap() = Some(r);
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|m| m.into_inner().unwrap().expect("every slot is filled"))
        .collect()
}

pub struct AdbTarget {
    server: AdbServer,
    serial: String,
}

impl AdbTarget {
    /// Pick a device: the given serial, `$ANDROID_SERIAL`, or the only one
    /// attached.
    pub fn select(server: AdbServer, serial: Option<&str>) -> Result<Self> {
        let devices = server.devices()?;
        let wanted = serial.map(str::to_string).or_else(|| {
            std::env::var("ANDROID_SERIAL")
                .ok()
                .filter(|s| !s.is_empty())
        });
        let entry = match wanted {
            Some(s) => devices.iter().find(|d| d.serial == s).with_context(|| {
                format!("no device with serial `{s}` (see `droidstate devices`)")
            })?,
            None => {
                let ready: Vec<_> = devices.iter().filter(|d| d.state == "device").collect();
                match ready.len() {
                    0 if devices.is_empty() => bail!(
                        "no Android device found. Plug one in with USB debugging on, or use \
                         `droidstate connect <ip:port>` for wireless debugging."
                    ),
                    0 => &devices[0],
                    1 => ready[0],
                    _ => bail!(
                        "{} devices attached; pick one with --serial (see `droidstate devices`)",
                        ready.len()
                    ),
                }
            }
        };
        match entry.state.as_str() {
            "device" => {}
            "unauthorized" => bail!(
                "device `{}` is unauthorized: unlock it and accept the USB debugging prompt",
                entry.serial
            ),
            other => bail!("device `{}` is {other}", entry.serial),
        }
        let features = server.features(&entry.serial).unwrap_or_default();
        if !features.iter().any(|f| f == "shell_v2") {
            bail!(
                "device `{}` is too old: droidstate needs Android 7 or newer",
                entry.serial
            );
        }
        Ok(Self {
            server,
            serial: entry.serial.clone(),
        })
    }

    pub fn serial(&self) -> &str {
        &self.serial
    }

    pub fn shell(&self, cmd: &str) -> Result<ShellOutput> {
        self.server.shell(&self.serial, cmd)
    }

    /// Run a read-only query and insist it succeeded.
    /// Run a read-only query. Reads change nothing, so a stream that the
    /// device drops (seen on busy emulators and flaky Wi-Fi) is retried;
    /// commands that change state never go through here.
    fn query(&self, cmd: &str) -> Result<ShellOutput> {
        let mut wait = std::time::Duration::from_millis(200);
        let mut attempt = 1;
        loop {
            match self.shell(cmd) {
                Ok(out) => return Ok(out),
                Err(e) if attempt < 3 => {
                    crate::adb::trace_line(&format!(
                        "read `{cmd}` failed ({e:#}); retrying in {wait:?}"
                    ));
                    std::thread::sleep(wait);
                    wait *= 3;
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn read(&self, cmd: &str) -> Result<String> {
        let out = self.query(cmd)?;
        if out.exit_code != 0 {
            bail!("`{cmd}` failed on device: {}", out.combined());
        }
        Ok(out.stdout)
    }
}

impl Target for AdbTarget {
    fn info(&self) -> Result<DeviceInfo> {
        let props = parse_getprop(&self.read("getprop")?);
        Ok(DeviceInfo::from_getprop(&self.serial, &props))
    }

    fn packages(&self) -> Result<PackageInventory> {
        // One round trip for all four lists.
        // Five listings, each its own process on the device: run them side
        // by side rather than one after another.
        let flags = ["-u", "", "-d", "-3", "-s -u"];
        let lists = parallel_map(&flags, parallelism(), |f| {
            self.read(&format!("cmd package list packages {f} --user 0"))
                .map(|t| parse_package_list(&t))
        });
        let mut it = lists.into_iter();
        let mut next = || it.next().expect("five listings");
        Ok(PackageInventory {
            known: next()?,
            installed: next()?,
            disabled: next()?,
            third_party: next()?,
            system: next()?,
        })
    }

    fn settings(&self, ns: Namespace) -> Result<BTreeMap<String, String>> {
        Ok(parse_settings_list(
            &self.read(&format!("settings list {ns}"))?,
        ))
    }

    fn permissions(&self, pkg: &str) -> Result<Option<PkgPermissions>> {
        let out = self.query(&format!("dumpsys package {}", q(pkg)))?;
        Ok(parse_dumpsys_permissions(&out.stdout, pkg))
    }

    fn appop(&self, pkg: &str, op: &str) -> Result<String> {
        let out = self.query(&format!("cmd appops get --user 0 {} {}", q(pkg), q(op)))?;
        if let Some(err) = output_failed(&out) {
            bail!("reading appop {op} for {pkg}: {err}");
        }
        Ok(parse_appop(&out.stdout, op))
    }

    fn role_holders(&self, role: &str) -> Result<Vec<String>> {
        let out = self.query(&format!("cmd role get-role-holders --user 0 {}", q(role)))?;
        if let Some(err) = output_failed(&out) {
            bail!("reading role {role}: {err}");
        }
        Ok(parse_role_holders(&out.stdout))
    }

    fn night_mode(&self) -> Result<String> {
        let out = self.query("cmd uimode night")?;
        if let Some(err) = output_failed(&out) {
            bail!("reading dark mode: {err}");
        }
        parse_night_mode(&out.stdout).with_context(|| {
            format!(
                "unexpected `cmd uimode night` output: {}",
                out.stdout.trim()
            )
        })
    }

    fn power_whitelist(&self) -> Result<PowerWhitelist> {
        let out = self.query("cmd deviceidle whitelist")?;
        if let Some(err) = output_failed(&out) {
            bail!("reading battery optimization exemptions: {err}");
        }
        Ok(parse_power_whitelist(&out.stdout))
    }

    fn run(&self, action: &Action) -> Result<()> {
        let cmd = action
            .command()
            .context("this action needs an APK; use install()")?;
        let out = self.shell(&cmd)?;
        if let Some(err) = output_failed(&out) {
            bail!("{err}");
        }
        Ok(())
    }

    fn install(&self, apks: &[Vec<u8>]) -> Result<()> {
        match apks {
            [] => bail!("nothing to install"),
            [apk] => {
                let cmd = format!("cmd package install -r --user 0 -S {}", apk.len());
                let out = self.server.shell_with_stdin(&self.serial, &cmd, apk)?;
                if out.stdout.trim().starts_with("Success") && out.exit_code == 0 {
                    Ok(())
                } else {
                    bail!("install failed: {}", out.combined())
                }
            }
            many => self.install_session(many),
        }
    }

    fn features(&self) -> Result<BTreeSet<String>> {
        let text = self.read("cmd package list features")?;
        Ok(parse_features(&text))
    }

    fn settings_many(
        &self,
        ns: &[Namespace],
    ) -> Result<BTreeMap<Namespace, BTreeMap<String, String>>> {
        parallel_map(ns, parallelism(), |n| Ok((*n, self.settings(*n)?)))
            .into_iter()
            .collect()
    }

    fn permissions_many(
        &self,
        wanted: &BTreeMap<String, BTreeSet<String>>,
    ) -> Result<BTreeMap<String, Option<PkgPermissions>>> {
        let pkgs: Vec<String> = wanted.keys().cloned().collect();
        let mut out = BTreeMap::new();
        let mut one_by_one = pkgs.clone();
        // From three apps up, one dump of every package (~1 s) beats a
        // dump per app (~0.1-0.5 s each). The full dump has no "requested"
        // list and omits shared-user apps' permissions, so anything it
        // can't answer on its own is read individually below.
        if pkgs.len() >= 3 {
            let full = self.read("dumpsys package packages")?;
            one_by_one.clear();
            for pkg in &pkgs {
                match parse_full_dump_permissions(&full, pkg) {
                    None => {
                        out.insert(pkg.clone(), None);
                    }
                    Some((mut perms, true))
                        if wanted[pkg].iter().all(|p| perms.granted.contains_key(p)) =>
                    {
                        perms.requested = perms.granted.keys().cloned().collect();
                        out.insert(pkg.clone(), Some(perms));
                    }
                    Some(_) => one_by_one.push(pkg.clone()),
                }
            }
        }
        let single = parallel_map(&one_by_one, parallelism(), |p| self.permissions(p));
        for (pkg, r) in one_by_one.into_iter().zip(single) {
            out.insert(pkg, r?);
        }
        Ok(out)
    }

    fn appops_many(&self, pairs: &[(String, String)]) -> Vec<Result<String>> {
        parallel_map(pairs, parallelism(), |(p, o)| self.appop(p, o))
    }

    fn role_holders_many(&self, roles: &[String]) -> Vec<Result<Vec<String>>> {
        parallel_map(roles, parallelism(), |r| self.role_holders(r))
    }
}

impl AdbTarget {
    /// Split APKs go through a package-installer session: create, stream
    /// each APK in, commit. Any failure abandons the session so nothing is
    /// half-installed.
    fn install_session(&self, apks: &[Vec<u8>]) -> Result<()> {
        let total: usize = apks.iter().map(Vec::len).sum();
        let out = self.shell(&format!(
            "cmd package install-create -r --user 0 -S {total}"
        ))?;
        let sid = parse_session_id(&out.stdout)
            .with_context(|| format!("could not create install session: {}", out.combined()))?;
        let result = (|| -> Result<()> {
            for (i, apk) in apks.iter().enumerate() {
                let cmd = format!("cmd package install-write -S {} {sid} {i}.apk -", apk.len());
                let out = self.server.shell_with_stdin(&self.serial, &cmd, apk)?;
                if let Some(err) = output_failed(&out) {
                    bail!("streaming APK {} of {}: {err}", i + 1, apks.len());
                }
            }
            let out = self.shell(&format!("cmd package install-commit {sid}"))?;
            if !out.stdout.contains("Success") || out.exit_code != 0 {
                bail!("install failed: {}", out.combined());
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = self.shell(&format!("cmd package install-abandon {sid}"));
        }
        result
    }
}

/// `Success: created install session [1234]`
pub fn parse_session_id(text: &str) -> Option<u32> {
    let start = text.find('[')? + 1;
    let end = start + text[start..].find(']')?;
    text[start..end].trim().parse().ok()
}

/// `feature:android.hardware.nfc` lines (some include `=version`).
pub fn parse_features(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("feature:"))
        .map(|f| f.split('=').next().unwrap_or(f).trim().to_string())
        .filter(|f| !f.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_hostile_input() {
        assert_eq!(q("a b"), "'a b'");
        assert_eq!(q("it's"), r"'it'\''s'");
        assert_eq!(q("$(reboot)"), "'$(reboot)'");
    }

    #[test]
    fn validates_names() {
        assert!(valid_package("com.example.app_2", false));
        assert!(!valid_package("com.example.*", false));
        assert!(valid_package("com.example.*", true));
        assert!(!valid_package("com.x; reboot", true));
        assert!(!valid_package("", false));
        assert!(valid_setting_key("animator_duration_scale"));
        assert!(!valid_setting_key("a b"));
        assert!(valid_appop("RUN_IN_BACKGROUND"));
        assert!(!valid_appop("run_in_background"));
    }

    #[test]
    fn globs() {
        assert!(glob_match("com.samsung.*", "com.samsung.android.bixby"));
        assert!(!glob_match("com.samsung.*", "com.google.samsung"));
        assert!(glob_match("*.bixby.*", "com.samsung.android.bixby.agent"));
        assert!(glob_match("com.*.agent", "com.samsung.android.bixby.agent"));
        assert!(!glob_match("com.*.agent", "com.samsung.agents"));
        assert!(glob_match("exact", "exact"));
        assert!(!glob_match("exact", "exactly"));
        assert!(glob_match("*", "anything"));
    }

    #[test]
    fn normalizes_names() {
        assert_eq!(normalize_permission("CAMERA"), "android.permission.CAMERA");
        assert_eq!(normalize_permission("com.x.PERM"), "com.x.PERM");
        assert_eq!(normalize_role("Browser"), "android.app.role.BROWSER");
        assert_eq!(
            normalize_role("android.app.role.SMS"),
            "android.app.role.SMS"
        );
        assert_eq!(role_alias("android.app.role.DIALER"), "dialer");
    }

    #[test]
    fn parses_package_lists_and_props() {
        let p = parse_package_list("package:com.a\npackage:com.b\r\n\nnoise\n");
        assert_eq!(p.into_iter().collect::<Vec<_>>(), vec!["com.a", "com.b"]);
        let props = parse_getprop("[ro.product.model]: [Pixel 6]\n[ro.build.version.sdk]: [35]\n");
        let info = DeviceInfo::from_getprop("emulator-5554", &props);
        assert_eq!(info.model, "Pixel 6");
        assert_eq!(info.sdk, 35);
        assert_eq!(info.storage_key(), "emulator-5554");
    }

    #[test]
    fn inventory_states() {
        let mut inv = PackageInventory::default();
        inv.known
            .extend(["a".into(), "b".into(), "c".into(), "ghost".into()]);
        inv.system.extend(["a".into(), "b".into(), "c".into()]);
        inv.installed.extend(["a".into(), "b".into()]);
        inv.disabled.insert("b".into());
        assert_eq!(inv.state("a"), PkgState::Enabled);
        assert_eq!(inv.state("b"), PkgState::Disabled);
        assert_eq!(inv.state("c"), PkgState::Removed);
        assert_eq!(inv.state("d"), PkgState::Absent);
        // A user app's leftover data after `uninstall -k --user 0`:
        assert_eq!(inv.state("ghost"), PkgState::Absent);
    }

    #[test]
    fn parses_real_dumpsys_from_api35() {
        // Chrome on the API 35 emulator: an updated system app, so dumpsys
        // prints two `Package [com.android.chrome]` blocks. The first one is
        // the live package.
        let text = include_str!("../tests/fixtures/dumpsys_chrome_api35.txt");
        let p = parse_dumpsys_permissions(text, "com.android.chrome").unwrap();
        assert!(p.requested.contains("android.permission.CAMERA"));
        assert!(
            p.requested
                .contains("android.permission.POST_NOTIFICATIONS")
        );
        assert!(p.is_granted("android.permission.ACCESS_FINE_LOCATION"));
        assert!(!p.is_granted("android.permission.CAMERA"));
        // Install-time permissions are granted at install.
        assert!(p.is_granted("android.permission.INTERNET"));
        assert!(parse_dumpsys_permissions(text, "com.not.there").is_none());
    }

    #[test]
    fn full_package_dump_matches_per_package_dumps() {
        // DROIDSTATE_TEST_DUMPS=dir with ALL.txt (`dumpsys package packages`)
        // and <pkg>.txt (`dumpsys package <pkg>`) files from one device.
        let Ok(dir) = std::env::var("DROIDSTATE_TEST_DUMPS") else {
            return;
        };
        let dir = std::path::Path::new(&dir);
        let all = std::fs::read_to_string(dir.join("ALL.txt")).unwrap();
        let (mut n, mut skipped) = (0, 0);
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(pkg) = name.strip_suffix(".txt").filter(|p| *p != "ALL") else {
                continue;
            };
            let single = std::fs::read_to_string(e.path()).unwrap();
            let a = parse_dumpsys_permissions(&single, pkg).unwrap();
            let (b, complete) = parse_full_dump_permissions(&all, pkg).unwrap();
            if !complete {
                // Shared-user apps: droidstate reads these one by one.
                assert!(all.contains(&format!("Package [{pkg}]")));
                skipped += 1;
                continue;
            }
            // Where the full dump is trusted it has the same grant state as
            // the single-package dump, for every permission it lists.
            assert_eq!(a.granted, b.granted, "{pkg}");
            n += 1;
        }
        eprintln!("{n} packages agree, {skipped} shared-user packages read individually");
        assert!(n > 0);
    }

    #[test]
    fn parallel_map_keeps_order_and_runs_everything() {
        let items: Vec<u32> = (0..50).collect();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let out = parallel_map(&items, 6, |i| {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis((50 - *i as u64) % 7));
            i * 2
        });
        assert_eq!(out, items.iter().map(|i| i * 2).collect::<Vec<_>>());
        assert_eq!(calls.into_inner(), 50);
        assert_eq!(parallel_map(&[] as &[u32], 6, |i| *i), Vec::<u32>::new());
        assert_eq!(parallel_map(&[7u32], 6, |i| *i + 1), vec![8]);
    }

    #[test]
    fn session_and_feature_parsing() {
        assert_eq!(
            parse_session_id(
                "Success: created install session [1234]
"
            ),
            Some(1234)
        );
        assert_eq!(parse_session_id("Failure"), None);
        let f = parse_features(
            "feature:reqGlEsVersion=0x30002
feature:android.hardware.camera
feature:android.hardware.vulkan.level=1
",
        );
        assert!(f.contains("android.hardware.camera"));
        assert!(f.contains("android.hardware.vulkan.level"));
        assert!(f.contains("reqGlEsVersion"));
    }

    #[test]
    fn device_abis_from_getprop() {
        let props = parse_getprop(
            "[ro.product.cpu.abilist]: [x86_64,arm64-v8a]
",
        );
        let info = DeviceInfo::from_getprop("e", &props);
        assert_eq!(info.abis, vec!["x86_64", "arm64-v8a"]);
    }

    #[test]
    fn appop_parsing() {
        assert_eq!(
            parse_appop(
                "RUN_IN_BACKGROUND: ignore; time=+1d ago\n",
                "RUN_IN_BACKGROUND"
            ),
            "ignore"
        );
        assert_eq!(
            parse_appop("No operations.\n", "RUN_IN_BACKGROUND"),
            "default"
        );
        assert_eq!(parse_appop("Uid mode: CAMERA: deny\n", "CAMERA"), "deny");
        assert_eq!(
            parse_appop("Uid mode: CAMERA: deny\nCAMERA: allow\n", "CAMERA"),
            "allow"
        );
    }

    #[test]
    fn failure_detection() {
        let ok = ShellOutput {
            stdout: "Package com.x new state: disabled-user\n".into(),
            ..Default::default()
        };
        assert!(output_failed(&ok).is_none());
        let fail = ShellOutput {
            stdout: "Failure [not installed for 0]\n".into(),
            ..Default::default()
        };
        assert!(output_failed(&fail).is_some());
        let code = ShellOutput {
            exit_code: 255,
            ..Default::default()
        };
        assert!(output_failed(&code).is_some());
    }

    #[test]
    fn night_mode_and_power_whitelist_parse() {
        assert_eq!(
            parse_night_mode(
                "Night mode: no
"
            )
            .as_deref(),
            Some("no")
        );
        assert_eq!(
            parse_night_mode("Night mode: custom_schedule").as_deref(),
            Some("custom_schedule")
        );
        assert_eq!(parse_night_mode("Error: nope"), None);
        // Real API 35 emulator output, plus one user entry.
        let w = parse_power_whitelist(
            "system-excidle,com.android.vending,10154
             system-excidle,com.google.android.gms,10143
             system,com.google.android.gms,10143
             system,com.android.shell,2000
             user,org.thoughtcrime.securesms,10201
",
        );
        assert!(w.user.contains("org.thoughtcrime.securesms"));
        assert!(w.system.contains("com.google.android.gms"));
        assert!(!w.contains("com.android.vending"));
        assert_eq!(
            Action::BatteryUnrestrict {
                package: "org.x".into()
            }
            .command()
            .unwrap(),
            "cmd deviceidle whitelist '+org.x'"
        );
    }

    #[test]
    fn commands_are_quoted() {
        let a = Action::PutSetting {
            namespace: Namespace::Global,
            key: "private_dns_specifier".into(),
            value: "dns.quad9.net".into(),
        };
        assert_eq!(
            a.command().unwrap(),
            "settings put global 'private_dns_specifier' 'dns.quad9.net'"
        );
        let round: Action = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
        assert_eq!(round, a);
    }
}
