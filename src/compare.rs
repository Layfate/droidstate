//! `droidstate compare`: what differs between two devices, two profiles, or
//! a device and a profile.
//!
//! Each side is turned into rows of (kind, subject) -> value. A device
//! describes what `capture` records, and can answer for anything else the
//! other side mentions by reading it; a profile only describes what it says.

use crate::android::{
    Namespace, PackageInventory, PkgState, QS_TILES_SETTING, Target, component_matches,
    night_mode_label, normalize_permission, normalize_role, role_alias, same_device_config,
    short_component, sync_label, tile_package,
};
use crate::capture::{self, Captured, is_curated};
use crate::config::{Desired, SettingWant, WantPkg, same_setting};
use crate::plan::Kind;
use crate::render::{BOLD, CYAN, DIM, GREEN, YELLOW, paint};
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

type Key = (Kind, String);

/// One side of a comparison.
pub struct Side<'a> {
    pub label: String,
    what: What<'a>,
}

enum What<'a> {
    Device {
        cap: Box<Captured>,
        target: &'a dyn Target,
    },
    Profile(Box<Desired>),
}

impl<'a> Side<'a> {
    pub fn device(target: &'a dyn Target) -> Result<Self> {
        let cap = capture::read(target)?;
        Ok(Self {
            label: format!("{}  {}", cap.info.label(), cap.info.serial),
            what: What::Device {
                cap: Box::new(cap),
                target,
            },
        })
    }

    pub fn profile(desired: Desired, label: String) -> Self {
        Self {
            label,
            what: What::Profile(Box::new(desired)),
        }
    }

    pub fn is_device(&self) -> bool {
        matches!(self.what, What::Device { .. })
    }

