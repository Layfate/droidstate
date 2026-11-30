//! `droidstate capture`: write a profile that describes a device as it is.
//! Applying the result to the same device is a no-op by construction.

use crate::android::{
    DeviceInfo, InputMethods, Namespace, Notifications, PackageInventory, PowerWhitelist,
    QS_TILES_SETTING, Target, component_package, night_mode_label, parse_tiles, role_alias,
    short_component,
};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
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
    /// Leave out the [device] guard so the profile applies to other phones.
    pub portable: bool,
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

/// Everything `capture` and `compare` read from a device.
#[derive(Debug, Clone)]
pub struct Captured {
    pub info: DeviceInfo,
    pub inv: PackageInventory,
    /// Every setting in every namespace.
    pub settings: BTreeMap<Namespace, BTreeMap<String, String>>,
    /// (alias, holder) for the roles capture records.
    pub roles: Vec<(String, String)>,
    /// `cmd uimode night`'s word, when a profile can ask for it.
    pub night_mode: Option<String>,
    pub power: Option<PowerWhitelist>,
    pub ime: Option<InputMethods>,
    pub notifications: Option<Notifications>,
    /// `device_config` server sync mode (Android 12+).
    pub device_config_sync: Option<String>,
}

impl Captured {
    /// The keyboard as a profile would name it: the package, or
    /// `package/.Service` when the app has more than one input method.
    pub fn keyboard(&self) -> Option<String> {
        let ime = self.ime.as_ref()?;
        let d = ime.default.as_ref()?;
        let pkg = component_package(d);
        Some(if ime.of_package(pkg).len() > 1 {
            short_component(d)
        } else {
            pkg.to_string()
        })
    }

    /// Installed apps with notification access.
    pub fn notification_access(&self) -> Vec<String> {
        let Some(n) = &self.notifications else {
            return Vec::new();
        };
        n.listeners
            .iter()
            .map(|c| component_package(c).to_string())
            .filter(|p| self.inv.installed.contains(p))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Installed apps with Do Not Disturb access.
    pub fn dnd_access(&self) -> Vec<String> {
        let Some(n) = &self.notifications else {
            return Vec::new();
        };
        n.dnd_access
            .iter()
            .filter(|p| self.inv.installed.contains(*p))
            .cloned()
            .collect()
    }

    /// Battery exemptions the user made (the system's can't be changed).
    pub fn unrestricted(&self) -> Vec<String> {
        let Some(w) = &self.power else {
            return Vec::new();
        };
        w.user
            .iter()
            .filter(|p| self.inv.installed.contains(*p))
            .cloned()
            .collect()
    }

    /// The Quick Settings tiles, when SystemUI has written them down.
    pub fn qs_tiles(&self) -> Option<Vec<String>> {
        let v = self
            .settings
            .get(&Namespace::Secure)?
            .get(QS_TILES_SETTING)?;
        Some(parse_tiles(v)).filter(|t| !t.is_empty())
    }

    /// System packages removed for the user.
    pub fn removed(&self) -> Vec<&String> {
        self.inv
            .system
            .iter()
            .filter(|p| !self.inv.installed.contains(*p))
            .collect()
    }

    pub fn disabled(&self) -> Vec<&String> {
        self.inv
            .disabled
            .iter()
            .filter(|p| self.inv.installed.contains(*p))
            .collect()
    }
}

/// Read a device. Optional kinds of state that this Android can't report
/// are left out rather than failing the whole capture.
pub fn read(target: &dyn Target) -> Result<Captured> {
    let info = target.info()?;
    let inv = target.packages()?;
    let settings = target.settings_many(&Namespace::ALL)?;
    let role_ids: Vec<String> = CAPTURED_ROLES.iter().map(|r| r.to_string()).collect();
    let roles = role_ids
        .iter()
        .zip(target.role_holders_many(&role_ids))
        .filter_map(|(role, h)| Some((role_alias(role).to_string(), h.ok()?.first()?.clone())))
        .collect();
    // Older Androids have modes a profile can't ask for (e.g. "custom").
    let night_mode = target.night_mode().ok().filter(|m| {
        crate::config::dark_mode_value(&toml::Value::String(night_mode_label(m).into())).is_ok()
    });
    Ok(Captured {
        inv,
        settings,
        roles,
        night_mode,
        power: target.power_whitelist().ok(),
        ime: target.input_methods().ok(),
        notifications: target.notifications().ok(),
        device_config_sync: if info.sdk >= 31 {
            target.device_config_sync().ok()
        } else {
            None
        },
        info,
    })
}

pub fn capture(target: &dyn Target, opts: &Options) -> Result<String> {
    Ok(render(&read(target)?, opts))
}

/// Write a captured device as a profile.
pub fn render(c: &Captured, opts: &Options) -> String {
    let (info, inv) = (&c.info, &c.inv);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Captured by droidstate {} from {} ({}).",
        env!("CARGO_PKG_VERSION"),
        info.label(),
        info.serial
    );
    if opts.portable {
        let _ = writeln!(
            out,
            "# Portable: no [device] guard, so it applies to other phones too. Things a\n\
             # phone doesn't have (another brand's apps, say) are skipped with a note.\n"
        );
    } else {
        let _ = writeln!(
            out,
            "# Review it, delete what you don't care about, then commit it.\n\
             # `droidstate plan` on this device should report no changes.\n"
        );
        let _ = writeln!(out, "[device]");
        let _ = writeln!(out, "manufacturer = {}", toml_str(&info.manufacturer));
        let _ = writeln!(out, "model = [{}]", toml_str(&info.model));
        let _ = writeln!(out);
    }

