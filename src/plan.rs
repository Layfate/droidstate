//! Diff a [`Desired`] state against a live device. Each [`Change`] carries
//! the actions that make it happen *and* the actions that undo it, computed
//! from what was on the device at plan time.

use crate::android::{
    Action, DeviceInfo, MIN_QS_TILES, Namespace, PkgState, QS_TILES_SETTING, Source, Target,
    component_matches, component_package, glob_match, night_mode_label, parse_tiles, role_alias,
    same_device_config, short_component, sync_label, tile_package,
};
use crate::config::{Desired, SettingWant, WantPkg, same_setting};
use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Install,
    Package,
    Setting,
    Permission,
    Appop,
    Role,
    Display,
    Battery,
    Keyboard,
    Notifications,
    DeviceConfig,
    QuickSettings,
}

impl Kind {
    /// "1 install", "3 settings", ...
    pub fn count(self, n: usize) -> String {
        let (one, many) = match self {
            Kind::Install => ("app install", "app installs"),
            Kind::Package => ("package", "packages"),
            Kind::Setting => ("setting", "settings"),
            Kind::Permission => ("permission", "permissions"),
            Kind::Appop => ("app-op", "app-ops"),
            Kind::Role => ("default app", "default apps"),
            Kind::Display => ("display setting", "display settings"),
            Kind::Battery => ("battery exemption", "battery exemptions"),
            Kind::Keyboard => ("keyboard", "keyboards"),
            Kind::Notifications => ("notification setting", "notification settings"),
            Kind::DeviceConfig => ("device_config flag", "device_config flags"),
            Kind::QuickSettings => ("Quick Settings layout", "Quick Settings layouts"),
        };
        format!("{n} {}", if n == 1 { one } else { many })
    }