    fn inventory(&self) -> Option<&PackageInventory> {
        match &self.what {
            What::Device { cap, .. } => Some(&cap.inv),
            What::Profile(_) => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub kind: Kind,
    pub subject: String,
    pub a: Option<String>,
    pub b: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Comparison {
    pub a: String,
    pub b: String,
    /// Things both sides describe, with different values.
    pub differ: Vec<Row>,
    /// Things only A describes.
    pub only_a: Vec<Row>,
    pub only_b: Vec<Row>,
    /// When one side is a device and the other a profile, what only the
    /// device describes is everything the profile leaves alone: listed on
    /// request, but not a difference.
    pub only_a_counts: bool,
    pub only_b_counts: bool,
}

impl Comparison {
    pub fn is_same(&self) -> bool {
        self.differ.is_empty()
            && (self.only_a.is_empty() || !self.only_a_counts)
            && (self.only_b.is_empty() || !self.only_b_counts)
    }
}

fn want_word(w: WantPkg) -> &'static str {
    match w {
        WantPkg::Remove => "removed",
        WantPkg::Disable => "disabled",
        WantPkg::Enable => "enabled",
    }
}

fn allowed(b: bool) -> String {
    if b { "allowed" } else { "not allowed" }.to_string()
}

fn short_permission(p: &str) -> &str {
    p.strip_prefix("android.permission.").unwrap_or(p)
}

const ACCESS: &str = " notification access";
const DND_ACCESS: &str = " Do Not Disturb access";
const SYNC: &str = "server sync";
const TILES: &str = "tiles";

/// What a side says about itself. `other` is the other side's package
/// inventory, used to expand a profile's globs into the packages they hit.
fn described(
    side: &Side,
    other: Option<&PackageInventory>,
    all_settings: bool,
) -> BTreeMap<Key, String> {
    let mut m = BTreeMap::new();
    let mut put = |k: Kind, s: String, v: String| {
        m.insert((k, s), v);
    };
    match &side.what {
        What::Device { cap: c, .. } => {
            for p in c.removed() {
                put(Kind::Package, p.clone(), "removed".into());
            }
            for p in c.disabled() {
                put(Kind::Package, p.clone(), "disabled".into());
            }
            for p in &c.inv.third_party {
                put(Kind::Install, p.clone(), "installed".into());
            }
            for (ns, map) in &c.settings {
                for (k, v) in map {
                    let tiles = *ns == Namespace::Secure && k == QS_TILES_SETTING;
                    if (all_settings || is_curated(*ns, k)) && !tiles {
                        put(Kind::Setting, format!("{ns}/{k}"), v.clone());
                    }
                }
            }
            for (alias, pkg) in &c.roles {
                put(Kind::Role, alias.clone(), pkg.clone());
            }
            if let Some(mode) = &c.night_mode {
                put(
                    Kind::Display,
                    "dark mode".into(),
                    night_mode_label(mode).into(),
                );
            }
            for p in c.unrestricted() {
                put(Kind::Battery, p, "unrestricted".into());
            }
            if let Some(k) = c.keyboard() {
                put(Kind::Keyboard, "keyboard".into(), k);
            }
            if let Some(n) = &c.notifications {
                put(Kind::Notifications, "do not disturb".into(), n.dnd.clone());
            }
            for p in c.notification_access() {
                put(Kind::Notifications, format!("{p}{ACCESS}"), allowed(true));
            }
            for p in c.dnd_access() {
                put(
                    Kind::Notifications,
                    format!("{p}{DND_ACCESS}"),
                    allowed(true),
                );
            }
            if let Some(m) = &c.device_config_sync {
                put(Kind::DeviceConfig, SYNC.into(), sync_label(m).into());
            }
            if let Some(t) = c.qs_tiles() {
                put(Kind::QuickSettings, TILES.into(), t.join(", "));
            }
        }
        What::Profile(d) => {
            match other {
                // Against a device: the packages the rules actually hit.
                Some(inv) => {
                    for pkg in &inv.known {
                        if d.install.contains_key(pkg) {
                            continue;
                        }
                        if let Some(r) = d.rule_for(pkg) {
                            put(Kind::Package, pkg.clone(), want_word(r.want).into());
                        }
                    }
                }
                None => {
                    for r in &d.package_rules {
                        put(Kind::Package, r.pattern.clone(), want_word(r.want).into());
                    }
                }
            }
            for pkg in d.install.keys() {
                put(Kind::Install, pkg.clone(), "installed".into());
            }
            for ((ns, k), w) in &d.settings {
                let v = match w {
                    SettingWant::Put(v) => v.clone(),
                    SettingWant::Unset => "(unset)".into(),
                };
                put(Kind::Setting, format!("{ns}/{k}"), v);
            }
            for ((pkg, perm), g) in &d.permissions {
                put(
                    Kind::Permission,
                    format!("{pkg} {}", short_permission(perm)),
                    if *g { "granted" } else { "denied" }.into(),
                );
            }
            for ((pkg, op), mode) in &d.appops {
                put(Kind::Appop, format!("{pkg} {op}"), mode.clone());
            }
            for (role, pkg) in &d.roles {
                put(Kind::Role, role_alias(role).into(), pkg.clone());
            }
            if let Some(dm) = &d.dark_mode {
                put(
                    Kind::Display,
                    "dark mode".into(),
                    night_mode_label(dm).into(),
                );
            }
            for (pkg, u) in &d.battery {
                put(
                    Kind::Battery,
                    pkg.clone(),
                    if *u { "unrestricted" } else { "optimized" }.into(),
                );
            }
            if let Some(k) = &d.keyboard {
                put(Kind::Keyboard, "keyboard".into(), short_component(k));
            }
            if let Some(dnd) = &d.dnd {
                put(Kind::Notifications, "do not disturb".into(), dnd.clone());
            }
            for (pkg, a) in &d.notification_access {
                put(Kind::Notifications, format!("{pkg}{ACCESS}"), allowed(*a));
            }
            for (pkg, a) in &d.dnd_access {
                put(
                    Kind::Notifications,
                    format!("{pkg}{DND_ACCESS}"),
                    allowed(*a),
                );
            }
            if let Some(m) = &d.device_config_sync {
                put(Kind::DeviceConfig, SYNC.into(), sync_label(m).into());
            }
            for ((ns, key), w) in &d.device_config {
                let v = match w {
                    SettingWant::Put(v) => v.clone(),
                    SettingWant::Unset => "(unset)".into(),
                };
                put(Kind::DeviceConfig, format!("{ns}/{key}"), v);
            }
            if let Some(t) = &d.qs_tiles {
                // Like `plan`: against a device, tiles of apps it doesn't
                // have are left out.
                let shown: Vec<&str> = t
                    .iter()
                    .filter(|t| {
                        other.is_none_or(|inv| {
                            tile_package(t).is_none_or(|p| inv.installed.contains(p))
                        })
                    })
                    .map(String::as_str)
                    .collect();
                put(Kind::QuickSettings, TILES.into(), shown.join(", "));
            }
        }
    }
    m
}

/// Ask a device about something the other side mentions.
fn lookup(cap: &Captured, target: &dyn Target, kind: Kind, subject: &str) -> Result<String> {
    let inv = &cap.inv;
    let installed = |p: &str| inv.installed.contains(p);
    const NOT_INSTALLED: &str = "not installed";
    Ok(match kind {
        Kind::Package => match inv.state(subject) {
            PkgState::Absent => "not on device".into(),
            s => s.to_string(),
        },
        Kind::Install => match inv.state(subject) {
            PkgState::Enabled | PkgState::Disabled => "installed".into(),
            PkgState::Removed => "removed".into(),
            PkgState::Absent => NOT_INSTALLED.into(),
        },
        Kind::Setting => {
            let (ns, key) = subject.split_once('/').unwrap_or(("", subject));
            Namespace::ALL
                .iter()
                .find(|n| n.as_str() == ns)
                .and_then(|n| cap.settings.get(n)?.get(key).cloned())
                .unwrap_or_else(|| "(unset)".into())
        }
        Kind::Permission => {
            let (pkg, perm) = subject.split_once(' ').unwrap_or((subject, ""));
            let perm = normalize_permission(perm);
            match target.permissions(pkg)? {
                None => NOT_INSTALLED.into(),
                Some(p) if !p.requested.contains(&perm) => "not requested".into(),
                Some(p) if p.is_granted(&perm) => "granted".into(),
                Some(_) => "denied".into(),
            }
        }
        Kind::Appop => {
            let (pkg, op) = subject.split_once(' ').unwrap_or((subject, ""));
            if installed(pkg) {
                target.appop(pkg, op)?
            } else {
                NOT_INSTALLED.into()
            }
        }
        Kind::Role => target
            .role_holders(&normalize_role(subject))?
            .first()
            .cloned()
            .unwrap_or_else(|| "(none)".into()),
        Kind::Display => cap
            .night_mode
            .as_deref()
            .map_or("unknown", night_mode_label)
            .into(),
        Kind::Battery => {
            if cap.power.as_ref().is_some_and(|w| w.contains(subject)) {
                "unrestricted".into()
            } else if installed(subject) {
                "optimized".into()
            } else {
                NOT_INSTALLED.into()
            }
        }
        Kind::Keyboard => cap.keyboard().unwrap_or_else(|| "(none)".into()),
        Kind::Notifications => {
            let n = cap.notifications.as_ref();
            if subject == "do not disturb" {
                n.map_or("unknown".into(), |n| n.dnd.clone())
            } else if let Some(pkg) = subject.strip_suffix(ACCESS) {
                if !installed(pkg) {
                    NOT_INSTALLED.into()
                } else {
                    allowed(n.is_some_and(|n| n.has_listener(pkg)))
                }
            } else if let Some(pkg) = subject.strip_suffix(DND_ACCESS) {
                if !installed(pkg) {
                    NOT_INSTALLED.into()
                } else {
                    allowed(n.is_some_and(|n| n.dnd_access.contains(pkg)))
                }
            } else {
                "unknown".into()
            }
        }
        Kind::DeviceConfig if subject == SYNC => cap
            .device_config_sync
            .as_deref()
            .map_or("unknown", sync_label)
            .into(),
        Kind::DeviceConfig => {
            let (ns, key) = subject.split_once('/').unwrap_or((subject, ""));
            // Android 9 and older have no device_config at all.
            match target.device_config(ns) {
                Ok(mut flags) => flags.remove(key).unwrap_or_else(|| "(unset)".into()),
                Err(_) => "unknown".into(),
            }
        }
        Kind::QuickSettings => cap
            .qs_tiles()
            .map_or_else(|| "(default)".into(), |t| t.join(", ")),
    })
}

fn same(kind: Kind, a: &str, b: &str) -> bool {
    match kind {
        Kind::Setting => same_setting(a, b),
        Kind::DeviceConfig => same_device_config(a, b),
        // A bare package and one of its input methods name the same keyboard.
        Kind::Keyboard => component_matches(a, b) || component_matches(b, a),
        _ => a == b,
    }
}

/// Per-app rows where one side doesn't even have the app: the install row
/// already says so.
fn redundant(kind: Kind, a: &str, b: &str) -> bool {
    matches!(
        kind,
        Kind::Permission | Kind::Appop | Kind::Battery | Kind::Notifications
    ) && (a == "not installed" || b == "not installed")
}

pub fn compare(a: &Side, b: &Side, all_settings: bool) -> Result<Comparison> {
    let da = described(a, b.inventory(), all_settings);
    let db = described(b, a.inventory(), all_settings);
    let keys: BTreeSet<&Key> = da.keys().chain(db.keys()).collect();
    let value = |side: &Side, d: &BTreeMap<Key, String>, key: &Key| -> Result<Option<String>> {
        if let Some(v) = d.get(key) {
            return Ok(Some(v.clone()));
        }
        match &side.what {
            What::Device { cap, target } => lookup(cap, *target, key.0, &key.1).map(Some),
            What::Profile(_) => Ok(None),
        }
    };
    let mut out = Comparison {
        a: a.label.clone(),
        b: b.label.clone(),
        differ: Vec::new(),
        only_a: Vec::new(),
        only_b: Vec::new(),
        only_a_counts: !(a.is_device() && !b.is_device()),
        only_b_counts: !(b.is_device() && !a.is_device()),
    };
    for key in keys {
        let (va, vb) = (value(a, &da, key)?, value(b, &db, key)?);
        let row = |a, b| Row {
            kind: key.0,
            subject: key.1.clone(),
            a,
            b,
        };
        match (&va, &vb) {
            (Some(x), Some(y)) if same(key.0, x, y) || redundant(key.0, x, y) => {}
            (Some(_), Some(_)) => out.differ.push(row(va, vb)),
            (Some(_), None) => out.only_a.push(row(va, None)),
            (None, Some(_)) => out.only_b.push(row(None, vb)),
            (None, None) => {}
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ output

pub fn text(c: &Comparison, show_all: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} {}", paint(CYAN.bold(), "A"), c.a);
    let _ = writeln!(out, "{} {}", paint(YELLOW.bold(), "B"), c.b);

    let all_rows = c.differ.iter().chain(&c.only_a).chain(&c.only_b);
    let width = all_rows
        .clone()
        .map(|r| r.subject.len())
        .max()
        .unwrap_or(0)
        .min(52);
    let a_width = all_rows
        .filter_map(|r| r.a.as_ref().map(String::len))
        .max()
        .unwrap_or(0)
        .min(40);
    let section = |out: &mut String, title: &str, rows: &[Row]| {
        if rows.is_empty() {
            return;
        }
        let _ = writeln!(out, "\n{}", paint(BOLD, title));
        let mut last = None;
        for r in rows {
            if last != Some(r.kind) {
                let _ = writeln!(out, "  {}", paint(DIM, r.kind.heading()));
                last = Some(r.kind);
            }
            let a = r.a.as_deref().unwrap_or("");
            let b = r.b.as_deref().unwrap_or("");
            let _ = writeln!(
                out,
                "    {:<width$}  {}  {}",
                r.subject,
                paint(CYAN, &format!("{a:<a_width$}")),
                paint(YELLOW, b)
            );
        }
    };
    section(&mut out, "different", &c.differ);
    for (rows, counts, name, other) in [
        (&c.only_a, c.only_a_counts, "A", "B"),
        (&c.only_b, c.only_b_counts, "B", "A"),
    ] {
        if rows.is_empty() {
            continue;
        }
        if counts || show_all {
            section(&mut out, &format!("only in {name}"), rows);
        } else {
            let _ = writeln!(
                out,
                "\n{}",
                paint(
                    DIM,
                    &format!(
                        "{} more thing(s) on {name} that {other} doesn't mention (--all lists them)",
                        rows.len()
                    )
                )
            );
        }
    }
    let _ = writeln!(out);
    if c.is_same() {
        let _ = writeln!(out, "{}", paint(GREEN, "Same: no differences."));
    } else {
        let mut counts: Vec<(Kind, usize)> = Vec::new();
        let counted = c
            .differ
            .iter()
            .chain(c.only_a.iter().filter(|_| c.only_a_counts))
            .chain(c.only_b.iter().filter(|_| c.only_b_counts));
        for r in counted {
            match counts.iter_mut().find(|(k, _)| *k == r.kind) {
                Some((_, n)) => *n += 1,
                None => counts.push((r.kind, 1)),
            }
        }
        counts.sort();
        let n: usize = counts.iter().map(|(_, n)| n).sum();
        let parts: Vec<String> = counts.iter().map(|(k, n)| k.count(*n)).collect();
        let _ = writeln!(
            out,
            "{} {n} difference{} ({})",
            paint(BOLD, "Compared:"),
            if n == 1 { "" } else { "s" },
            parts.join(", ")
        );
    }
    out
}
