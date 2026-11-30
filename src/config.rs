//! The `droidstate.toml` format and how profiles combine.
//!
//! A file may `extends = [...]` other files or built-in profiles
//! (`"droidstate:<name>"`). Files are applied in order (parents first, then
//! the file itself), and for any single thing — a package, a setting, a
//! permission — the last file that mentions it wins. Within one package
//! list, an exact package name always beats a glob.

use crate::android::{
    APPOP_MODES, DND_MODES, Namespace, QS_TILES_SETTING, Source, expand_component,
    normalize_permission, normalize_role, normalize_tile, valid_appop, valid_component,
    valid_device_config_key, valid_device_config_namespace, valid_package, valid_permission,
    valid_setting_key,
};
use crate::profiles;
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// ------------------------------------------------------------- raw schema

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    extends: Vec<String>,
    /// Read by humans and `droidstate profiles`; accepted here so it parses.
    #[serde(default)]
    #[allow(dead_code)]
    profile: RawProfileMeta,
    #[serde(default)]
    device: RawDevice,
    #[serde(default)]
    packages: RawPackages,
    #[serde(default)]
    install: BTreeMap<String, toml::Value>,
    #[serde(default)]
    settings: RawSettings,
    #[serde(default)]
    permissions: BTreeMap<String, RawPermissions>,
    #[serde(default)]
    appops: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    roles: BTreeMap<String, String>,
    #[serde(default)]
    display: RawDisplay,
    #[serde(default)]
    battery: RawBattery,
    #[serde(default)]
    input: RawInput,
    #[serde(default)]
    notifications: RawNotifications,
    /// `[device_config.<namespace>]` tables of flags, plus `sync`.
    #[serde(default)]
    device_config: BTreeMap<String, toml::Value>,
    #[serde(default)]
    quick_settings: RawQuickSettings,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuickSettings {
    /// The Quick Settings tiles, in order.
    tiles: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawInput {
    /// The keyboard: a package, or `package/Service` when it has several.
    keyboard: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNotifications {
    /// off | priority | alarms | silence (or false).
    do_not_disturb: Option<toml::Value>,
    /// Apps allowed to read notifications (notification access).
    #[serde(default)]
    access: Vec<String>,
    #[serde(default)]
    no_access: Vec<String>,
    /// Apps allowed to change Do Not Disturb.
    #[serde(default)]
    dnd_access: Vec<String>,
    #[serde(default)]
    no_dnd_access: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDisplay {
    /// `cmd uimode night`: "on", "off", "auto" (or true/false).
    dark_mode: Option<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBattery {
    /// Exempt from battery optimization (the Doze whitelist).
    #[serde(default)]
    unrestricted: Vec<String>,
    /// Back under battery optimization.
    #[serde(default)]
    optimized: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawProfileMeta {
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RawDevice {
    /// Refuse to apply unless `ro.product.manufacturer` matches (case-insensitive).
    pub manufacturer: Option<String>,
    /// Refuse to apply unless `ro.product.model` matches one of these.
    #[serde(default)]
    pub model: Vec<String>,
    pub min_sdk: Option<u32>,
    pub max_sdk: Option<u32>,
    /// Refuse to apply unless the device can run at least one of these ABIs
    /// (`ro.product.cpu.abilist`), e.g. `["arm64-v8a"]`.
    #[serde(default)]
    pub abi: Vec<String>,
    /// Refuse to apply unless the device has all of these features
    /// (`cmd package list features`), e.g. `["android.hardware.nfc"]`.
    #[serde(default)]
    pub features: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackages {
    #[serde(default)]
    remove: Vec<String>,
    #[serde(default)]
    disable: Vec<String>,
    #[serde(default)]
    enable: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSettings {
    #[serde(default)]
    global: BTreeMap<String, toml::Value>,
    #[serde(default)]
    secure: BTreeMap<String, toml::Value>,
    #[serde(default)]
    system: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPermissions {
    #[serde(default)]
    grant: Vec<String>,
    #[serde(default)]
    revoke: Vec<String>,
}

// --------------------------------------------------------- merged desire

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantPkg {
    Remove,
    Disable,
    Enable,
}

#[derive(Debug, Clone)]
pub struct PackageRule {
    pub pattern: String,
    pub want: WantPkg,
    pub origin: String,
}

impl PackageRule {
    pub fn is_glob(&self) -> bool {
        self.pattern.contains('*')
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingWant {
    Put(String),
    Unset,
}

#[derive(Debug, Clone)]
pub struct Install {
    pub source: Source,
    /// Pinned signing-certificate SHA-256 (lowercase hex).
    pub cert: Option<String>,
    /// Directory of the file that declared it, for relative APK paths.
    pub base_dir: PathBuf,
}

/// The fully merged state a device should be in.
#[derive(Debug, Clone, Default)]
pub struct Desired {
    /// Every file and built-in profile that contributed, in apply order.
    pub sources: Vec<String>,
    pub device: RawDevice,
    /// In declaration order; later rules win.
    pub package_rules: Vec<PackageRule>,
    pub install: BTreeMap<String, Install>,
    pub settings: BTreeMap<(Namespace, String), SettingWant>,
    pub permissions: BTreeMap<(String, String), bool>,
    pub appops: BTreeMap<(String, String), String>,
    pub roles: BTreeMap<String, String>,
    /// Night mode as `cmd uimode night` spells it: yes, no, auto, ...
    pub dark_mode: Option<String>,
    /// Package -> exempt from battery optimization?
    pub battery: BTreeMap<String, bool>,
    /// Keyboard: a bare package or an expanded `pkg/Class` component.
    pub keyboard: Option<String>,
    /// off, priority, alarms or silence.
    pub dnd: Option<String>,
    /// Package -> may read notifications?
    pub notification_access: BTreeMap<String, bool>,
    /// Package -> may change Do Not Disturb?
    pub dnd_access: BTreeMap<String, bool>,
    /// (namespace, flag) -> value.
    pub device_config: BTreeMap<(String, String), SettingWant>,
    /// none, persistent or until_reboot.
    pub device_config_sync: Option<String>,
    /// Quick Settings tiles in order, as `sysui_qs_tiles` spells them.
    pub qs_tiles: Option<Vec<String>>,
}

impl Desired {
    /// The rule that decides `pkg`: the last exact rule, else the last
    /// matching glob.
    pub fn rule_for(&self, pkg: &str) -> Option<&PackageRule> {
        self.package_rules
            .iter()
            .rev()
            .find(|r| !r.is_glob() && r.pattern == pkg)
            .or_else(|| {
                self.package_rules
                    .iter()
                    .rev()
                    .find(|r| r.is_glob() && crate::android::glob_match(&r.pattern, pkg))
            })
    }

    pub fn is_empty(&self) -> bool {
        self.package_rules.is_empty()
            && self.install.is_empty()
            && self.settings.is_empty()
            && self.permissions.is_empty()
            && self.appops.is_empty()
            && self.roles.is_empty()
            && self.dark_mode.is_none()
            && self.battery.is_empty()
            && self.keyboard.is_none()
            && self.dnd.is_none()
            && self.notification_access.is_empty()
            && self.dnd_access.is_empty()
            && self.device_config.is_empty()
            && self.device_config_sync.is_none()
            && self.qs_tiles.is_none()
    }

    /// How many things this profile asks for.
    pub fn rule_count(&self) -> usize {
        self.package_rules.len()
            + self.install.len()
            + self.settings.len()
            + self.permissions.len()
            + self.appops.len()
            + self.roles.len()
            + self.battery.len()
            + usize::from(self.dark_mode.is_some())
            + usize::from(self.keyboard.is_some())
            + usize::from(self.dnd.is_some())
            + self.notification_access.len()
            + self.dnd_access.len()
            + self.device_config.len()
            + usize::from(self.device_config_sync.is_some())
            + usize::from(self.qs_tiles.is_some())
    }
}

// ----------------------------------------------------------------- loading

/// Load a profile file and everything it extends.
pub fn load(path: &Path) -> Result<Desired> {
    let mut d = Desired::default();
    let mut stack = Vec::new();
    load_into(&mut d, &Origin::File(path.to_path_buf()), &mut stack)?;
    Ok(d)
}

/// Load from a string (used for built-in profiles and tests).
pub fn load_str(text: &str, label: &str, base_dir: &Path) -> Result<Desired> {
    let mut d = Desired::default();
    let mut stack = vec![label.to_string()];
    apply_text(&mut d, text, label, base_dir, &mut stack)?;
    Ok(d)
}

#[derive(Debug, Clone)]
enum Origin {
    File(PathBuf),
    Builtin(String),
}

fn load_into(d: &mut Desired, origin: &Origin, stack: &mut Vec<String>) -> Result<()> {
    let (text, label, base_dir) = match origin {
        Origin::File(p) => {
            let text = std::fs::read_to_string(p)
                .with_context(|| format!("cannot read profile {}", p.display()))?;
            let canon = p
                .canonicalize()
                .map(strip_verbatim)
                .unwrap_or_else(|_| p.clone());
            let base = canon.parent().map(Path::to_path_buf).unwrap_or_default();
            (text, canon.display().to_string(), base)
        }
        Origin::Builtin(name) => {
            let text = profiles::get(name)
                .ok_or_else(|| {
                    anyhow!(
                        "unknown built-in profile `droidstate:{name}` (see `droidstate profiles`)"
                    )
                })?
                .to_string();
            (text, format!("droidstate:{name}"), PathBuf::new())
        }
    };
    if stack.contains(&label) {
        bail!("profile cycle: {} -> {label}", stack.join(" -> "));
    }
    stack.push(label.clone());
    apply_text(d, &text, &label, &base_dir, stack)?;
    stack.pop();
    Ok(())
}

fn apply_text(
    d: &mut Desired,
    text: &str,
    label: &str,
    base_dir: &Path,
    stack: &mut Vec<String>,
) -> Result<()> {
    let raw: RawFile = toml::from_str(text).map_err(|e| anyhow!("{label}: {e}"))?;

    for parent in &raw.extends {
        let origin = match parent.strip_prefix("droidstate:") {
            Some(name) => Origin::Builtin(name.to_string()),
            None => {
                if base_dir.as_os_str().is_empty() {
                    bail!("{label}: built-in profiles can only extend other built-in profiles");
                }
                Origin::File(base_dir.join(parent))
            }
        };
        load_into(d, &origin, stack)?;
    }

    let short = short_label(label);
    d.sources.push(short.clone());
    merge(d, raw, &short, base_dir).with_context(|| format!("in {short}"))
}

/// Windows `canonicalize` returns `\\?\C:\...`; show people `C:\...`.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

#[cfg(test)]
#[test]
fn strips_windows_verbatim_prefix() {
    assert_eq!(
        strip_verbatim(PathBuf::from(r"\\?\C:\x\y.toml")),
        PathBuf::from(r"C:\x\y.toml")
    );
    assert_eq!(
        strip_verbatim(PathBuf::from(r"\\?\UNC\srv\share")),
        PathBuf::from(r"\\?\UNC\srv\share")
    );
    assert_eq!(
        strip_verbatim(PathBuf::from("/home/u/a.toml")),
        PathBuf::from("/home/u/a.toml")
    );
}

fn short_label(label: &str) -> String {
    if label.starts_with("droidstate:") {
        return label.to_string();
    }
    Path::new(label)
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| label.to_string())
}

fn merge(d: &mut Desired, raw: RawFile, label: &str, base_dir: &Path) -> Result<()> {
    // Device guards: a later file can tighten or replace them.
    let dev = raw.device;
    if dev.manufacturer.is_some() {
        d.device.manufacturer = dev.manufacturer;
    }
    if !dev.model.is_empty() {
        d.device.model = dev.model;
    }
    if dev.min_sdk.is_some() {
        d.device.min_sdk = dev.min_sdk;
    }
    if dev.max_sdk.is_some() {
        d.device.max_sdk = dev.max_sdk;
    }
    if !dev.abi.is_empty() {
        d.device.abi = dev.abi;
    }
    // Feature requirements accumulate: every profile's needs must be met.
    for f in dev.features {
        if !valid_permission(&f) {
            bail!("invalid feature name `{f}` in [device]");
        }
        if !d.device.features.contains(&f) {
            d.device.features.push(f);
        }
    }

    // Packages: one file may not say two things about the same pattern.
    let mut seen: BTreeMap<String, &str> = BTreeMap::new();
    for (list, want, name) in [
        (&raw.packages.remove, WantPkg::Remove, "remove"),
        (&raw.packages.disable, WantPkg::Disable, "disable"),
        (&raw.packages.enable, WantPkg::Enable, "enable"),
    ] {
        for pat in list {
            if !valid_package(pat, true) {
                bail!("invalid package name or pattern `{pat}` in packages.{name}");
            }
            if pat.chars().all(|c| c == '*' || c == '.') {
                bail!("pattern `{pat}` in packages.{name} would match every package");
            }
            if let Some(prev) = seen.insert(pat.clone(), name) {
                bail!("`{pat}` is listed in both packages.{prev} and packages.{name}");
            }
            d.package_rules.push(PackageRule {
                pattern: pat.clone(),
                want,
                origin: label.to_string(),
            });
        }
    }

    for (pkg, value) in raw.install {
        if !valid_package(&pkg, false) {
            bail!("invalid package name `{pkg}` in [install]");
        }
        if let Some(prev) = seen.get(&pkg) {
            bail!("`{pkg}` is in [install] and also in packages.{prev}");
        }
        let (source, cert) = parse_source(&pkg, &value)?;
        if let Source::Url { url, .. } = &source
            && !url.starts_with("https://")
        {
            bail!("install.{pkg}: only https:// URLs are allowed");
        }
        d.install.insert(
            pkg,
            Install {
                source,
                cert,
                base_dir: base_dir.to_path_buf(),
            },
        );
    }
    // An exact package rule in a later file overrides an earlier install.
    for r in &d.package_rules {
        if r.origin == label && !r.is_glob() {
            d.install.remove(&r.pattern);
        }
    }

    for (ns, map) in [
        (Namespace::Global, raw.settings.global),
        (Namespace::Secure, raw.settings.secure),
        (Namespace::System, raw.settings.system),
    ] {
        for (key, value) in map {
            if !valid_setting_key(&key) {
                bail!("invalid setting key `{key}` in settings.{ns}");
            }
            let want = setting_value(&value).with_context(|| format!("settings.{ns}.{key}"))?;
            d.settings.insert((ns, key), want);
        }
    }

    for (pkg, perms) in raw.permissions {
        if !valid_package(&pkg, false) {
            bail!("invalid package name `{pkg}` in [permissions]");
        }
        let mut here = BTreeSet::new();
        for (list, granted) in [(&perms.grant, true), (&perms.revoke, false)] {
            for p in list {
                let p = normalize_permission(p);
                if !valid_permission(&p) {
                    bail!("invalid permission `{p}` for {pkg}");
                }
                if !here.insert(p.clone()) {
                    bail!("permission `{p}` for {pkg} is both granted and revoked");
                }
                d.permissions.insert((pkg.clone(), p), granted);
            }
        }
    }

    for (pkg, ops) in raw.appops {
        if !valid_package(&pkg, false) {
            bail!("invalid package name `{pkg}` in [appops]");
        }
        for (op, mode) in ops {
            let op = op.to_ascii_uppercase();
            if !valid_appop(&op) {
                bail!("invalid app-op `{op}` for {pkg}");
            }
            let mode = mode.to_ascii_lowercase();
            if !APPOP_MODES.contains(&mode.as_str()) {
                bail!(
                    "app-op {op} for {pkg}: mode must be one of {}",
                    APPOP_MODES.join(", ")
                );
            }
            d.appops.insert((pkg.clone(), op), mode);
        }
    }

    for (role, pkg) in raw.roles {
        let role = normalize_role(&role);
        if !role.contains('.') || !valid_permission(&role) {
            bail!(
                "unknown role `{role}`; use browser, dialer, sms, home, assistant, \
                 or a full id like android.app.role.BROWSER"
            );
        }
        if !valid_package(&pkg, false) {
            bail!("invalid package name `{pkg}` for role {role}");
        }
        d.roles.insert(role, pkg);
    }

    if let Some(v) = &raw.display.dark_mode {
        d.dark_mode = Some(dark_mode_value(v)?);
    }

    let mut here = BTreeSet::new();
    for (list, unrestricted) in [
        (&raw.battery.unrestricted, true),
        (&raw.battery.optimized, false),
    ] {
        for pkg in list {
            if !valid_package(pkg, false) {
                bail!("invalid package name `{pkg}` in [battery]");
            }
            if !here.insert(pkg.clone()) {
                bail!("{pkg} is in [battery] both unrestricted and optimized");
            }
            d.battery.insert(pkg.clone(), unrestricted);
        }
    }

    if let Some(k) = &raw.input.keyboard {
        if !valid_package(k, false) && !valid_component(k) {
            bail!(
                "[input] keyboard must be a package name, or `package/Service` for one of its \
                 input methods, not `{k}`"
            );
        }
        d.keyboard = Some(expand_component(k));
    }

    let n = &raw.notifications;
    if let Some(v) = &n.do_not_disturb {
        d.dnd = Some(dnd_value(v)?);
    }
    for (what, on, off, map) in [
        (
            "access",
            &n.access,
            &n.no_access,
            &mut d.notification_access,
        ),
        (
            "dnd_access",
            &n.dnd_access,
            &n.no_dnd_access,
            &mut d.dnd_access,
        ),
    ] {
        let mut here = BTreeSet::new();
        for (list, allow) in [(on, true), (off, false)] {
            for pkg in list {
                if !valid_package(pkg, false) {
                    bail!("invalid package name `{pkg}` in [notifications] {what}");
                }
                if !here.insert(pkg.clone()) {
                    bail!("{pkg} is in [notifications] both {what} and no_{what}");
                }
                map.insert(pkg.clone(), allow);
            }
        }
    }

    for (name, value) in raw.device_config {
        match value {
            toml::Value::Table(flags) => {
                if !valid_device_config_namespace(&name) {
                    bail!("invalid device_config namespace `{name}`");
                }
                for (key, v) in flags {
                    if !valid_device_config_key(&key) {
                        bail!("invalid flag name `{key}` in [device_config.{name}]");
                    }
                    let want = device_config_value(&v)
                        .with_context(|| format!("device_config.{name}.{key}"))?;
                    d.device_config.insert((name.clone(), key), want);
                }
            }
            v if name == "sync" => d.device_config_sync = Some(sync_value(&v)?),
            v => bail!(
                "device_config.{name} = {v}: flags go in a table per namespace, like \
                 [device_config.activity_manager]; the only plain key is `sync`"
            ),
        }
    }

    if let Some(tiles) = raw.quick_settings.tiles {
        let mut out: Vec<String> = Vec::new();
        for t in &tiles {
            let tile = normalize_tile(t).with_context(|| {
                format!(
                    "[quick_settings] tile `{t}`: use a tile name like \"flashlight\", or an app's \
                     tile as \"custom(package/.Service)\""
                )
            })?;
            if out.contains(&tile) {
                bail!("[quick_settings] lists tile `{tile}` twice");
            }
            out.push(tile);
        }
        if out.is_empty() {
            bail!("[quick_settings] tiles is empty; Android always shows some tiles");
        }
        d.qs_tiles = Some(out);
    }
    if d.qs_tiles.is_some()
        && d.settings
            .contains_key(&(Namespace::Secure, QS_TILES_SETTING.to_string()))
    {
        bail!(
            "set the Quick Settings tiles in [quick_settings] or settings.secure.{QS_TILES_SETTING}, \
             not both"
        );
    }
    Ok(())
}

/// A `[device_config]` flag value. Booleans are written the way
/// `DeviceConfig` reads them: `true` / `false`, not settings' `1` / `0`.
fn device_config_value(v: &toml::Value) -> Result<SettingWant> {
    match v {
        toml::Value::Boolean(b) => Ok(SettingWant::Put(b.to_string())),
        other => setting_value(other),
    }
}

/// `[device_config] sync`.
pub fn sync_value(v: &toml::Value) -> Result<String> {
    let word = match v {
        toml::Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "disabled" | "off" | "persistent" => Some("persistent"),
            "until_reboot" => Some("until_reboot"),
            "enabled" | "on" | "none" => Some("none"),
            _ => None,
        },
        _ => None,
    };
    word.map(str::to_string).with_context(|| {
        format!(
            "[device_config] sync must be \"disabled\", \"until_reboot\" or \"enabled\", not {v}"
        )
    })
}

/// `[notifications] do_not_disturb`.
pub fn dnd_value(v: &toml::Value) -> Result<String> {
    let word = match v {
        toml::Value::Boolean(false) => Some("off"),
        toml::Value::String(s) => {
            let s = s.to_ascii_lowercase();
            match s.as_str() {
                "none" | "total_silence" => Some("silence"),
                "all" => Some("off"),
                _ => DND_MODES
                    .iter()
                    .find(|(m, _, _)| *m == s)
                    .map(|(m, _, _)| *m),
            }
        }
        _ => None,
    };
    word.map(str::to_string).with_context(|| {
        format!(
            "[notifications] do_not_disturb must be \"off\", \"priority\", \"alarms\" or \"silence\", not {v}"
        )
    })
}

/// `[display] dark_mode`, as the word `cmd uimode night` takes.
pub fn dark_mode_value(v: &toml::Value) -> Result<String> {
    let word = match v {
        toml::Value::Boolean(true) => "yes",
        toml::Value::Boolean(false) => "no",
        toml::Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "on" | "yes" | "dark" => "yes",
            "off" | "no" | "light" => "no",
            "auto" => "auto",
            "custom_schedule" => "custom_schedule",
            "custom_bedtime" => "custom_bedtime",
            _ => "",
        },
        _ => "",
    };
    if word.is_empty() {
        bail!("[display] dark_mode must be \"on\", \"off\" or \"auto\" (or true/false), not {v}");
    }
    Ok(word.to_string())
}

/// An `[install]` value: the source, plus an optional signer pin.
fn parse_source(pkg: &str, v: &toml::Value) -> Result<(Source, Option<String>)> {
    let help = "use \"fdroid\", \"manual\", { apk = \"path\" }, { apk = [\"base.apk\", \"split.apk\"] }, \
                { url = \"https://...\", sha256 = \"...\" } or { fdroid = true }, \
                each optionally with cert = \"<signer SHA-256>\"";
    match v {
        toml::Value::String(s) => match s.as_str() {
            "fdroid" | "f-droid" => Ok((Source::Fdroid, None)),
            "manual" => Ok((Source::Manual, None)),
            other => bail!("install.{pkg} = \"{other}\": {help}"),
        },
        toml::Value::Table(t) => {
            for k in t.keys() {
                if !["apk", "url", "sha256", "cert", "fdroid", "manual"].contains(&k.as_str()) {
                    bail!("install.{pkg}: unknown key `{k}`; {help}");
                }
            }
            let get = |k: &str| -> Result<Option<String>> {
                match t.get(k) {
                    None => Ok(None),
                    Some(toml::Value::String(s)) => Ok(Some(s.clone())),
                    Some(_) => bail!("install.{pkg}.{k} must be a string"),
                }
            };
            let flag = |k: &str| -> Result<bool> {
                match t.get(k) {
                    None => Ok(false),
                    Some(toml::Value::Boolean(b)) => Ok(*b),
                    Some(_) => bail!("install.{pkg}.{k} must be true or false"),
                }
            };
            let sha256 = get("sha256")?.map(|s| s.to_ascii_lowercase());
            if let Some(h) = &sha256
                && (h.len() != 64 || !h.chars().all(|c| c.is_ascii_hexdigit()))
            {
                bail!("install.{pkg}.sha256 must be 64 hex characters");
            }
            let cert = match get("cert")? {
                None => None,
                Some(c) => Some(crate::apk::normalize_fingerprint(&c).ok_or_else(|| {
                    anyhow!(
                        "install.{pkg}.cert must be a SHA-256 certificate fingerprint \
                         (64 hex characters; `droidstate inspect app.apk` prints it)"
                    )
                })?),
            };
            let apk: Option<Vec<String>> = match t.get("apk") {
                None => None,
                Some(toml::Value::String(s)) => Some(vec![s.clone()]),
                Some(toml::Value::Array(items)) => Some(
                    items
                        .iter()
                        .map(|i| match i {
                            toml::Value::String(s) => Ok(s.clone()),
                            _ => bail!("install.{pkg}.apk entries must be strings"),
                        })
                        .collect::<Result<_>>()?,
                ),
                Some(_) => bail!("install.{pkg}.apk must be a path or a list of paths"),
            };
            if apk.as_ref().is_some_and(Vec::is_empty) {
                bail!("install.{pkg}.apk is an empty list");
            }
            let url = get("url")?;
            let (fdroid, manual) = (flag("fdroid")?, flag("manual")?);
            let given = [apk.is_some(), url.is_some(), fdroid, manual]
                .iter()
                .filter(|x| **x)
                .count();
            if given != 1 {
                bail!("install.{pkg}: give exactly one of `apk`, `url`, `fdroid` or `manual`");
            }
            if sha256.is_some() && url.is_none() {
                bail!(
                    "install.{pkg}: sha256 pins a downloaded file, so it needs `url` \
                     (use `cert` to pin a signer)"
                );
            }
            let source = if let Some(paths) = apk {
                Source::Apk { paths }
            } else if let Some(url) = url {
                Source::Url { url, sha256 }
            } else if fdroid {
                Source::Fdroid
            } else {
                Source::Manual
            };
            Ok((source, cert))
        }
        _ => bail!("install.{pkg}: {help}"),
    }
}

fn setting_value(v: &toml::Value) -> Result<SettingWant> {
    Ok(match v {
        toml::Value::String(s) => SettingWant::Put(s.clone()),
        toml::Value::Integer(i) => SettingWant::Put(i.to_string()),
        toml::Value::Float(f) => SettingWant::Put(format_float(*f)),
        toml::Value::Boolean(b) => SettingWant::Put(if *b { "1" } else { "0" }.into()),
        toml::Value::Table(t)
            if t.len() == 1 && t.get("unset") == Some(&toml::Value::Boolean(true)) =>
        {
            SettingWant::Unset
        }
        _ => bail!("expected a string, number, boolean or {{ unset = true }}"),
    })
}

fn format_float(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{f:.1}")
    } else {
        f.to_string()
    }
}

/// Do two setting values mean the same thing? `0.5` == `.50`, `1` == `1.0`.
pub fn same_setting(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Desired> {
        load_str(text, "test.toml", Path::new("."))
    }

    #[test]
    fn full_example_parses() {
        let d = parse(
            r#"
            [device]
            manufacturer = "Google"
            min_sdk = 30

            [packages]
            remove = ["com.facebook.appmanager", "com.samsung.android.bixby.*"]
            disable = ["com.google.android.youtube"]

            [install]
            "org.fossify.gallery" = "fdroid"
            "com.example.local" = { apk = "apps/x.apk", cert = "3F:1C:7F:FB:FC:80:2F:79:25:0B:C6:A7:AC:43:23:61:EF:F8:8E:BD:9B:F3:06:74:E8:96:71:9A:C5:ED:12:16" }
            "com.example.split" = { apk = ["base.apk", "split_en.apk"] }
            "com.example.pinned" = { fdroid = true, cert = "3f1c7ffbfc802f79250bc6a7ac432361eff88ebd9bf30674e896719ac5ed1216" }
            "com.example.remote" = { url = "https://example.com/x.apk", sha256 = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" }

            [settings.global]
            animator_duration_scale = 0.5
            window_animation_scale = 1
            stay_on_while_plugged_in = true
            private_dns_specifier = "dns.quad9.net"
            [settings.secure]
            some_key = { unset = true }

            [permissions."org.fossify.gallery"]
            grant = ["READ_MEDIA_IMAGES"]
            revoke = ["android.permission.ACCESS_FINE_LOCATION"]

            [appops."com.google.android.youtube"]
            run_in_background = "IGNORE"

            [roles]
            browser = "org.mozilla.fennec_fdroid"
            "#,
        )
        .unwrap();
        assert_eq!(d.package_rules.len(), 3);
        assert_eq!(d.install.len(), 5);
        assert_eq!(
            d.install["com.example.local"].cert.as_deref(),
            Some("3f1c7ffbfc802f79250bc6a7ac432361eff88ebd9bf30674e896719ac5ed1216")
        );
        assert_eq!(d.install["com.example.pinned"].source, Source::Fdroid);
        assert!(d.install["com.example.pinned"].cert.is_some());
        assert_eq!(
            d.install["com.example.split"].source,
            Source::Apk {
                paths: vec!["base.apk".into(), "split_en.apk".into()]
            }
        );
        assert_eq!(d.install["org.fossify.gallery"].source, Source::Fdroid);
        assert!(matches!(
            &d.install["com.example.remote"].source,
            Source::Url { sha256: Some(h), .. } if h.chars().all(|c| c == 'a')
        ));
        assert_eq!(
            d.settings[&(Namespace::Global, "animator_duration_scale".into())],
            SettingWant::Put("0.5".into())
        );
        assert_eq!(
            d.settings[&(Namespace::Global, "window_animation_scale".into())],
            SettingWant::Put("1".into())
        );
        assert_eq!(
            d.settings[&(Namespace::Global, "stay_on_while_plugged_in".into())],
            SettingWant::Put("1".into())
        );
        assert_eq!(
            d.settings[&(Namespace::Secure, "some_key".into())],
            SettingWant::Unset
        );
        assert!(
            d.permissions[&(
                "org.fossify.gallery".into(),
                "android.permission.READ_MEDIA_IMAGES".into()
            )]
        );
        assert!(
            !d.permissions[&(
                "org.fossify.gallery".into(),
                "android.permission.ACCESS_FINE_LOCATION".into()
            )]
        );
        assert_eq!(
            d.appops[&(
                "com.google.android.youtube".into(),
                "RUN_IN_BACKGROUND".into()
            )],
            "ignore"
        );
        assert_eq!(
            d.roles["android.app.role.BROWSER"],
            "org.mozilla.fennec_fdroid"
        );
        assert_eq!(d.device.min_sdk, Some(30));
    }

    #[test]
    fn exact_rule_beats_glob() {
        let d = parse(
            r#"
            [packages]
            remove = ["com.samsung.*"]
            enable = ["com.samsung.android.keyboard"]
            "#,
        )
        .unwrap();
        assert_eq!(
            d.rule_for("com.samsung.android.keyboard").unwrap().want,
            WantPkg::Enable
        );
        assert_eq!(
            d.rule_for("com.samsung.android.bixby").unwrap().want,
            WantPkg::Remove
        );
        assert!(d.rule_for("com.google.x").is_none());
    }

    #[test]
    fn rejects_injection_and_nonsense() {
        assert!(
            parse(
                r#"[packages]
            remove = ["com.x; reboot"]"#
            )
            .is_err()
        );
        assert!(
            parse(
                r#"[packages]
            remove = ["*"]"#
            )
            .is_err()
        );
        assert!(
            parse(
                r#"[settings.global]
            "a b" = 1"#
            )
            .is_err()
        );
        assert!(
            parse(
                r#"[appops."com.x"]
            CAMERA = "sometimes""#
            )
            .is_err()
        );
        assert!(
            parse(
                r#"[install]
            "com.x" = { url = "http://insecure/x.apk" }"#
            )
            .is_err()
        );
        assert!(
            parse(
                r#"[install]
            "com.x" = "github""#
            )
            .is_err()
        );
        for bad in [
            r#"[install]
               "com.x" = { apk = "a.apk", cert = "not-a-hash" }"#,
            r#"[install]
               "com.x" = { apk = "a.apk", url = "https://x/a.apk" }"#,
            r#"[install]
               "com.x" = { apk = [] }"#,
            r#"[install]
               "com.x" = { fdroid = true, sha256 = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" }"#,
            r#"[device]
               features = ["nfc; reboot"]"#,
        ] {
            assert!(parse(bad).is_err(), "should reject: {bad}");
        }
        assert!(
            parse(
                r#"[roles]
            toaster = "com.x""#
            )
            .is_err()
        );
        assert!(parse("unknown_table = 1").is_err());
    }

    #[test]
    fn same_file_conflicts_are_errors() {
        assert!(
            parse(
                r#"[packages]
            remove = ["com.x"]
            disable = ["com.x"]"#
            )
            .is_err()
        );
        assert!(
            parse(
                r#"[packages]
            remove = ["com.x"]
            [install]
            "com.x" = "fdroid""#
            )
            .is_err()
        );
        assert!(
            parse(
                r#"[permissions."com.x"]
            grant = ["CAMERA"]
            revoke = ["android.permission.CAMERA"]"#
            )
            .is_err()
        );
    }

    #[test]
    fn dark_mode_and_battery() {
        let d = parse(
            r#"[display]
            dark_mode = "On"
            [battery]
            unrestricted = ["org.signal"]
            optimized = ["com.x"]"#,
        )
        .unwrap();
        assert_eq!(d.dark_mode.as_deref(), Some("yes"));
        assert!(d.battery["org.signal"]);
        assert!(!d.battery["com.x"]);
        assert!(!d.is_empty());
        for (v, want) in [("false", "no"), ("\"auto\"", "auto"), ("\"off\"", "no")] {
            let d = parse(&format!(
                "[display]
dark_mode = {v}"
            ))
            .unwrap();
            assert_eq!(d.dark_mode.as_deref(), Some(want));
        }
        assert!(
            parse(
                "[display]
dark_mode = \"sometimes\""
            )
            .is_err()
        );
        assert!(
            parse(
                "[display]
dark_mode = 1"
            )
            .is_err()
        );
        assert!(
            parse(
                r#"[battery]
            unrestricted = ["com.x"]
            optimized = ["com.x"]"#
            )
            .is_err()
        );
        assert!(
            parse(
                "[battery]
unrestricted = [\"com.x; reboot\"]"
            )
            .is_err()
        );
    }

    #[test]
    fn extends_merges_with_later_files_winning() {
        let dir = std::env::temp_dir().join(format!("droidstate-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("base.toml"),
            r#"
            [packages]
            disable = ["com.a", "com.b"]
            [settings.global]
            animator_duration_scale = 0.5
            "#,
        )
        .unwrap();
        std::fs::write(
            dir.join("main.toml"),
            r#"
            extends = ["base.toml", "droidstate:fast-animations"]
            [packages]
            enable = ["com.b"]
            [settings.global]
            animator_duration_scale = 0
            "#,
        )
        .unwrap();
        let d = load(&dir.join("main.toml")).unwrap();
        assert_eq!(
            d.sources,
            vec!["base.toml", "droidstate:fast-animations", "main.toml"]
        );
        assert_eq!(d.rule_for("com.a").unwrap().want, WantPkg::Disable);
        assert_eq!(d.rule_for("com.b").unwrap().want, WantPkg::Enable);
        assert_eq!(
            d.settings[&(Namespace::Global, "animator_duration_scale".into())],
            SettingWant::Put("0".into())
        );
        // From the built-in profile, untouched by main.toml:
        assert!(
            d.settings
                .contains_key(&(Namespace::Global, "window_animation_scale".into()))
        );

        std::fs::write(dir.join("loop.toml"), r#"extends = ["loop.toml"]"#).unwrap();
        let err = load(&dir.join("loop.toml")).unwrap_err().to_string();
        assert!(err.contains("cycle"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn setting_equivalence() {
        assert!(same_setting("0.5", ".50"));
        assert!(same_setting("1", "1.0"));
        assert!(!same_setting("1", "0"));
        assert!(same_setting("hostname", "hostname"));
        assert!(!same_setting("hostname", "off"));
    }

    #[test]
    fn every_builtin_profile_is_valid() {
        for (name, _) in profiles::ALL {
            let d = load_str(
                &format!("extends = [\"droidstate:{name}\"]"),
                "wrapper.toml",
                Path::new("."),
            )
            .unwrap_or_else(|e| panic!("profile {name}: {e:#}"));
            assert!(!d.is_empty(), "profile {name} is empty");
        }
    }

    #[test]
    fn input_and_notifications() {
        let d = parse(
            r#"[input]
            keyboard = "org.fossify.keyboard/.Ime"
            [notifications]
            do_not_disturb = "Priority"
            access = ["nodomain.freeyourgadget.gadgetbridge"]
            no_access = ["com.google.android.as"]
            dnd_access = ["com.x"]
            no_dnd_access = ["com.y"]"#,
        )
        .unwrap();
        assert_eq!(
            d.keyboard.as_deref(),
            Some("org.fossify.keyboard/org.fossify.keyboard.Ime")
        );
        assert_eq!(d.dnd.as_deref(), Some("priority"));
        assert!(d.notification_access["nodomain.freeyourgadget.gadgetbridge"]);
        assert!(!d.notification_access["com.google.android.as"]);
        assert!(d.dnd_access["com.x"] && !d.dnd_access["com.y"]);
        assert_eq!(d.rule_count(), 6);
        for (v, want) in [
            ("false", "off"),
            ("\"none\"", "silence"),
            ("\"alarms\"", "alarms"),
            ("\"all\"", "off"),
        ] {
            let d = parse(&format!("[notifications]\ndo_not_disturb = {v}")).unwrap();
            assert_eq!(d.dnd.as_deref(), Some(want));
        }
        for bad in [
            "[notifications]\ndo_not_disturb = \"sometimes\"",
            "[notifications]\ndo_not_disturb = true",
            "[notifications]\naccess = [\"com.x\"]\nno_access = [\"com.x\"]",
            "[notifications]\ndnd_access = [\"com.x; reboot\"]",
            "[notifications]\nchannels = []",
            "[input]\nkeyboard = \"com.x/'; reboot\"",
            "[input]\nkeyboard = \"\"",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse("[input]\nkeyboard = \"com.x\"")
                .unwrap()
                .keyboard
                .as_deref(),
            Some("com.x")
        );
    }

    #[test]
    fn device_config_and_quick_settings() {
        let d = parse(
            r#"[device_config]
            sync = "Disabled"
            [device_config.activity_manager]
            max_cached_processes = 64
            some_flag = true
            gone = { unset = true }
            [device_config.privacy]
            "com.android.x.flag" = "on"
            [quick_settings]
            tiles = ["internet", "bt", "org.x/org.x.Tile", "flashlight"]"#,
        )
        .unwrap();
        assert_eq!(d.device_config_sync.as_deref(), Some("persistent"));
        let get = |ns: &str, k: &str| d.device_config[&(ns.to_string(), k.to_string())].clone();
        assert_eq!(
            get("activity_manager", "max_cached_processes"),
            SettingWant::Put("64".into())
        );
        // DeviceConfig's booleans are words, unlike settings' 1/0.
        assert_eq!(
            get("activity_manager", "some_flag"),
            SettingWant::Put("true".into())
        );
        assert_eq!(get("activity_manager", "gone"), SettingWant::Unset);
        assert_eq!(
            get("privacy", "com.android.x.flag"),
            SettingWant::Put("on".into())
        );
        assert_eq!(
            d.qs_tiles.as_deref().unwrap(),
            ["internet", "bt", "custom(org.x/.Tile)", "flashlight"]
        );
        assert_eq!(d.rule_count(), 6);
        for (v, want) in [
            ("\"until_reboot\"", "until_reboot"),
            ("\"enabled\"", "none"),
        ] {
            let d = parse(&format!("[device_config]\nsync = {v}")).unwrap();
            assert_eq!(d.device_config_sync.as_deref(), Some(want));
            assert!(!d.is_empty());
        }
        for bad in [
            "[device_config]\nsync = \"sometimes\"",
            "[device_config]\nsync = false",
            "[device_config]\nmax_cached_processes = 64",
            "[device_config.\"a b\"]\nx = 1",
            "[device_config.ns]\n\"a=b\" = 1",
            "[device_config.ns]\n\"a/b\" = 1",
            "[device_config.ns]\nx = [1]",
            "[quick_settings]\ntiles = []",
            "[quick_settings]\ntiles = [\"bt\", \"bt\"]",
            "[quick_settings]\ntiles = [\"a,b\"]",
            "[quick_settings]\ntiles = [\"x'; reboot\"]",
            "[quick_settings]\ncolumns = 4",
            "[quick_settings]\ntiles = [\"bt\"]\n[settings.secure]\nsysui_qs_tiles = \"bt\"",
        ] {
            assert!(parse(bad).is_err(), "should reject: {bad}");
        }
    }
}