    pub fn heading(self) -> &'static str {
        match self {
            Kind::Install => "apps to install",
            Kind::Package => "packages",
            Kind::Setting => "settings",
            Kind::Permission => "permissions",
            Kind::Appop => "app-ops",
            Kind::Role => "default apps",
            Kind::Display => "display",
            Kind::Battery => "battery optimization",
            Kind::Keyboard => "keyboard",
            Kind::Notifications => "notifications",
            Kind::DeviceConfig => "device_config",
            Kind::QuickSettings => "quick settings",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub kind: Kind,
    pub subject: String,
    pub from: String,
    pub to: String,
    pub actions: Vec<Action>,
    pub undo: Vec<Action>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub device: DeviceInfo,
    pub changes: Vec<Change>,
    /// Things that were skipped or can't be done; informational.
    pub notes: Vec<String>,
    /// Problems that make `apply` refuse to run (overridable with --force).
    pub blockers: Vec<String>,
}

impl Plan {
    pub fn is_clean(&self) -> bool {
        self.changes.is_empty()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PlanOptions {
    /// Allow touching packages on the critical list and ignore device guards.
    pub force: bool,
}

/// Packages whose removal or disabling can leave a phone unusable (or cut
/// off adb, which droidstate itself needs).
pub const CRITICAL: &[(&str, &str)] = &[
    ("android", "the Android framework"),
    (
        "com.android.systemui",
        "status bar, navigation and lock screen",
    ),
    ("com.android.settings", "the Settings app"),
    ("com.android.shell", "adb shell, which droidstate needs"),
    ("com.android.phone", "calls and mobile data"),
    ("com.android.server.telecom", "call routing"),
    ("com.android.providers.settings", "settings storage"),
    ("com.android.providers.telephony", "SMS and APN storage"),
    ("com.android.providers.contacts", "contacts storage"),
    ("com.android.providers.media", "media storage"),
    ("com.google.android.providers.media.module", "media storage"),
    ("com.android.externalstorage", "file storage access"),
    ("com.android.permissioncontroller", "permission prompts"),
    (
        "com.google.android.permissioncontroller",
        "permission prompts",
    ),
    ("com.android.packageinstaller", "app installs"),
    ("com.google.android.packageinstaller", "app installs"),
    ("com.android.networkstack", "networking"),
    ("com.google.android.networkstack", "networking"),
    ("com.android.bluetooth", "Bluetooth"),
    ("com.android.nfc", "NFC"),
    ("com.android.se", "secure element (payments)"),
    ("com.android.inputmethod.latin", "the default keyboard"),
    (
        "com.google.android.inputmethod.latin",
        "the default keyboard (Gboard)",
    ),
    ("com.android.launcher3", "the home screen"),
    ("com.google.android.apps.nexuslauncher", "the home screen"),
    ("com.sec.android.app.launcher", "the home screen"),
    // TVs and headsets: their home screens and settings, so a debloat glob
    // can't leave a box with nothing to navigate.
    (
        "com.google.android.tvlauncher",
        "the Android TV home screen",
    ),
    (
        "com.google.android.leanbacklauncher",
        "the Android TV home screen",
    ),
    (
        "com.google.android.apps.tv.launcherx",
        "the Google TV home screen",
    ),
    ("com.android.tv.settings", "the Android TV Settings app"),
    ("com.amazon.tv.launcher", "the Fire TV home screen"),
    ("com.oculus.vrshell", "the Quest home environment"),
    ("com.oculus.systemux", "the Quest system interface"),
    ("com.samsung.android.honeyboard", "the default keyboard"),
    (
        "com.google.android.gms",
        "Google Play services (breaks most Google apps)",
    ),
    ("com.google.android.gsf", "Google services framework"),
    ("com.android.vending", "the Play Store (app updates)"),
    ("com.android.webview", "WebView (many apps render with it)"),
    (
        "com.google.android.webview",
        "WebView (many apps render with it)",
    ),
    (
        "com.google.android.trichromelibrary",
        "the WebView/Chrome shared library",
    ),
    ("com.android.documentsui", "the system file picker"),
    ("com.google.android.documentsui", "the system file picker"),
    (
        "com.android.intentresolver",
        "the share sheet and app chooser",
    ),
    (
        "com.android.credentialmanager",
        "passkeys and saved passwords",
    ),
    ("com.android.keychain", "certificate storage"),
    ("com.android.location.fused", "location"),
    ("com.android.inputdevices", "keyboard layouts"),
    ("com.android.mms.service", "MMS"),
    ("com.android.carrierconfig", "carrier configuration"),
    ("com.android.cellbroadcastreceiver", "emergency alerts"),
    (
        "com.google.android.cellbroadcastreceiver",
        "emergency alerts",
    ),
    ("com.android.cellbroadcastservice", "emergency alerts"),
    (
        "com.google.android.cellbroadcastservice",
        "emergency alerts",
    ),
    ("com.android.emergency", "emergency information"),
    ("com.android.ext.services", "core system services"),
    ("com.google.android.ext.services", "core system services"),
    ("com.android.wifi.resources", "Wi-Fi"),
    ("com.google.android.wifi.resources", "Wi-Fi"),
    ("com.android.connectivity.resources", "networking"),
    ("com.google.android.connectivity.resources", "networking"),
    (
        "com.android.server.deviceconfig.resources",
        "core system services",
    ),
    (
        "com.google.android.modulemetadata",
        "system update metadata",
    ),
    ("com.android.devicelockcontroller", "device lock"),
    ("com.android.storagemanager", "storage management"),
];

/// A single glob changing more packages than this blocks the plan.
pub const MAX_GLOB_CHANGES: usize = 25;

pub fn critical_reason(pkg: &str) -> Option<&'static str> {
    if let Some((_, r)) = CRITICAL.iter().find(|(p, _)| *p == pkg) {
        return Some(r);
    }
    // Families that are infrastructure no matter what they are called.
    if pkg.contains("auto_generated_rro") || pkg.contains("auto_generated_characteristics_rro") {
        return Some("a system resource overlay");
    }
    if pkg.starts_with("com.android.internal.")
        || pkg.contains(".overlay.")
        || pkg.ends_with(".overlay")
    {
        return Some("a system overlay");
    }
    if pkg.starts_with("com.android.providers.") || pkg.starts_with("com.google.android.providers.")
    {
        return Some("a system content provider");
    }
    None
}

fn target_state(w: WantPkg) -> PkgState {
    match w {
        WantPkg::Remove => PkgState::Removed,
        WantPkg::Disable => PkgState::Disabled,
        WantPkg::Enable => PkgState::Enabled,
    }
}

/// Actions to move a package between states, and the actions that undo it.
pub fn transition(pkg: &str, from: PkgState, to: PkgState) -> Option<(Vec<Action>, Vec<Action>)> {
    use PkgState::*;
    let p = || pkg.to_string();
    let remove = || Action::RemoveForUser { package: p() };
    let restore = || Action::RestoreForUser { package: p() };
    let disable = || Action::Disable { package: p() };
    let enable = || Action::Enable { package: p() };
    Some(match (from, to) {
        (a, b) if a == b => return None,
        (Absent, _) | (_, Absent) => return None,
        (Enabled, Removed) => (vec![remove()], vec![restore()]),
        (Disabled, Removed) => (vec![remove()], vec![restore(), disable()]),
        (Enabled, Disabled) => (vec![disable()], vec![enable()]),
        (Removed, Disabled) => (vec![restore(), disable()], vec![remove()]),
        (Disabled, Enabled) => (vec![enable()], vec![disable()]),
        (Removed, Enabled) => (vec![restore(), enable()], vec![remove()]),
        _ => return None,
    })
}

fn show(v: Option<&String>) -> String {
    match v {
        Some(s) if s.is_empty() => "\"\"".into(),
        Some(s) => s.clone(),
        None => "(unset)".into(),
    }
}

pub fn build(target: &dyn Target, desired: &Desired, opts: PlanOptions) -> Result<Plan> {
    let device = target.info()?;
    let mut plan = Plan {
        device: device.clone(),
        changes: Vec::new(),
        notes: Vec::new(),
        blockers: Vec::new(),
    };
    let block = |plan: &mut Plan, msg: String| {
        if opts.force {
            plan.notes.push(format!("forced: {msg}"));
        } else {
            plan.blockers.push(msg);
        }
    };

    // ---- device guards
    let g = &desired.device;
    if let Some(m) = &g.manufacturer
        && !m.eq_ignore_ascii_case(&device.manufacturer)
    {
        block(
            &mut plan,
            format!(
                "profile is for manufacturer `{m}`, this device is `{}`",
                device.manufacturer
            ),
        );
    }
    if !g.model.is_empty()
        && !g
            .model
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&device.model))
    {
        block(
            &mut plan,
            format!(
                "profile is for model {}, this device is `{}`",
                g.model.join(" / "),
                device.model
            ),
        );
    }
    if let Some(min) = g.min_sdk
        && device.sdk < min
    {
        block(
            &mut plan,
            format!("profile needs SDK {min}+, device has {}", device.sdk),
        );
    }
    if let Some(max) = g.max_sdk
        && device.sdk > max
    {
        block(
            &mut plan,
            format!(
                "profile supports up to SDK {max}, device has {}",
                device.sdk
            ),
        );
    }
    if !g.abi.is_empty() && !g.abi.iter().any(|a| device.abis.contains(a)) {
        block(
            &mut plan,
            format!(
                "profile needs a {} device, this one runs {}",
                g.abi.join(" or "),
                if device.abis.is_empty() {
                    "an unknown CPU".to_string()
                } else {
                    device.abis.join(", ")
                }
            ),
        );
    }
    // Hardware features are read once, and only if something needs them.
    let mut features: Option<BTreeSet<String>> = None;
    if !g.features.is_empty() {
        let have = target.features()?;
        let missing: Vec<&str> = g
            .features
            .iter()
            .filter(|f| !have.contains(*f))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            block(
                &mut plan,
                format!(
                    "profile needs {}, which this device lacks",
                    missing.join(", ")
                ),
            );
        }
        features = Some(have);
    }

    let inv = target.packages()?;
    let mut will_install: BTreeSet<String> = BTreeSet::new();
    let mut will_exist: BTreeSet<String> = inv.installed.clone();

    // ---- installs
    for (pkg, ins) in &desired.install {
        let state = inv.state(pkg);
        let change = |from: &str, to: String, actions, undo| Change {
            kind: Kind::Install,
            subject: pkg.clone(),
            from: from.into(),
            to,
            actions,
            undo,
            warning: None,
        };
        match state {
            PkgState::Enabled => {}
            PkgState::Disabled | PkgState::Removed => {
                let (a, u) = transition(pkg, state, PkgState::Enabled).unwrap();
                plan.changes
                    .push(change(&state.to_string(), "enabled".into(), a, u));
                will_exist.insert(pkg.clone());
            }
            PkgState::Absent => {
                if ins.source == Source::Manual {
                    plan.notes.push(format!(
                        "{pkg} is not installed and is marked \"manual\"; install it yourself"
                    ));
                    continue;
                }
                let mut to = format!("installed from {}", ins.source);
                let source = match &ins.source {
                    // Local APKs are checked now, so `plan` shows problems
                    // before anything touches the device.
                    Source::Apk { paths } => {
                        let full: Vec<String> = paths
                            .iter()
                            .map(|p| ins.base_dir.join(p).display().to_string())
                            .collect();
                        let checked = (|| -> Result<(Vec<String>, Vec<crate::apk::ApkInfo>)> {
                            let files = crate::fetch::local_apk_files(&full)?;
                            let infos = files
                                .iter()
                                .map(|f| {
                                    let bytes = std::fs::read(f)
                                        .with_context(|| format!("APK file {f} not found"))?;
                                    crate::apk::inspect(&bytes).with_context(|| f.clone())
                                })
                                .collect::<Result<Vec<_>>>()?;
                            Ok((files, infos))
                        })();
                        let (files, infos) = match checked {
                            Ok(v) => v,
                            Err(e) => {
                                plan.blockers.push(format!("{pkg}: {e:#}"));
                                continue;
                            }
                        };
                        if features.is_none()
                            && infos.iter().any(|i| !i.required_features.is_empty())
                        {
                            features = Some(target.features()?);
                        }
                        let problems = crate::fetch::problems_for(
                            &infos,
                            pkg,
                            ins.cert.as_deref(),
                            &device,
                            features.as_ref(),
                            opts.force,
                        );
                        if !problems.is_empty() {
                            for p in problems {
                                plan.blockers.push(format!("{pkg}: {}", p.message()));
                            }
                            continue;
                        }
                        if let Some(v) = infos
                            .iter()
                            .find(|i| i.split.is_none())
                            .and_then(|i| i.version_name.clone())
                        {
                            to = format!("{to} ({v})");
                        }
                        Source::Apk { paths: files }
                    }
                    s => s.clone(),
                };
                if ins.cert.is_some() {
                    to.push_str(", signer pinned");
                }
                plan.changes.push(change(
                    "absent",
                    to,
                    vec![Action::InstallApk {
                        package: pkg.clone(),
                        source,
                        cert: ins.cert.clone(),
                    }],
                    vec![Action::Uninstall {
                        package: pkg.clone(),
                    }],
                ));
                will_install.insert(pkg.clone());
                will_exist.insert(pkg.clone());
            }
        }
    }

    // ---- package rules
    // Per glob: packages it would change, and essential ones it skipped.
    let mut glob_hits: BTreeMap<String, usize> = BTreeMap::new();
    let mut glob_kept: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for pkg in &inv.known {
        if desired.install.contains_key(pkg) {
            continue;
        }
        let Some(rule) = desired.rule_for(pkg) else {
            continue;
        };
        let from = inv.state(pkg);
        let to = target_state(rule.want);
        let Some((actions, undo)) = transition(pkg, from, to) else {
            continue;
        };
        if rule.want != WantPkg::Enable
            && let Some(reason) = critical_reason(pkg)
        {
            if rule.is_glob() {
                glob_kept
                    .entry(rule.pattern.clone())
                    .or_default()
                    .push(format!("{pkg} ({reason})"));
                continue;
            }
            block(
                &mut plan,
                format!(
                    "refusing to {} {pkg}: it is {reason}",
                    if rule.want == WantPkg::Remove {
                        "remove"
                    } else {
                        "disable"
                    }
                ),
            );
            if !opts.force {
                continue;
            }
        }
        let third_party_removal = rule.want == WantPkg::Remove && inv.third_party.contains(pkg);
        let warning = third_party_removal.then(|| {
            "an app you installed: removing deletes its APK (data is kept), so undo \
             can't bring it back; reinstall it instead"
                .to_string()
        });
        let undo = if third_party_removal {
            Vec::new()
        } else {
            undo
        };
        // Disabled apps are still installed (permissions and app-ops apply);
        // removed ones are not.
        if to == PkgState::Removed {
            will_exist.remove(pkg);
        } else {
            will_exist.insert(pkg.clone());
        }
        if rule.is_glob() {
            *glob_hits.entry(rule.pattern.clone()).or_default() += 1;
        }
        plan.changes.push(Change {
            kind: Kind::Package,
            subject: pkg.clone(),
            from: from.to_string(),
            to: to.to_string(),
            actions,
            undo,
            warning,
        });
    }
    for (pattern, kept) in &glob_kept {
        let shown: Vec<&str> = kept.iter().take(4).map(String::as_str).collect();
        let more = kept.len().saturating_sub(shown.len());
        plan.notes.push(format!(
            "`{pattern}` left {} essential package(s) alone: {}{}",
            kept.len(),
            shown.join(", "),
            if more > 0 {
                format!(", and {more} more")
            } else {
                String::new()
            }
        ));
    }
    for (pattern, n) in &glob_hits {
        if *n > MAX_GLOB_CHANGES {
            block(
                &mut plan,
                format!(
                    "`{pattern}` would change {n} packages, which is almost certainly too broad; \
                 list the packages you mean (or pass --force)"
                ),
            );
        }
    }
    if !plan.blockers.is_empty() && !opts.force {
        // Don't show 100 package lines under a blocked plan.
        let broad: Vec<&String> = glob_hits
            .iter()
            .filter(|(_, n)| **n > MAX_GLOB_CHANGES)
            .map(|(p, _)| p)
            .collect();
        plan.changes.retain(|c| {
            c.kind != Kind::Package
                || desired
                    .rule_for(&c.subject)
                    .is_none_or(|r| !broad.contains(&&r.pattern))
        });
    }
    for rule in &desired.package_rules {
        let hit = inv.known.iter().any(|p| glob_match(&rule.pattern, p));
        if !hit {
            plan.notes.push(format!(
                "{}: no such package on this device ({})",
                rule.pattern, rule.origin
            ));
        }
    }

    // ---- settings (the Quick Settings layout is a secure setting too)
    let namespaces: Vec<Namespace> = desired
        .settings
        .keys()
        .map(|(ns, _)| *ns)
        .chain(desired.qs_tiles.as_ref().map(|_| Namespace::Secure))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let current = target.settings_many(&namespaces)?;
    for ((ns, key), want) in &desired.settings {
        let cur = current[ns].get(key);
        let subject = format!("{ns}/{key}");
        let (to, actions, undo) = match want {
            SettingWant::Put(v) => {
                if cur.is_some_and(|c| same_setting(c, v)) {
                    continue;
                }
                let undo = match cur {
                    Some(old) => Action::PutSetting {
                        namespace: *ns,
                        key: key.clone(),
                        value: old.clone(),
                    },
                    None => Action::DeleteSetting {
                        namespace: *ns,
                        key: key.clone(),
                    },
                };
                (
                    v.clone(),
                    vec![Action::PutSetting {
                        namespace: *ns,
                        key: key.clone(),
                        value: v.clone(),
                    }],
                    vec![undo],
                )
            }
            SettingWant::Unset => {
                let Some(old) = cur else { continue };
                (
                    "(unset)".to_string(),
                    vec![Action::DeleteSetting {
                        namespace: *ns,
                        key: key.clone(),
                    }],
                    vec![Action::PutSetting {
                        namespace: *ns,
                        key: key.clone(),
                        value: old.clone(),
                    }],
                )
            }
        };
        plan.changes.push(Change {
            kind: Kind::Setting,
            subject,
            from: show(cur),
            to: if to.is_empty() { "\"\"".into() } else { to },
            actions,
            undo,
            warning: None,
        });
    }

    // ---- permissions
    let mut by_pkg: BTreeMap<&str, Vec<(&str, bool)>> = BTreeMap::new();
    for ((pkg, perm), granted) in &desired.permissions {
        by_pkg.entry(pkg).or_default().push((perm, *granted));
    }
    // Read every package we need in one batch.
    let wanted: BTreeMap<String, BTreeSet<String>> = by_pkg
        .iter()
        .filter(|(p, _)| will_exist.contains(**p) && !will_install.contains(**p))
        .map(|(p, perms)| {
            (
                p.to_string(),
                perms.iter().map(|(n, _)| n.to_string()).collect(),
            )
        })
        .collect();
    let mut perm_state = target.permissions_many(&wanted)?;
    for (pkg, perms) in by_pkg {
        if will_install.contains(pkg) {
            // Fresh installs start with nothing granted.
            for (perm, granted) in perms.into_iter().filter(|(_, g)| *g) {
                plan.changes
                    .push(perm_change(pkg, perm, "(new install)", granted));
            }
            continue;
        }
        if !will_exist.contains(pkg) {
            plan.notes
                .push(format!("permissions for {pkg}: not installed, skipped"));
            continue;
        }
        let Some(state) = perm_state.remove(pkg).flatten() else {
            plan.notes
                .push(format!("permissions for {pkg}: package not found, skipped"));
            continue;
        };
        for (perm, want) in perms {
            if !state.requested.contains(perm) {
                plan.notes
                    .push(format!("{pkg} does not request {perm}, skipped"));
                continue;
            }
            let cur = state.is_granted(perm);
            if cur != want {
                plan.changes.push(perm_change(
                    pkg,
                    perm,
                    if cur { "granted" } else { "denied" },
                    want,
                ));
            }
        }
    }

    // ---- app-ops
    let to_read: Vec<(String, String)> = desired
        .appops
        .keys()
        .filter(|(p, _)| will_exist.contains(p) && !will_install.contains(p))
        .cloned()
        .collect();
    let mut modes: BTreeMap<(String, String), Result<String>> = to_read
        .iter()
        .cloned()
        .zip(target.appops_many(&to_read))
        .collect();
    for ((pkg, op), mode) in &desired.appops {
        let cur = if will_install.contains(pkg) {
            "default".to_string()
        } else if !will_exist.contains(pkg) {
            plan.notes
                .push(format!("app-op {op} for {pkg}: not installed, skipped"));
            continue;
        } else {
            match modes.remove(&(pkg.clone(), op.clone())) {
                Some(Ok(m)) => m,
                Some(Err(e)) => {
                    plan.blockers.push(format!("{e:#}"));
                    continue;
                }
                None => unreachable!("every existing package's app-op was read"),
            }
        };
        if &cur == mode {
            continue;
        }
        plan.changes.push(Change {
            kind: Kind::Appop,
            subject: format!("{pkg} {op}"),
            from: cur.clone(),
            to: mode.clone(),
            actions: vec![Action::SetAppop {
                package: pkg.clone(),
                op: op.clone(),
                mode: mode.clone(),
            }],
            undo: vec![Action::SetAppop {
                package: pkg.clone(),
                op: op.clone(),
                mode: cur,
            }],
            warning: None,
        });
    }

    // ---- roles
    let roles: Vec<String> = desired
        .roles
        .iter()
        .filter(|(_, p)| will_exist.contains(*p))
        .map(|(r, _)| r.clone())
        .collect();
    let mut holders_of: BTreeMap<String, Result<Vec<String>>> = roles
        .iter()
        .cloned()
        .zip(target.role_holders_many(&roles))
        .collect();
    for (role, pkg) in &desired.roles {
        if !will_exist.contains(pkg) {
            plan.notes.push(format!(
                "can't make {pkg} the {} app: it is not installed",
                role_alias(role)
            ));
            continue;
        }
        let holders = match holders_of.remove(role) {
            Some(Ok(h)) => h,
            Some(Err(e)) => {
                plan.blockers.push(format!("{e:#}"));
                continue;
            }
            None => unreachable!("every role with an installed target was read"),
        };
        if holders.iter().any(|h| h == pkg) {
            continue;
        }
        let undo = match holders.first() {
            Some(old) => Action::AddRoleHolder {
                role: role.clone(),
                package: old.clone(),
            },
            None => Action::RemoveRoleHolder {
                role: role.clone(),
                package: pkg.clone(),
            },
        };
        plan.changes.push(Change {
            kind: Kind::Role,
            subject: role_alias(role).to_string(),
            from: holders.first().cloned().unwrap_or_else(|| "(none)".into()),
            to: pkg.clone(),
            actions: vec![Action::AddRoleHolder {
                role: role.clone(),
                package: pkg.clone(),
            }],
            undo: vec![undo],
            warning: None,
        });
    }

    // ---- dark mode
    if let Some(want) = &desired.dark_mode {
        match target.night_mode() {
            Ok(cur) if &cur == want => {}
            Ok(cur) => plan.changes.push(Change {
                kind: Kind::Display,
                subject: "dark mode".into(),
                from: night_mode_label(&cur).into(),
                to: night_mode_label(want).into(),
                actions: vec![Action::SetNightMode { mode: want.clone() }],
                undo: vec![Action::SetNightMode { mode: cur }],
                warning: None,
            }),
            Err(e) => plan.blockers.push(format!("{e:#}")),
        }
    }

    // ---- battery optimization
    if !desired.battery.is_empty() {
        let whitelist = target.power_whitelist()?;
        let label = |u: bool| if u { "unrestricted" } else { "optimized" };
        for (pkg, &want) in &desired.battery {
            let new = will_install.contains(pkg);
            if !new && !will_exist.contains(pkg) {
                plan.notes.push(format!(
                    "battery optimization for {pkg}: not installed, skipped"
                ));
                continue;
            }
            let cur = !new && whitelist.contains(pkg);
            if cur == want {
                continue;
            }
            if !want && whitelist.system.contains(pkg) {
                plan.notes.push(format!(
                    "{pkg} is exempted from battery optimization by the system; \
                     it can't be optimized over adb, skipped"
                ));
                continue;
            }
            let (on, off) = (
                Action::BatteryUnrestrict {
                    package: pkg.clone(),
                },
                Action::BatteryOptimize {
                    package: pkg.clone(),
                },
            );
            let (act, undo) = if want { (on, off) } else { (off, on) };
            plan.changes.push(Change {
                kind: Kind::Battery,
                subject: pkg.clone(),
                from: if new { "(new install)" } else { label(cur) }.into(),
                to: label(want).into(),
                actions: vec![act],
                // Uninstalling a fresh install drops its exemption too.
                undo: if new { vec![] } else { vec![undo] },
                warning: None,
            });
        }
    }

    if let Some(want) = &desired.keyboard {
        plan_keyboard(target, want, &will_exist, &will_install, &mut plan)?;
    }
    if desired.dnd.is_some()
        || !desired.notification_access.is_empty()
        || !desired.dnd_access.is_empty()
    {
        plan_notifications(target, desired, &will_exist, &will_install, &mut plan)?;
    }
    if desired.device_config_sync.is_some() || !desired.device_config.is_empty() {
        plan_device_config(target, desired, device.sdk, &mut plan);
    }
    if let Some(tiles) = &desired.qs_tiles {
        let cur = current
            .get(&Namespace::Secure)
            .and_then(|s| s.get(QS_TILES_SETTING));
        plan_tiles(tiles, cur, &will_exist, &mut plan);
    }

    Ok(plan)
}