    let (removed, disabled) = (c.removed(), c.disabled());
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
        let Some(current) = c.settings.get(&ns) else {
            continue;
        };
        let chosen: BTreeMap<&String, &String> = current
            .iter()
            .filter(|(k, _)| opts.all_settings || is_curated(ns, k))
            // Written as [quick_settings] instead.
            .filter(|(k, _)| !(ns == Namespace::Secure && *k == QS_TILES_SETTING))
            .collect();
        if chosen.is_empty() {
            continue;
        }
        let _ = writeln!(out, "[settings.{ns}]");
        for (k, v) in chosen {
            let _ = writeln!(out, "{} = {}", key(k), toml_str(v));
        }
        let _ = writeln!(out);
    }

    if !c.roles.is_empty() {
        let _ = writeln!(out, "[roles]");
        for (alias, pkg) in &c.roles {
            let _ = writeln!(out, "{} = {}", key(alias), toml_str(pkg));
        }
        let _ = writeln!(out);
    }

    if let Some(mode) = &c.night_mode {
        let _ = writeln!(out, "[display]");
        let _ = writeln!(out, "dark_mode = {}", toml_str(night_mode_label(mode)));
        let _ = writeln!(out);
    }

    let unrestricted = c.unrestricted();
    if !unrestricted.is_empty() {
        let _ = writeln!(out, "[battery]");
        list(
            &mut out,
            "unrestricted",
            &unrestricted.iter().collect::<Vec<_>>(),
        );
        let _ = writeln!(out);
    }

    if let Some(k) = c.keyboard() {
        let _ = writeln!(out, "[input]");
        let _ = writeln!(out, "keyboard = {}", toml_str(&k));
        let _ = writeln!(out);
    }

    if let Some(n) = &c.notifications {
        let _ = writeln!(out, "[notifications]");
        let _ = writeln!(out, "do_not_disturb = {}", toml_str(&n.dnd));
        list(
            &mut out,
            "access",
            &c.notification_access().iter().collect::<Vec<_>>(),
        );
        list(
            &mut out,
            "dnd_access",
            &c.dnd_access().iter().collect::<Vec<_>>(),
        );
        let _ = writeln!(out);
    }

    // Only a non-default mode: flags themselves are mostly server-pushed
    // and not something to pin down by capturing them.
    if let Some(mode) = c.device_config_sync.as_deref().filter(|m| *m != "none") {
        let _ = writeln!(out, "[device_config]");
        let _ = writeln!(out, "sync = {}", toml_str(sync_word(mode)));
        let _ = writeln!(out);
    }

    if let Some(tiles) = c.qs_tiles() {
        if opts.portable {
            let _ = writeln!(
                out,
                "# [quick_settings] left out: tile names differ between phone makers.\n"
            );
        } else {
            let _ = writeln!(out, "[quick_settings]");
            list(&mut out, "tiles", &tiles.iter().collect::<Vec<_>>());
            let _ = writeln!(out);
        }
    }
    out.trim_end().to_string() + "\n"
}

/// How a profile spells a `device_config` sync mode.
pub fn sync_word(mode: &str) -> &str {
    match mode {
        "persistent" => "disabled",
        "none" => "enabled",
        other => other,
    }
}

pub fn is_curated(ns: Namespace, key: &str) -> bool {
    CURATED.iter().any(|(n, c)| *n == ns && *c == key)
}
