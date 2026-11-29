//! `droidstate capture`: write a profile that describes a device as it is.
//! Applying the result to the same device is a no-op by construction.

use crate::android::{Namespace, Target, night_mode_label, role_alias};
use anyhow::Result;
use std::collections::BTreeMap;
use std::fmt::Write;

/// Settings people commonly care about. `--all-settings` dumps everything.
pub const CURATED: &[(Namespace, &str)] = &[
    (Namespace::Global, "window_animation_scale"),
    (Namespace::Global, "transition_animation_scale"),
    (Namespace::Global, "animator_duration_scale"),
    (Namespace::Global, "private_dns_mode"),
    (Namespace::Global, "private_dns_specifier"),
    (Namespace::Global, "stay_on_while_plugged_in"),
    (Namespace::Global, "mobile_data_always_on"),
    (Namespace::Global, "ble_scan_always_enabled"),
    (Namespace::Global, "auto_time"),
    (Namespace::Global, "auto_time_zone"),
    (Namespace::Secure, "long_press_timeout"),
    (Namespace::Secure, "show_ime_with_hard_keyboard"),
    (Namespace::Secure, "lock_screen_show_notifications"),
    (Namespace::Secure, "lock_screen_allow_private_notifications"),
    (Namespace::System, "screen_off_timeout"),
    (Namespace::System, "font_scale"),
    (Namespace::System, "screen_brightness_mode"),
    (Namespace::System, "accelerometer_rotation"),
    (Namespace::System, "haptic_feedback_enabled"),
    (Namespace::System, "sound_effects_enabled"),
    (Namespace::System, "time_12_24"),
];

const CAPTURED_ROLES: &[&str] = &[
    "android.app.role.BROWSER",
    "android.app.role.DIALER",
    "android.app.role.SMS",
    "android.app.role.HOME",
    "android.app.role.ASSISTANT",
];

pub struct Options<'a> {
    pub all_settings: bool,
    /// Ask whether a package is on F-Droid (network); `None` skips the check.
    pub on_fdroid: Option<&'a dyn Fn(&str) -> bool>,
}

fn toml_str(s: &str) -> String {
    // A TOML basic string; serde-quality escaping without pulling in a writer.
    toml::Value::String(s.to_string()).to_string()
}

fn key(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        s.to_string()
    } else {
        toml_str(s)
    }
}

fn list(out: &mut String, name: &str, items: &[&String]) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(out, "{name} = [");
    for i in items {
        let _ = writeln!(out, "  {},", toml_str(i));
    }
    let _ = writeln!(out, "]");
}

pub fn capture(target: &dyn Target, opts: &Options) -> Result<String> {
    let info = target.info()?;
    let inv = target.packages()?;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Captured by droidstate {} from {} ({}).\n\
         # Review it, delete what you don't care about, then commit it.\n\
         # `droidstate plan` on this device should report no changes.\n",
        env!("CARGO_PKG_VERSION"),
        info.label(),
        info.serial
    );
    let _ = writeln!(out, "[device]");
    let _ = writeln!(out, "manufacturer = {}", toml_str(&info.manufacturer));
    let _ = writeln!(out, "model = [{}]", toml_str(&info.model));
    let _ = writeln!(out);

    let removed: Vec<&String> = inv
        .system
        .iter()
        .filter(|p| !inv.installed.contains(*p))
        .collect();
    let disabled: Vec<&String> = inv
        .disabled
        .iter()
        .filter(|p| inv.installed.contains(*p))
        .collect();
    if !removed.is_empty() || !disabled.is_empty() {
        let _ = writeln!(out, "[packages]");
        list(&mut out, "remove", &removed);
        list(&mut out, "disable", &disabled);
        let _ = writeln!(out);
    }

    if !inv.third_party.is_empty() {
        let _ = writeln!(
            out,
            "# Apps you installed. \"manual\" means droidstate checks they are present but\n\
             # won't fetch them; change to \"fdroid\", {{ apk = \"...\" }} or {{ url = \"...\", sha256 = \"...\" }}."
        );
        let _ = writeln!(out, "[install]");
        for pkg in &inv.third_party {
            let src = match opts.on_fdroid {
                Some(f) if f(pkg) => "\"fdroid\"",
                _ => "\"manual\"",
            };
            let _ = writeln!(out, "{} = {src}", toml_str(pkg));
        }
        let _ = writeln!(out);
    }

    for ns in Namespace::ALL {
        let current = target.settings(ns)?;
        let chosen: BTreeMap<&String, &String> = if opts.all_settings {
            current.iter().collect()
        } else {
            current
                .iter()
                .filter(|(k, _)| CURATED.iter().any(|(n, c)| *n == ns && c == k))
                .collect()
        };
        if chosen.is_empty() {
            continue;
        }
        let _ = writeln!(out, "[settings.{ns}]");
        for (k, v) in chosen {
            let _ = writeln!(out, "{} = {}", key(k), toml_str(v));
        }
        let _ = writeln!(out);
    }

    let mut roles = Vec::new();
    for role in CAPTURED_ROLES {
        if let Ok(h) = target.role_holders(role)
            && let Some(first) = h.first()
        {
            roles.push((role_alias(role), first.clone()));
        }
    }
    if !roles.is_empty() {
        let _ = writeln!(out, "[roles]");
        for (alias, pkg) in roles {
            let _ = writeln!(out, "{} = {}", key(alias), toml_str(&pkg));
        }
        let _ = writeln!(out);
    }

    // Older Androids have modes a profile can't ask for (e.g. "custom").
    if let Ok(mode) = target.night_mode()
        && crate::config::dark_mode_value(&toml::Value::String(night_mode_label(&mode).into()))
            .is_ok()
    {
        let _ = writeln!(out, "[display]");
        let _ = writeln!(out, "dark_mode = {}", toml_str(night_mode_label(&mode)));
        let _ = writeln!(out);
    }

    // Only the user's exemptions: the system's can't be changed anyway.
    if let Ok(w) = target.power_whitelist() {
        let user: Vec<&String> = w
            .user
            .iter()
            .filter(|p| inv.installed.contains(*p))
            .collect();
        if !user.is_empty() {
            let _ = writeln!(out, "[battery]");
            list(&mut out, "unrestricted", &user);
            let _ = writeln!(out);
        }
    }
    Ok(out.trim_end().to_string()
        + "
")
}