/// Shown when a profile sets flags but leaves server sync on.
pub const SYNC_HINT: &str = "Google Play services can overwrite device_config flags with server \
                             values; add `sync = \"disabled\"` under [device_config] to keep yours";

fn plan_device_config(target: &dyn Target, desired: &Desired, sdk: u32, plan: &mut Plan) {
    if sdk < 29 {
        plan.blockers.push(format!(
            "device_config flags need Android 10 or newer (this device has SDK {sdk})"
        ));
        return;
    }
    // Sync first: flags written while it is on can be overwritten.
    let cur_sync = if sdk >= 31 {
        match target.device_config_sync() {
            Ok(m) => Some(m),
            Err(e) => {
                plan.blockers.push(format!("{e:#}"));
                return;
            }
        }
    } else {
        None
    };
    if let Some(want) = &desired.device_config_sync {
        match &cur_sync {
            None => plan.blockers.push(format!(
                "[device_config] sync needs Android 12 or newer (this device has SDK {sdk})"
            )),
            Some(cur) if cur == want => {}
            Some(cur) => plan.changes.push(simple(
                Kind::DeviceConfig,
                "server sync".into(),
                sync_label(cur),
                sync_label(want),
                Action::SetDeviceConfigSync { mode: want.clone() },
                vec![Action::SetDeviceConfigSync { mode: cur.clone() }],
            )),
        }
    }
    let sync_on = desired
        .device_config_sync
        .as_deref()
        .or(cur_sync.as_deref())
        == Some("none");
    if sync_on && !desired.device_config.is_empty() {
        plan.notes.push(SYNC_HINT.into());
    }

    let namespaces: Vec<String> = desired
        .device_config
        .keys()
        .map(|(ns, _)| ns.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let current = match target.device_config_many(&namespaces) {
        Ok(c) => c,
        Err(e) => {
            plan.blockers.push(format!("{e:#}"));
            return;
        }
    };
    for ((ns, key), want) in &desired.device_config {
        let cur = current.get(ns).and_then(|m| m.get(key));
        let put = |v: &String| Action::PutDeviceConfig {
            namespace: ns.clone(),
            key: key.clone(),
            value: v.clone(),
        };
        let delete = || Action::DeleteDeviceConfig {
            namespace: ns.clone(),
            key: key.clone(),
        };
        let (to, action) = match want {
            SettingWant::Put(v) if cur.is_some_and(|c| same_device_config(c, v)) => continue,
            SettingWant::Put(v) => (show(Some(v)), put(v)),
            SettingWant::Unset if cur.is_none() => continue,
            SettingWant::Unset => ("(unset)".to_string(), delete()),
        };
        plan.changes.push(simple(
            Kind::DeviceConfig,
            format!("{ns}/{key}"),
            &show(cur),
            &to,
            action,
            vec![cur.map_or_else(delete, put)],
        ));
    }
}

fn plan_tiles(
    want: &[String],
    cur: Option<&String>,
    will_exist: &BTreeSet<String>,
    plan: &mut Plan,
) {
    // SystemUI drops tiles of apps that aren't installed; asking for them
    // would show as drift forever.
    let mut tiles = Vec::new();
    for t in want {
        match tile_package(t) {
            Some(pkg) if !will_exist.contains(pkg) => plan.notes.push(format!(
                "Quick Settings tile {t}: {pkg} is not installed, left out"
            )),
            _ => tiles.push(t.clone()),
        }
    }
    let have = cur.map(|c| parse_tiles(c));
    if have.as_ref() == Some(&tiles) {
        return;
    }
    let warning = (tiles.len() < MIN_QS_TILES).then(|| {
        format!(
            "Android ignores a layout with fewer than {MIN_QS_TILES} tiles on most phones; \
             list at least {MIN_QS_TILES}"
        )
    });
    let undo = match &have {
        Some(old) => Action::SetQsTiles { tiles: old.clone() },
        None => Action::DeleteSetting {
            namespace: Namespace::Secure,
            key: QS_TILES_SETTING.into(),
        },
    };
    plan.changes.push(Change {
        warning,
        ..simple(
            Kind::QuickSettings,
            "tiles".into(),
            // The old layout is in the undo snapshot; a count keeps the line short.
            &have.map_or_else(|| "(default)".into(), |h| format!("{} tiles", h.len())),
            &format!("{} tiles: {}", tiles.len(), tiles.join(", ")),
            Action::SetQsTiles { tiles },
            vec![undo],
        )
    });
}

fn simple(kind: Kind, subject: String, from: &str, to: &str, a: Action, u: Vec<Action>) -> Change {
    Change {
        kind,
        subject,
        from: from.into(),
        to: to.into(),
        actions: vec![a],
        undo: u,
        warning: None,
    }
}

fn plan_keyboard(
    target: &dyn Target,
    want: &str,
    will_exist: &BTreeSet<String>,
    will_install: &BTreeSet<String>,
    plan: &mut Plan,
) -> Result<()> {
    let pkg = component_package(want);
    if !will_exist.contains(pkg) {
        plan.notes.push(format!(
            "can't make {pkg} the keyboard: it is not installed"
        ));
        return Ok(());
    }
    let imes = target.input_methods()?;
    let cur = imes.default.clone();
    if cur.as_deref().is_some_and(|c| component_matches(want, c)) {
        return Ok(());
    }
    let new = will_install.contains(pkg);
    // An app installed in this run is resolved to its input method when
    // the keyboard is set; anything else is resolved now.
    let ime = if new {
        want.to_string()
    } else {
        let found: Vec<&String> = imes
            .of_package(pkg)
            .into_iter()
            .filter(|c| component_matches(want, c))
            .collect();
        match found.as_slice() {
            [one] => (*one).clone(),
            [] => {
                plan.blockers.push(if want.contains('/') {
                    format!(
                        "keyboard {}: no such input method on this device",
                        short_component(want)
                    )
                } else {
                    format!("keyboard {pkg}: this app is not a keyboard")
                });
                return Ok(());
            }
            many => {
                let names: Vec<String> = many.iter().map(|c| short_component(c)).collect();
                plan.blockers.push(format!(
                    "keyboard {pkg} has several input methods ({}); name one, e.g. keyboard = \"{}\"",
                    names.join(", "),
                    names[0]
                ));
                return Ok(());
            }
        }
    };
    let mut undo = Vec::new();
    if let Some(old) = &cur {
        undo.push(Action::SetKeyboard { ime: old.clone() });
    }
    // Leave the enabled list as it was, too (a fresh install's keyboard
    // goes away with the app).
    if !new && !imes.enabled.contains(&ime) {
        undo.push(Action::DisableKeyboard { ime: ime.clone() });
    }
    plan.changes.push(simple(
        Kind::Keyboard,
        "keyboard".into(),
        &cur.as_deref()
            .map(short_component)
            .unwrap_or_else(|| "(none)".into()),
        &if new {
            format!("{} (new install)", short_component(&ime))
        } else {
            short_component(&ime)
        },
        Action::SetKeyboard { ime },
        undo,
    ));
    Ok(())
}

fn plan_notifications(
    target: &dyn Target,
    desired: &Desired,
    will_exist: &BTreeSet<String>,
    will_install: &BTreeSet<String>,
    plan: &mut Plan,
) -> Result<()> {
    let st = target.notifications()?;
    if let Some(want) = &desired.dnd
        && *want != st.dnd
    {
        plan.changes.push(simple(
            Kind::Notifications,
            "do not disturb".into(),
            &st.dnd,
            want,
            Action::SetDnd { mode: want.clone() },
            vec![Action::SetDnd {
                mode: st.dnd.clone(),
            }],
        ));
    }
    let label = |b: bool| if b { "allowed" } else { "not allowed" };

    for (pkg, &want) in &desired.notification_access {
        let subject = format!("{pkg} notification access");
        if will_install.contains(pkg) {
            // Uninstalling a fresh install drops its access, so no undo.
            if want {
                plan.changes.push(simple(
                    Kind::Notifications,
                    subject,
                    "(new install)",
                    label(true),
                    Action::AllowListener {
                        component: pkg.clone(),
                    },
                    vec![],
                ));
            }
            continue;
        }
        if !will_exist.contains(pkg) {
            plan.notes.push(format!(
                "notification access for {pkg}: not installed, skipped"
            ));
            continue;
        }
        if st.has_listener(pkg) == want {
            continue;
        }
        let comps: Vec<String> = if want {
            st.listener_services
                .iter()
                .filter(|c| component_package(c) == pkg)
                .cloned()
                .collect()
        } else {
            st.listeners
                .iter()
                .filter(|c| component_package(c) == pkg)
                .cloned()
                .collect()
        };
        if comps.is_empty() {
            plan.notes.push(format!(
                "{pkg} doesn't ask for notification access, skipped"
            ));
            continue;
        }
        let allow = |c: &String| Action::AllowListener {
            component: c.clone(),
        };
        let deny = |c: &String| Action::DisallowListener {
            component: c.clone(),
        };
        let (actions, undo) = if want {
            (
                comps.iter().map(allow).collect(),
                comps.iter().map(deny).collect(),
            )
        } else {
            (
                comps.iter().map(deny).collect(),
                comps.iter().map(allow).collect(),
            )
        };
        plan.changes.push(Change {
            kind: Kind::Notifications,
            subject,
            from: label(!want).into(),
            to: label(want).into(),
            actions,
            undo,
            warning: None,
        });
    }

    for (pkg, &want) in &desired.dnd_access {
        let subject = format!("{pkg} Do Not Disturb access");
        let new = will_install.contains(pkg);
        if !new && !will_exist.contains(pkg) {
            plan.notes.push(format!(
                "Do Not Disturb access for {pkg}: not installed, skipped"
            ));
            continue;
        }
        let cur = !new && st.dnd_access.contains(pkg);
        if cur == want {
            continue;
        }
        let (on, off) = (
            Action::AllowDndAccess {
                package: pkg.clone(),
            },
            Action::DisallowDndAccess {
                package: pkg.clone(),
            },
        );
        let (act, undo) = if want { (on, off) } else { (off, on) };
        plan.changes.push(simple(
            Kind::Notifications,
            subject,
            if new { "(new install)" } else { label(cur) },
            label(want),
            act,
            if new { vec![] } else { vec![undo] },
        ));
    }
    Ok(())
}

fn perm_change(pkg: &str, perm: &str, from: &str, granted: bool) -> Change {
    let (p, n) = (pkg.to_string(), perm.to_string());
    let (act, undo) = if granted {
        (
            Action::Grant {
                package: p.clone(),
                permission: n.clone(),
            },
            Action::Revoke {
                package: p,
                permission: n,
            },
        )
    } else {
        (
            Action::Revoke {
                package: p.clone(),
                permission: n.clone(),
            },
            Action::Grant {
                package: p,
                permission: n,
            },
        )
    };
    Change {
        kind: Kind::Permission,
        subject: format!(
            "{pkg} {}",
            perm.strip_prefix("android.permission.").unwrap_or(perm)
        ),
        from: from.into(),
        to: if granted { "granted" } else { "denied" }.into(),
        actions: vec![act],
        undo: if from == "(new install)" {
            vec![]
        } else {
            vec![undo]
        },
        warning: None,
    }
}
