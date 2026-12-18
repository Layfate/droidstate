//! An in-memory Android that follows the same rules as the real commands
//! (verified against an API 35 emulator), for end-to-end tests of
//! plan → apply → drift → undo without hardware.

use crate::android::{
    Action, DeviceInfo, InputMethods, Namespace, Notifications, PackageInventory, PkgPermissions,
    PowerWhitelist, Source, Target, component_package,
};
use crate::fetch::{Installed, Installer};
use anyhow::{Result, bail};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct State {
    pub system: BTreeSet<String>,
    pub user_apps: BTreeSet<String>,
    pub removed: BTreeSet<String>,
    pub disabled: BTreeSet<String>,
    pub settings: BTreeMap<Namespace, BTreeMap<String, String>>,
    pub perms: BTreeMap<String, PkgPermissions>,
    pub appops: BTreeMap<(String, String), String>,
    pub roles: BTreeMap<String, Vec<String>>,
    pub night_mode: String,
    pub power: PowerWhitelist,
    pub ime_default: Option<String>,
    pub ime_enabled: BTreeSet<String>,
    /// Input methods each app ships, installed or not.
    pub ime_services: Vec<String>,
    pub dnd: String,
    pub listeners: BTreeSet<String>,
    /// Notification listeners each app ships, installed or not.
    pub listener_services: Vec<String>,
    pub dnd_access: BTreeSet<String>,
    pub device_config: BTreeMap<String, BTreeMap<String, String>>,
    pub dc_sync: String,
    /// Stock tiles SystemUI knows; others are dropped from a layout.
    pub stock_tiles: BTreeSet<String>,
}

impl State {
    fn installed(&self, p: &str) -> bool {
        (self.system.contains(p) || self.user_apps.contains(p)) && !self.removed.contains(p)
    }
}

pub struct FakeDevice {
    pub info: DeviceInfo,
    pub state: RefCell<State>,
    pub log: RefCell<Vec<String>>,
    /// Any action whose description contains this string fails.
    pub fail_on: RefCell<Option<String>>,
}

impl FakeDevice {
    pub fn new() -> Self {
        let mut s = State::default();
        for p in [
            "android",
            "com.android.systemui",
            "com.android.settings",
            "com.android.shell",
            "com.android.chrome",
            "com.android.inputmethod.latin",
            "com.google.android.youtube",
            "com.google.android.apps.tachyon",
            "com.facebook.appmanager",
            "com.facebook.services",
            "com.samsung.android.bixby.agent",
            "com.samsung.android.bixby.wakeup",
        ] {
            s.system.insert(p.into());
        }
        s.user_apps.insert("org.example.notes".into());
        s.disabled.insert("com.google.android.apps.tachyon".into());
        s.settings.insert(
            Namespace::Global,
            [
                ("window_animation_scale", "1.0"),
                ("animator_duration_scale", "1.0"),
                ("private_dns_mode", "off"),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        );
        s.settings.insert(Namespace::Secure, BTreeMap::new());
        s.settings.insert(
            Namespace::System,
            [("screen_off_timeout", "60000")]
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        );
        let mut chrome = PkgPermissions::default();
        for (p, g) in [
            ("android.permission.CAMERA", false),
            ("android.permission.ACCESS_FINE_LOCATION", true),
        ] {
            chrome.requested.insert(p.into());
            chrome.granted.insert(p.into(), g);
        }
        s.perms.insert("com.android.chrome".into(), chrome);
        s.roles.insert(
            "android.app.role.BROWSER".into(),
            vec!["com.android.chrome".into()],
        );
        s.roles.insert("android.app.role.SMS".into(), vec![]);
        s.night_mode = "no".into();
        s.power.system.insert("com.android.shell".into());
        s.power.user.insert("org.example.notes".into());
        let latin = "com.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME";
        s.ime_default = Some(latin.into());
        s.ime_enabled.insert(latin.into());
        s.ime_services = vec![
            latin.into(),
            "org.example.notes/org.example.notes.DictationIME".into(),
            "org.example.notes/org.example.notes.HandwritingIME".into(),
            "org.fossify.keyboard/org.fossify.keyboard.Ime".into(),
        ];
        s.dnd = "off".into();
        s.listener_services = vec![
            "com.android.chrome/org.chromium.Listener".into(),
            "org.example.notes/org.example.notes.Listener".into(),
            "org.fossify.keyboard/org.fossify.keyboard.Listener".into(),
        ];
        s.listeners
            .insert("com.android.chrome/org.chromium.Listener".into());
        s.device_config.insert(
            "activity_manager".into(),
            [
                ("max_cached_processes", "32"),
                ("push_messaging_over_quota_behavior", "1"),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        );
        s.dc_sync = "none".into();
        s.stock_tiles = [
            "internet",
            "bt",
            "flashlight",
            "dnd",
            "alarm",
            "airplane",
            "rotation",
            "battery",
            "cast",
            "dark",
            "location",
            "hotspot",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        s.settings.get_mut(&Namespace::Secure).unwrap().insert(
            crate::android::QS_TILES_SETTING.into(),
            "internet,bt,flashlight,dnd,alarm,airplane,rotation,battery,\
             custom(com.android.chrome/org.chromium.QsTile)"
                .into(),
        );
        Self {
            info: DeviceInfo {
                serial: "fake-1".into(),
                hardware_serial: "FAKE0001".into(),
                manufacturer: "samsung".into(),
                model: "SM-TEST".into(),
                sdk: 35,
                release: "15".into(),
                abis: vec!["x86_64".into(), "arm64-v8a".into()],
                android_id: "f00dcafe12345678".into(),
            },
            state: RefCell::new(s),
            log: RefCell::new(Vec::new()),
            fail_on: RefCell::new(None),
        }
    }

    pub fn snapshot(&self) -> State {
        self.state.borrow().clone()
    }
}

impl Target for FakeDevice {
    fn info(&self) -> Result<DeviceInfo> {
        Ok(self.info.clone())
    }

    fn packages(&self) -> Result<PackageInventory> {
        let s = self.state.borrow();
        let known: BTreeSet<String> = s.system.union(&s.user_apps).cloned().collect();
        let installed: BTreeSet<String> = known.difference(&s.removed).cloned().collect();
        Ok(PackageInventory {
            disabled: s.disabled.intersection(&known).cloned().collect(),
            third_party: s.user_apps.clone(),
            system: s.system.clone(),
            known,
            installed,
        })
    }

    fn settings(&self, ns: Namespace) -> Result<BTreeMap<String, String>> {
        Ok(self
            .state
            .borrow()
            .settings
            .get(&ns)
            .cloned()
            .unwrap_or_default())
    }

    fn permissions(&self, pkg: &str) -> Result<Option<PkgPermissions>> {
        let s = self.state.borrow();
        if !s.system.contains(pkg) && !s.user_apps.contains(pkg) {
            return Ok(None);
        }
        Ok(Some(s.perms.get(pkg).cloned().unwrap_or_default()))
    }

    fn appop(&self, pkg: &str, op: &str) -> Result<String> {
        if op == "NOT_AN_OP" {
            bail!("Error: Unknown operation string: {op}");
        }
        Ok(self
            .state
            .borrow()
            .appops
            .get(&(pkg.to_string(), op.to_string()))
            .cloned()
            .unwrap_or_else(|| "default".into()))
    }

    fn role_holders(&self, role: &str) -> Result<Vec<String>> {
        Ok(self
            .state
            .borrow()
            .roles
            .get(role)
            .cloned()
            .unwrap_or_default())
    }

    fn night_mode(&self) -> Result<String> {
        Ok(self.state.borrow().night_mode.clone())
    }

    fn power_whitelist(&self) -> Result<PowerWhitelist> {
        Ok(self.state.borrow().power.clone())
    }

    fn input_methods(&self) -> Result<InputMethods> {
        let s = self.state.borrow();
        Ok(InputMethods {
            default: s.ime_default.clone(),
            enabled: s.ime_enabled.clone(),
            available: s
                .ime_services
                .iter()
                .filter(|c| s.installed(component_package(c)))
                .cloned()
                .collect(),
        })
    }

    fn notifications(&self) -> Result<Notifications> {
        let s = self.state.borrow();
        Ok(Notifications {
            dnd: s.dnd.clone(),
            listeners: s.listeners.clone(),
            listener_services: s
                .listener_services
                .iter()
                .filter(|c| s.installed(component_package(c)))
                .cloned()
                .collect(),
            dnd_access: s.dnd_access.clone(),
        })
    }

    fn device_config(&self, namespace: &str) -> Result<BTreeMap<String, String>> {
        Ok(self
            .state
            .borrow()
            .device_config
            .get(namespace)
            .cloned()
            .unwrap_or_default())
    }

    fn device_config_sync(&self) -> Result<String> {
        Ok(self.state.borrow().dc_sync.clone())
    }

    fn run(&self, action: &Action) -> Result<()> {
        let desc = action.describe();
        if let Some(f) = self.fail_on.borrow().as_deref()
            && desc.contains(f)
        {
            bail!("Failure [simulated]");
        }
        self.log.borrow_mut().push(desc);
        let mut s = self.state.borrow_mut();
        let installed = |s: &State, p: &str| {
            (s.system.contains(p) || s.user_apps.contains(p)) && !s.removed.contains(p)
        };
        match action {
            Action::RemoveForUser { package } => {
                if !installed(&s, package) {
                    bail!("Failure [not installed for 0]");
                }
                if s.user_apps.remove(package) {
                    s.disabled.remove(package);
                } else {
                    s.removed.insert(package.clone());
                }
            }
            Action::RestoreForUser { package } => {
                if !s.removed.remove(package) {
                    bail!("Failure [package not removed]");
                }
            }
            Action::Disable { package } => {
                if !installed(&s, package) {
                    bail!("java.lang.IllegalArgumentException: Unknown package: {package}");
                }
                s.disabled.insert(package.clone());
            }
            Action::Enable { package } => {
                if !installed(&s, package) {
                    bail!("java.lang.IllegalArgumentException: Unknown package: {package}");
                }
                s.disabled.remove(package);
            }
            Action::Uninstall { package } => {
                if !s.user_apps.remove(package) {
                    bail!("Failure [DELETE_FAILED_INTERNAL_ERROR]");
                }
                s.perms.remove(package);
                s.power.user.remove(package);
                // Android forgets everything granted to an uninstalled app.
                s.listeners.retain(|c| component_package(c) != package);
                s.dnd_access.remove(package);
                if let Some(t) = s
                    .settings
                    .get_mut(&Namespace::Secure)
                    .and_then(|m| m.get_mut(crate::android::QS_TILES_SETTING))
                {
                    let kept: Vec<String> = crate::android::parse_tiles(t)
                        .into_iter()
                        .filter(|t| crate::android::tile_package(t) != Some(package.as_str()))
                        .collect();
                    *t = kept.join(",");
                }
                s.ime_enabled.retain(|c| component_package(c) != package);
                if s.ime_default
                    .as_deref()
                    .is_some_and(|d| component_package(d) == package)
                {
                    s.ime_default = s.ime_enabled.iter().next().cloned();
                }
            }
            Action::PutSetting {
                namespace,
                key,
                value,
            } => {
                s.settings
                    .entry(*namespace)
                    .or_default()
                    .insert(key.clone(), value.clone());
            }
            Action::DeleteSetting { namespace, key } => {
                s.settings.entry(*namespace).or_default().remove(key);
            }
            Action::Grant {
                package,
                permission,
            }
            | Action::Revoke {
                package,
                permission,
            } => {
                let granted = matches!(action, Action::Grant { .. });
                let p = s.perms.entry(package.clone()).or_default();
                if !p.requested.contains(permission) {
                    bail!("java.lang.SecurityException: has not requested permission");
                }
                p.granted.insert(permission.clone(), granted);
            }
            Action::SetAppop { package, op, mode } => {
                s.appops.insert((package.clone(), op.clone()), mode.clone());
            }
            Action::AddRoleHolder { role, package } => {
                if !installed(&s, package) {
                    bail!("Error: see logcat for details.");
                }
                s.roles.insert(role.clone(), vec![package.clone()]);
            }
            Action::RemoveRoleHolder { role, package } => {
                s.roles
                    .entry(role.clone())
                    .or_default()
                    .retain(|p| p != package);
            }
            Action::SetNightMode { mode } => s.night_mode = mode.clone(),
            Action::BatteryUnrestrict { package } => {
                if !installed(&s, package) {
                    bail!("Unknown package: {package}");
                }
                s.power.user.insert(package.clone());
            }
            Action::BatteryOptimize { package } => {
                s.power.user.remove(package);
            }
            Action::SetKeyboard { ime } => {
                let known = s.ime_services.contains(ime) && s.installed(component_package(ime));
                if !known {
                    bail!("Unknown input method {ime} cannot be enabled for user #0");
                }
                s.ime_enabled.insert(ime.clone());
                s.ime_default = Some(ime.clone());
            }
            Action::DisableKeyboard { ime } => {
                s.ime_enabled.remove(ime);
            }
            Action::SetDnd { mode } => s.dnd = mode.clone(),
            // Like the real command, these accept anything.
            Action::AllowListener { component } => {
                s.listeners.insert(component.clone());
            }
            Action::DisallowListener { component } => {
                s.listeners.remove(component);
            }
            Action::AllowDndAccess { package } => {
                s.dnd_access.insert(package.clone());
            }
            Action::DisallowDndAccess { package } => {
                s.dnd_access.remove(package);
            }
            Action::PutDeviceConfig {
                namespace,
                key,
                value,
            } => {
                s.device_config
                    .entry(namespace.clone())
                    .or_default()
                    .insert(key.clone(), value.clone());
            }
            Action::DeleteDeviceConfig { namespace, key } => {
                let gone = s
                    .device_config
                    .get_mut(namespace)
                    .and_then(|m| m.remove(key));
                if gone.is_none() {
                    bail!("Failed to delete {key} from {namespace}");
                }
                s.device_config.retain(|_, m| !m.is_empty());
            }
            Action::SetDeviceConfigSync { mode } => {
                if !["none", "persistent", "until_reboot"].contains(&mode.as_str()) {
                    bail!("Invalid sync disabled mode: {mode}");
                }
                s.dc_sync = mode.clone();
            }
            // Like SystemUI (API 35): unknown tiles and tiles of missing
            // apps are dropped, and a layout under 6 tiles is ignored.
            Action::SetQsTiles { tiles } => {
                let kept: Vec<String> = tiles
                    .iter()
                    .filter(|t| match crate::android::tile_package(t) {
                        Some(p) => s.installed(p),
                        None => s.stock_tiles.contains(*t),
                    })
                    .cloned()
                    .collect();
                if kept.len() >= crate::android::MIN_QS_TILES {
                    s.settings
                        .entry(Namespace::Secure)
                        .or_default()
                        .insert(crate::android::QS_TILES_SETTING.into(), kept.join(","));
                }
            }
            Action::InstallApk { .. } => bail!("use install()"),
        }
        Ok(())
    }

    /// The fake "APK" is just the package name, plus requested permissions
    /// after a newline.
    fn features(&self) -> Result<BTreeSet<String>> {
        Ok(["android.hardware.camera", "android.hardware.wifi"]
            .into_iter()
            .map(String::from)
            .collect())
    }

    fn install(&self, apks: &[Vec<u8>]) -> Result<()> {
        let apk = apks.first().map(Vec::as_slice).unwrap_or_default();
        let text = String::from_utf8_lossy(apk).into_owned();
        let mut lines = text.lines();
        let pkg = lines.next().unwrap_or_default().to_string();
        let mut s = self.state.borrow_mut();
        s.user_apps.insert(pkg.clone());
        let mut perms = PkgPermissions::default();
        for p in lines {
            perms.requested.insert(p.to_string());
            perms.granted.insert(p.to_string(), false);
        }
        s.perms.insert(pkg.clone(), perms);
        self.log.borrow_mut().push(format!("install {pkg}"));
        Ok(())
    }
}

pub struct FakeInstaller;

impl Installer for FakeInstaller {
    fn install(
        &self,
        target: &dyn Target,
        package: &str,
        source: &Source,
        cert: Option<&str>,
    ) -> Result<Installed> {
        if *source == Source::Manual {
            bail!("manual");
        }
        let apk = format!("{package}\nandroid.permission.READ_MEDIA_IMAGES");
        target.install(&[apk.into_bytes()])?;
        Ok(Installed {
            summary: "fake".into(),
            signer: Some("ab".repeat(32)),
            pinned: cert.is_some(),
        })
    }
}

/// A [`FakeDevice`] behind a cable that can be pulled: either the device
/// vanishes (every later call fails the way `AdbServer::open` does after
/// waiting for it), or one command runs but its exit status never arrives.
pub struct Flaky<'a> {
    pub dev: &'a FakeDevice,
    /// Commands that still get through before the device vanishes.
    pub runs_left: std::cell::Cell<Option<usize>>,
    pub gone: std::cell::Cell<bool>,
    /// The command whose description contains this runs on the device, but
    /// the stream breaks before its exit code arrives.
    pub drop_after: RefCell<Option<String>>,
    /// Calls made while the device was gone; a run that keeps hammering a
    /// missing device would wait 45 s on each of them.
    pub calls_while_gone: std::cell::Cell<usize>,
}

impl<'a> Flaky<'a> {
    pub fn new(dev: &'a FakeDevice) -> Self {
        Self {
            dev,
            runs_left: Default::default(),
            gone: Default::default(),
            drop_after: Default::default(),
            calls_while_gone: Default::default(),
        }
    }

    pub fn reconnect(&self) {
        self.gone.set(false);
        self.runs_left.set(None);
    }

    fn link(&self) -> Result<()> {
        if self.gone.get() {
            self.calls_while_gone.set(self.calls_while_gone.get() + 1);
            return Err(crate::adb::ConnectionLost::gone(
                "`FAKE` did not come back within 45s (device offline)",
            ));
        }
        Ok(())
    }

    /// Before a command that changes the device.
    fn send(&self) -> Result<()> {
        self.link()?;
        if let Some(n) = self.runs_left.get() {
            if n == 0 {
                self.gone.set(true);
                return self.link();
            }
            self.runs_left.set(Some(n - 1));
        }
        Ok(())
    }
}

impl Target for Flaky<'_> {
    fn info(&self) -> Result<DeviceInfo> {
        self.link()?;
        self.dev.info()
    }
    fn packages(&self) -> Result<PackageInventory> {
        self.link()?;
        self.dev.packages()
    }
    fn settings(&self, ns: Namespace) -> Result<BTreeMap<String, String>> {
        self.link()?;
        self.dev.settings(ns)
    }
    fn permissions(&self, pkg: &str) -> Result<Option<PkgPermissions>> {
        self.link()?;
        self.dev.permissions(pkg)
    }
    fn appop(&self, pkg: &str, op: &str) -> Result<String> {
        self.link()?;
        self.dev.appop(pkg, op)
    }
    fn role_holders(&self, role: &str) -> Result<Vec<String>> {
        self.link()?;
        self.dev.role_holders(role)
    }
    fn night_mode(&self) -> Result<String> {
        self.link()?;
        self.dev.night_mode()
    }
    fn power_whitelist(&self) -> Result<PowerWhitelist> {
        self.link()?;
        self.dev.power_whitelist()
    }
    fn input_methods(&self) -> Result<InputMethods> {
        self.link()?;
        self.dev.input_methods()
    }
    fn notifications(&self) -> Result<Notifications> {
        self.link()?;
        self.dev.notifications()
    }
    fn device_config(&self, namespace: &str) -> Result<BTreeMap<String, String>> {
        self.link()?;
        self.dev.device_config(namespace)
    }
    fn device_config_sync(&self) -> Result<String> {
        self.link()?;
        self.dev.device_config_sync()
    }
    fn features(&self) -> Result<BTreeSet<String>> {
        self.link()?;
        self.dev.features()
    }
    fn run(&self, action: &Action) -> Result<()> {
        self.send()?;
        self.dev.run(action)?;
        if let Some(d) = self.drop_after.borrow().as_deref()
            && action.describe().contains(d)
        {
            return Err(crate::adb::ConnectionLost::dropped(
                "device closed the shell without an exit code",
            ));
        }
        Ok(())
    }
    fn install(&self, apks: &[Vec<u8>]) -> Result<()> {
        self.send()?;
        self.dev.install(apks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply;
    use crate::capture;
    use crate::config::load_str;
    use crate::plan::{self, Kind, PlanOptions};
    use crate::snapshot::Store;
    use std::path::Path;

    const PROFILE: &str = r#"
        [packages]
        remove = ["com.facebook.*", "com.android.systemui.*"]
        disable = ["com.google.android.youtube", "com.samsung.android.bixby.*"]
        enable = ["com.google.android.apps.tachyon"]

        [install]
        "org.fossify.gallery" = "fdroid"
        "org.example.notes" = "manual"

        [settings.global]
        window_animation_scale = 0.5
        animator_duration_scale = 1
        private_dns_mode = "hostname"
        private_dns_specifier = "dns.quad9.net"
        [settings.system]
        screen_off_timeout = { unset = true }

        [permissions."com.android.chrome"]
        grant = ["CAMERA"]
        revoke = ["ACCESS_FINE_LOCATION"]
        [permissions."org.fossify.gallery"]
        grant = ["READ_MEDIA_IMAGES"]

        [appops."com.google.android.youtube"]
        RUN_IN_BACKGROUND = "ignore"

        [roles]
        browser = "org.fossify.gallery"

        [display]
        dark_mode = "on"

        [battery]
        unrestricted = ["org.fossify.gallery", "com.android.chrome", "com.android.shell"]
        optimized = ["org.example.notes", "com.facebook.appmanager"]
    "#;

    fn desired(text: &str) -> crate::config::Desired {
        load_str(text, "test.toml", Path::new(".")).unwrap()
    }

    fn temp_store(tag: &str) -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("droidstate-{tag}-{}", std::process::id()));
        (Store::at(&dir), dir)
    }

    #[test]
    fn plan_describes_every_kind_of_change() {
        let dev = FakeDevice::new();
        let p = plan::build(&dev, &desired(PROFILE), PlanOptions::default()).unwrap();
        let subjects: Vec<(Kind, &str, &str, &str)> = p
            .changes
            .iter()
            .map(|c| (c.kind, c.subject.as_str(), c.from.as_str(), c.to.as_str()))
            .collect();
        use Kind::*;
        assert_eq!(
            subjects,
            vec![
                (
                    Install,
                    "org.fossify.gallery",
                    "absent",
                    "installed from F-Droid"
                ),
                (Package, "com.facebook.appmanager", "enabled", "removed"),
                (Package, "com.facebook.services", "enabled", "removed"),
                (
                    Package,
                    "com.google.android.apps.tachyon",
                    "disabled",
                    "enabled"
                ),
                (Package, "com.google.android.youtube", "enabled", "disabled"),
                (
                    Package,
                    "com.samsung.android.bixby.agent",
                    "enabled",
                    "disabled"
                ),
                (
                    Package,
                    "com.samsung.android.bixby.wakeup",
                    "enabled",
                    "disabled"
                ),
                (Setting, "global/private_dns_mode", "off", "hostname"),
                (
                    Setting,
                    "global/private_dns_specifier",
                    "(unset)",
                    "dns.quad9.net"
                ),
                (Setting, "global/window_animation_scale", "1.0", "0.5"),
                (Setting, "system/screen_off_timeout", "60000", "(unset)"),
                (
                    Permission,
                    "com.android.chrome ACCESS_FINE_LOCATION",
                    "granted",
                    "denied"
                ),
                (Permission, "com.android.chrome CAMERA", "denied", "granted"),
                (
                    Permission,
                    "org.fossify.gallery READ_MEDIA_IMAGES",
                    "(new install)",
                    "granted"
                ),
                (
                    Appop,
                    "com.google.android.youtube RUN_IN_BACKGROUND",
                    "default",
                    "ignore"
                ),
                (Role, "browser", "com.android.chrome", "org.fossify.gallery"),
                (Display, "dark mode", "off", "on"),
                (Battery, "com.android.chrome", "optimized", "unrestricted"),
                (Battery, "org.example.notes", "unrestricted", "optimized"),
                (
                    Battery,
                    "org.fossify.gallery",
                    "(new install)",
                    "unrestricted"
                ),
            ]
        );
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);
        // The glob that only matches nothing is reported:
        assert!(
            p.notes.iter().any(|n| n.contains("com.android.systemui.*")),
            "{:?}",
            p.notes
        );
    }

    #[test]
    fn apply_converges_and_undo_restores_everything() {
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let want = desired(PROFILE);
        let p = plan::build(&dev, &want, PlanOptions::default()).unwrap();
        let (store, dir) = temp_store("converge");
        let mut snap = store.create(&dev.info, "test.toml").unwrap();
        let report =
            apply::apply(&dev, &FakeInstaller, &p, Some(&store), &mut snap, |_| {}).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(report.applied, p.changes.len());

        // Drift check after apply: nothing left to do.
        let again = plan::build(&dev, &want, PlanOptions::default()).unwrap();
        assert!(again.is_clean(), "left over: {:#?}", again.changes);

        // Undo from the stored snapshot, exactly like `droidstate undo`.
        let mut stored = store.latest_active(&dev.info).unwrap().unwrap();
        let r = apply::undo(&dev, &mut stored, Some(&store), |_, _| {}).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        let after = dev.snapshot();
        // The installed app is uninstalled again; everything else matches.
        assert_eq!(after.user_apps, before.user_apps);
        assert_eq!(after.removed, before.removed);
        assert_eq!(after.disabled, before.disabled);
        assert_eq!(after.settings, before.settings);
        assert_eq!(after.roles, before.roles);
        assert_eq!(after.night_mode, before.night_mode);
        assert_eq!(after.power, before.power);
        assert_eq!(
            after.perms.get("com.android.chrome"),
            before.perms.get("com.android.chrome")
        );
        for ((pkg, op), mode) in &after.appops {
            assert_eq!(mode, "default", "{pkg} {op}");
        }
        assert!(store.latest_active(&dev.info).unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn system_battery_exemptions_are_skipped_with_a_note() {
        let dev = FakeDevice::new();
        let want = desired(
            "[battery]
optimized = [\"com.android.shell\"]",
        );
        let p = plan::build(&dev, &want, PlanOptions::default()).unwrap();
        assert!(p.is_clean(), "{:#?}", p.changes);
        assert!(
            p.notes.iter().any(|n| n.contains("by the system")),
            "{:?}",
            p.notes
        );
    }

    #[test]
    fn critical_packages_are_protected() {
        let dev = FakeDevice::new();
        let p = plan::build(
            &dev,
            &desired(
                r#"[packages]
                remove = ["com.android.systemui"]"#,
            ),
            PlanOptions::default(),
        )
        .unwrap();
        assert!(p.changes.is_empty());
        assert_eq!(p.blockers.len(), 1);
        assert!(p.blockers[0].contains("status bar"), "{}", p.blockers[0]);

        let forced = plan::build(
            &dev,
            &desired(
                r#"[packages]
                remove = ["com.android.systemui"]"#,
            ),
            PlanOptions { force: true },
        )
        .unwrap();
        assert_eq!(forced.changes.len(), 1);
        assert!(forced.blockers.is_empty());

        // A glob silently keeps critical packages and says so.
        let glob = plan::build(
            &dev,
            &desired(
                r#"[packages]
                disable = ["com.android.*"]"#,
            ),
            PlanOptions::default(),
        )
        .unwrap();
        let hit: Vec<&str> = glob.changes.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(hit, vec!["com.android.chrome"]);
        assert!(glob.blockers.is_empty());
        assert!(
            glob.notes
                .iter()
                .any(|n| n.contains("left 4 essential package(s) alone")),
            "{:?}",
            glob.notes
        );
    }

    #[test]
    fn overly_broad_globs_block() {
        let dev = FakeDevice::new();
        for i in 0..30 {
            dev.state
                .borrow_mut()
                .system
                .insert(format!("com.vendor.app{i}"));
        }
        let d = desired(
            r#"[packages]
            disable = ["com.vendor.*", "com.facebook.*"]"#,
        );
        let p = plan::build(&dev, &d, PlanOptions::default()).unwrap();
        assert_eq!(p.blockers.len(), 1, "{:?}", p.blockers);
        assert!(p.blockers[0].contains("would change 30 packages"));
        // The broad glob's 30 lines are hidden; the reasonable glob's stay.
        assert_eq!(p.changes.len(), 2, "{:?}", p.changes);
        let forced = plan::build(&dev, &d, PlanOptions { force: true }).unwrap();
        assert_eq!(forced.changes.len(), 32);
    }

    #[test]
    fn removing_a_user_app_warns_and_has_no_fake_undo() {
        let dev = FakeDevice::new();
        let p = plan::build(
            &dev,
            &desired(
                r#"[packages]
                remove = ["org.example.notes"]"#,
            ),
            PlanOptions::default(),
        )
        .unwrap();
        assert_eq!(p.changes.len(), 1);
        assert!(p.changes[0].warning.as_deref().unwrap().contains("undo"));
        assert!(p.changes[0].undo.is_empty());
    }

    fn fixture_dir() -> String {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/apk")
            .display()
            .to_string()
            .replace('\\', "/")
    }

    #[test]
    fn local_apks_are_checked_at_plan_time() {
        let dev = FakeDevice::new();
        let dir = fixture_dir();
        let cert = "3f1c7ffbfc802f79250bc6a7ac432361eff88ebd9bf30674e896719ac5ed1216";
        let d = desired(&format!(
            r#"[install]
            "dev.droidstate.fixture.plain" = {{ apk = "{dir}/plain.apk", cert = "{cert}" }}
            "dev.droidstate.fixture.native" = {{ apk = "{dir}/native-riscv64.apk" }}
            "dev.droidstate.fixture.future" = {{ apk = "{dir}/future.apk" }}
            "com.bank.app" = {{ apk = "{dir}/plain.apk" }}
            "dev.droidstate.fixture.split" = {{ apk = ["{dir}/split-base.apk", "{dir}/split-xxhdpi.apk"], cert = "{cert}" }}
            "dev.droidstate.fixture.missing" = {{ apk = "{dir}/nope.apk" }}
            "#
        ));
        let p = plan::build(&dev, &d, PlanOptions::default()).unwrap();
        let ok: Vec<(&str, &str)> = p
            .changes
            .iter()
            .map(|c| (c.subject.as_str(), c.to.as_str()))
            .collect();
        assert_eq!(
            ok,
            vec![
                (
                    "dev.droidstate.fixture.plain",
                    "installed from plain.apk (1.2.3), signer pinned"
                ),
                (
                    "dev.droidstate.fixture.split",
                    "installed from split-base.apk + 1 split(s) (1.2.3), signer pinned"
                ),
            ]
        );
        let b = p.blockers.join("\n");
        assert!(
            b.contains("com.bank.app: the APK is `dev.droidstate.fixture.plain`"),
            "{b}"
        );
        assert!(
            b.contains("fixture.native: native code is only for riscv64"),
            "{b}"
        );
        assert!(
            b.contains("fixture.native: requires android.hardware.nfc"),
            "{b}"
        );
        assert!(b.contains("fixture.future: needs Android SDK 99+"), "{b}");
        assert!(b.contains("fixture.missing:"), "{b}");
        assert_eq!(p.blockers.len(), 5, "{b}");

        // --force overrides the missing NFC, but never the CPU, SDK or name.
        let forced = plan::build(&dev, &d, PlanOptions { force: true }).unwrap();
        let fb = forced.blockers.join("\n");
        assert!(!fb.contains("nfc"), "{fb}");
        assert!(fb.contains("riscv64") && fb.contains("SDK 99") && fb.contains("com.bank.app"));

        // A wrong pin blocks, and --force doesn't help.
        let bad_pin = desired(&format!(
            r#"[install]
            "dev.droidstate.fixture.plain" = {{ apk = "{dir}/plain.apk", cert = "{}" }}"#,
            "0".repeat(64)
        ));
        let p = plan::build(&dev, &bad_pin, PlanOptions { force: true }).unwrap();
        assert!(p.changes.is_empty());
        assert!(
            p.blockers[0].contains("but the profile pins"),
            "{:?}",
            p.blockers
        );
    }

    #[test]
    fn hardware_guards() {
        let dev = FakeDevice::new();
        let ok = desired(
            r#"[device]
            abi = ["arm64-v8a"]
            features = ["android.hardware.camera"]"#,
        );
        assert!(
            plan::build(&dev, &ok, PlanOptions::default())
                .unwrap()
                .blockers
                .is_empty()
        );
        let bad = desired(
            r#"[device]
            abi = ["riscv64"]
            features = ["android.hardware.nfc", "android.hardware.camera"]"#,
        );
        let p = plan::build(&dev, &bad, PlanOptions::default()).unwrap();
        assert_eq!(p.blockers.len(), 2, "{:?}", p.blockers);
        assert!(p.blockers[0].contains("riscv64 device, this one runs x86_64, arm64-v8a"));
        assert!(p.blockers[1].contains("android.hardware.nfc"));
        assert!(!p.blockers[1].contains("camera"));
    }

    #[test]
    fn installs_report_unpinned_signers() {
        let dev = FakeDevice::new();
        let d = desired(
            r#"[install]
            "org.fossify.gallery" = "fdroid"
            "org.pinned.app" = { fdroid = true, cert = "abababababababababababababababababababababababababababababababab" }"#,
        );
        let p = plan::build(&dev, &d, PlanOptions::default()).unwrap();
        let mut snap = Store::at("unused").create(&dev.info, "t").unwrap();
        let r = apply::apply(&dev, &FakeInstaller, &p, None, &mut snap, |_| {}).unwrap();
        assert_eq!(
            r.unpinned,
            vec![("org.fossify.gallery".to_string(), "ab".repeat(32))]
        );
    }

    #[test]
    fn changes_for_a_failed_install_are_skipped() {
        struct Broken;
        impl Installer for Broken {
            fn install(
                &self,
                _: &dyn Target,
                _: &str,
                _: &Source,
                _: Option<&str>,
            ) -> Result<Installed> {
                bail!("Peer disconnected")
            }
        }
        let dev = FakeDevice::new();
        let d = desired(
            r#"[install]
            "org.fossify.gallery" = "fdroid"
            [permissions."org.fossify.gallery"]
            grant = ["READ_MEDIA_IMAGES"]
            [roles]
            browser = "org.fossify.gallery"
            [settings.global]
            window_animation_scale = 0.5"#,
        );
        let p = plan::build(&dev, &d, PlanOptions::default()).unwrap();
        let mut snap = Store::at("unused").create(&dev.info, "t").unwrap();
        let ran_before = dev.log.borrow().len();
        let r = apply::apply(&dev, &Broken, &p, None, &mut snap, |_| {}).unwrap();
        assert_eq!(r.applied, 1, "only the setting applies");
        assert_eq!(r.failed.len(), 3, "{:?}", r.failed);
        assert_eq!(r.failed[0].1, "Peer disconnected");
        assert!(
            r.failed[1]
                .1
                .contains("skipped: installing org.fossify.gallery failed")
        );
        assert!(r.failed[2].1.contains("skipped"));
        // Nothing was even attempted for the skipped changes.
        assert_eq!(dev.log.borrow().len(), ran_before + 1);
    }

    #[test]
    fn infrastructure_heuristics() {
        use crate::plan::critical_reason;
        assert!(critical_reason("com.android.phone.auto_generated_rro_vendor__").is_some());
        assert!(critical_reason("com.android.internal.display.cutout.emulation.hole").is_some());
        assert!(critical_reason("com.android.providers.downloads").is_some());
        assert!(critical_reason("com.google.android.webview").is_some());
        assert!(critical_reason("com.google.android.youtube").is_none());
        assert!(critical_reason("com.android.chrome").is_none());
    }

    #[test]
    fn device_guards_block_unless_forced() {
        let dev = FakeDevice::new();
        let d = desired(
            r#"[device]
            manufacturer = "Google"
            min_sdk = 36
            [settings.global]
            animator_duration_scale = 0.5"#,
        );
        let p = plan::build(&dev, &d, PlanOptions::default()).unwrap();
        assert_eq!(p.blockers.len(), 2, "{:?}", p.blockers);
        let p = plan::build(&dev, &d, PlanOptions { force: true }).unwrap();
        assert!(p.blockers.is_empty());
        // Manufacturer match is case-insensitive.
        let ok = desired(
            r#"[device]
            manufacturer = "Samsung""#,
        );
        assert!(
            plan::build(&dev, &ok, PlanOptions::default())
                .unwrap()
                .blockers
                .is_empty()
        );
    }

    #[test]
    fn failures_are_reported_and_the_rest_still_applies() {
        let dev = FakeDevice::new();
        *dev.fail_on.borrow_mut() = Some("disable com.google.android.youtube".into());
        let p = plan::build(&dev, &desired(PROFILE), PlanOptions::default()).unwrap();
        let mut snap = Store::at("unused").create(&dev.info, "t").unwrap();
        let r = apply::apply(&dev, &FakeInstaller, &p, None, &mut snap, |_| {}).unwrap();
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.applied, p.changes.len() - 1);
        assert!(!snap.entries.iter().any(|e| e.summary.contains("youtube:")));
    }

    #[test]
    fn unknown_appop_blocks() {
        let dev = FakeDevice::new();
        let p = plan::build(
            &dev,
            &desired(
                r#"[appops."com.android.chrome"]
                NOT_AN_OP = "ignore""#,
            ),
            PlanOptions::default(),
        )
        .unwrap();
        assert_eq!(p.blockers.len(), 1);
    }

    #[test]
    fn capture_then_plan_is_clean() {
        let dev = FakeDevice::new();
        // Make the device a bit more interesting first.
        dev.run(&Action::RemoveForUser {
            package: "com.facebook.services".into(),
        })
        .unwrap();
        dev.run(&Action::PutSetting {
            namespace: Namespace::Global,
            key: "private_dns_specifier".into(),
            value: "dns.quad9.net".into(),
        })
        .unwrap();
        let text = capture::capture(
            &dev,
            &capture::Options {
                all_settings: false,
                portable: false,
                on_fdroid: None,
            },
        )
        .unwrap();
        assert!(text.contains("\"com.facebook.services\""), "{text}");
        assert!(
            text.contains("\"org.example.notes\" = \"manual\""),
            "{text}"
        );
        assert!(text.contains("browser = \"com.android.chrome\""), "{text}");
        let d = desired(&text);
        let p = plan::build(&dev, &d, PlanOptions::default()).unwrap();
        assert!(p.is_clean(), "{:#?}", p.changes);
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);

        let all = capture::capture(
            &dev,
            &capture::Options {
                all_settings: true,
                portable: false,
                on_fdroid: Some(&|p| p == "org.example.notes"),
            },
        )
        .unwrap();
        assert!(all.contains("\"org.example.notes\" = \"fdroid\""), "{all}");
        assert!(
            plan::build(&dev, &desired(&all), PlanOptions::default())
                .unwrap()
                .is_clean()
        );
    }

    #[test]
    fn removing_a_disabled_app_undoes_to_disabled() {
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let d = desired(
            r#"[packages]
            remove = ["com.google.android.apps.tachyon"]"#,
        );
        let p = plan::build(&dev, &d, PlanOptions::default()).unwrap();
        let mut snap = Store::at("unused").create(&dev.info, "t").unwrap();
        apply::apply(&dev, &FakeInstaller, &p, None, &mut snap, |_| {}).unwrap();
        assert!(
            dev.snapshot()
                .removed
                .contains("com.google.android.apps.tachyon")
        );
        let mut stale = snap.clone();
        apply::undo(&dev, &mut snap, None, |_, _| {}).unwrap();
        assert_eq!(dev.snapshot(), before);
        // Undoing again (a stale snapshot) is a clean no-op, not a failure.
        let ran_before = dev.log.borrow().len();
        let r = apply::undo(&dev, &mut stale, None, |_, _| {}).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        assert_eq!(dev.log.borrow().len(), ran_before, "nothing should run");
        assert!(stale.undone);
        assert_eq!(dev.snapshot(), before);
    }

    const INPUT_AND_NOTIFICATIONS: &str = r#"
        [install]
        "org.fossify.keyboard" = "fdroid"

        [input]
        keyboard = "org.fossify.keyboard"

        [notifications]
        do_not_disturb = "priority"
        access = ["org.example.notes", "org.fossify.keyboard"]
        no_access = ["com.android.chrome"]
        dnd_access = ["com.android.chrome", "org.fossify.keyboard"]
    "#;

    #[test]
    fn keyboard_and_notifications_apply_and_undo() {
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let want = desired(INPUT_AND_NOTIFICATIONS);
        let p = plan::build(&dev, &want, PlanOptions::default()).unwrap();
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);
        let rows: Vec<(Kind, &str, &str, &str)> = p
            .changes
            .iter()
            .filter(|c| c.kind != Kind::Install)
            .map(|c| (c.kind, c.subject.as_str(), c.from.as_str(), c.to.as_str()))
            .collect();
        use Kind::*;
        assert_eq!(
            rows,
            vec![
                (
                    Keyboard,
                    "keyboard",
                    "com.android.inputmethod.latin/.LatinIME",
                    "org.fossify.keyboard (new install)"
                ),
                (Notifications, "do not disturb", "off", "priority"),
                (
                    Notifications,
                    "com.android.chrome notification access",
                    "allowed",
                    "not allowed"
                ),
                (
                    Notifications,
                    "org.example.notes notification access",
                    "not allowed",
                    "allowed"
                ),
                (
                    Notifications,
                    "org.fossify.keyboard notification access",
                    "(new install)",
                    "allowed"
                ),
                (
                    Notifications,
                    "com.android.chrome Do Not Disturb access",
                    "not allowed",
                    "allowed"
                ),
                (
                    Notifications,
                    "org.fossify.keyboard Do Not Disturb access",
                    "(new install)",
                    "allowed"
                ),
            ]
        );

        let (store, dir) = temp_store("input");
        let mut snap = store.create(&dev.info, "test.toml").unwrap();
        let report =
            apply::apply(&dev, &FakeInstaller, &p, Some(&store), &mut snap, |_| {}).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let s = dev.snapshot();
        // Resolved after the install, from the app's own input method.
        assert_eq!(
            s.ime_default.as_deref(),
            Some("org.fossify.keyboard/org.fossify.keyboard.Ime")
        );
        assert!(
            s.listeners
                .contains("org.fossify.keyboard/org.fossify.keyboard.Listener")
        );
        assert!(
            plan::build(&dev, &want, PlanOptions::default())
                .unwrap()
                .is_clean()
        );

        let mut stored = store.latest_active(&dev.info).unwrap().unwrap();
        let r = apply::undo(&dev, &mut stored, Some(&store), |_, _| {}).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        let after = dev.snapshot();
        assert_eq!(after.ime_default, before.ime_default);
        assert_eq!(after.ime_enabled, before.ime_enabled);
        assert_eq!(after.dnd, before.dnd);
        assert_eq!(after.listeners, before.listeners);
        assert_eq!(after.dnd_access, before.dnd_access);
        assert_eq!(after.user_apps, before.user_apps);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn keyboard_problems_block_or_skip() {
        let dev = FakeDevice::new();
        // Two input methods: the profile has to say which.
        let p = plan::build(
            &dev,
            &desired("[input]\nkeyboard = \"org.example.notes\""),
            PlanOptions::default(),
        )
        .unwrap();
        assert!(
            p.blockers
                .iter()
                .any(|b| b.contains("several input methods")
                    && b.contains("org.example.notes/.DictationIME")),
            "{:?}",
            p.blockers
        );
        // Naming one works, and undo also takes it out of the enabled list.
        let p = plan::build(
            &dev,
            &desired("[input]\nkeyboard = \"org.example.notes/.HandwritingIME\""),
            PlanOptions::default(),
        )
        .unwrap();
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);
        assert_eq!(
            p.changes[0].undo,
            vec![
                Action::SetKeyboard {
                    ime: "com.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME"
                        .into()
                },
                Action::DisableKeyboard {
                    ime: "org.example.notes/org.example.notes.HandwritingIME".into()
                },
            ]
        );
        // Not a keyboard at all.
        let p = plan::build(
            &dev,
            &desired("[input]\nkeyboard = \"com.android.chrome\""),
            PlanOptions::default(),
        )
        .unwrap();
        assert!(
            p.blockers.iter().any(|b| b.contains("not a keyboard")),
            "{:?}",
            p.blockers
        );
        // Not installed: a note, like roles.
        let p = plan::build(
            &dev,
            &desired("[input]\nkeyboard = \"org.nowhere\""),
            PlanOptions::default(),
        )
        .unwrap();
        assert!(p.is_clean() && p.blockers.is_empty());
        assert!(p.notes.iter().any(|n| n.contains("not installed")));
        // Already the keyboard, named by package: nothing to do.
        let p = plan::build(
            &dev,
            &desired("[input]\nkeyboard = \"com.android.inputmethod.latin\""),
            PlanOptions::default(),
        )
        .unwrap();
        assert!(p.is_clean(), "{:#?}", p.changes);
    }

    #[test]
    fn portable_capture_has_no_device_guard() {
        let dev = FakeDevice::new();
        let text = capture::capture(
            &dev,
            &capture::Options {
                all_settings: false,
                portable: true,
                on_fdroid: None,
            },
        )
        .unwrap();
        assert!(
            !text.contains(
                "
[device]"
            ),
            "{text}"
        );
        assert!(
            text.contains("[input]") && text.contains("[notifications]"),
            "{text}"
        );
        // It still replays cleanly on the phone it came from...
        let d = desired(&text);
        assert!(d.device.manufacturer.is_none() && d.device.model.is_empty());
        let p = plan::build(&dev, &d, PlanOptions::default()).unwrap();
        assert!(p.is_clean() && p.blockers.is_empty(), "{:#?}", p.changes);
        // ...and isn't blocked on a different one.
        let mut other = FakeDevice::new();
        other.info.manufacturer = "Google".into();
        other.info.model = "Pixel 8".into();
        let p = plan::build(&other, &d, PlanOptions::default()).unwrap();
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    }

    fn diff_rows(c: &crate::compare::Comparison) -> Vec<(&str, &str, &str)> {
        c.differ
            .iter()
            .map(|r| {
                (
                    r.subject.as_str(),
                    r.a.as_deref().unwrap(),
                    r.b.as_deref().unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn compare_two_devices() {
        use crate::compare::{self, Side};
        let a = FakeDevice::new();
        let b = FakeDevice::new();
        let same = compare::compare(
            &Side::device(&a).unwrap(),
            &Side::device(&b).unwrap(),
            false,
        )
        .unwrap();
        assert!(same.is_same(), "{same:#?}");

        b.run(&Action::Disable {
            package: "com.google.android.youtube".into(),
        })
        .unwrap();
        b.run(&Action::SetNightMode { mode: "yes".into() }).unwrap();
        b.run(&Action::SetDnd {
            mode: "alarms".into(),
        })
        .unwrap();
        b.run(&Action::PutSetting {
            namespace: Namespace::Global,
            key: "window_animation_scale".into(),
            value: "0.5".into(),
        })
        .unwrap();
        // Equal numbers spelled differently are the same setting.
        b.run(&Action::PutSetting {
            namespace: Namespace::Global,
            key: "animator_duration_scale".into(),
            value: "1".into(),
        })
        .unwrap();
        let c = compare::compare(
            &Side::device(&a).unwrap(),
            &Side::device(&b).unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(
            diff_rows(&c),
            vec![
                ("com.google.android.youtube", "enabled", "disabled"),
                ("global/window_animation_scale", "1.0", "0.5"),
                ("dark mode", "off", "on"),
                ("do not disturb", "off", "alarms"),
            ]
        );
        assert!(c.only_a.is_empty() && c.only_b.is_empty());
        assert!(!c.is_same());
    }

    #[test]
    fn compare_profiles_with_devices_and_each_other() {
        use crate::compare::{self, Side};
        let dev = FakeDevice::new();
        // Only what the profile mentions counts, globs are expanded against
        // the device, and per-app rows for apps the device lacks are folded
        // into the install row.
        let profile = desired(
            r#"
            [packages]
            disable = ["com.facebook.*"]
            [install]
            "org.fossify.gallery" = "fdroid"
            [settings.global]
            window_animation_scale = 0.5
            [battery]
            unrestricted = ["org.fossify.gallery"]
            [permissions."com.android.chrome"]
            grant = ["CAMERA"]
            "#,
        );
        let c = compare::compare(
            &Side::profile(profile.clone(), "p.toml".into()),
            &Side::device(&dev).unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(
            diff_rows(&c),
            vec![
                ("org.fossify.gallery", "installed", "not installed"),
                ("com.facebook.appmanager", "disabled", "enabled"),
                ("com.facebook.services", "disabled", "enabled"),
                ("global/window_animation_scale", "0.5", "1.0"),
                ("com.android.chrome CAMERA", "granted", "denied"),
            ]
        );
        assert!(!c.only_b.is_empty() && !c.only_b_counts);
        assert!(c.only_a.is_empty());

        // Two profiles: what only one mentions is a difference too.
        let c = compare::compare(
            &Side::profile(profile, "p.toml".into()),
            &Side::profile(
                desired("[settings.global]\nwindow_animation_scale = \"0.50\""),
                "q.toml".into(),
            ),
            false,
        )
        .unwrap();
        assert!(c.differ.is_empty(), "{:#?}", c.differ);
        assert_eq!(c.only_a.len(), 4);
        assert!(c.only_a_counts && !c.is_same());
        let text = compare::text(&c, false);
        assert!(text.contains("only in A"), "{text}");
    }

    const FLAGS_AND_TILES: &str = r#"
        [install]
        "org.fossify.gallery" = "fdroid"

        [device_config]
        sync = "disabled"
        [device_config.activity_manager]
        max_cached_processes = 64
        push_messaging_over_quota_behavior = { unset = true }
        [device_config.privacy]
        location_indicators_enabled = true

        [quick_settings]
        tiles = ["flashlight", "internet", "bt", "dnd", "dark", "rotation",
                 "custom(org.fossify.gallery/.Tile)", "org.missing/.Tile"]
    "#;

    #[test]
    fn device_config_and_tiles_apply_and_undo() {
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let want = desired(FLAGS_AND_TILES);
        let p = plan::build(&dev, &want, PlanOptions::default()).unwrap();
        let rows: Vec<(Kind, &str, &str, &str)> = p
            .changes
            .iter()
            .map(|c| (c.kind, c.subject.as_str(), c.from.as_str(), c.to.as_str()))
            .collect();
        use Kind::*;
        assert_eq!(
            rows,
            vec![
                (
                    Install,
                    "org.fossify.gallery",
                    "absent",
                    "installed from F-Droid"
                ),
                (DeviceConfig, "server sync", "enabled", "disabled"),
                (
                    DeviceConfig,
                    "activity_manager/max_cached_processes",
                    "32",
                    "64"
                ),
                (
                    DeviceConfig,
                    "activity_manager/push_messaging_over_quota_behavior",
                    "1",
                    "(unset)"
                ),
                (
                    DeviceConfig,
                    "privacy/location_indicators_enabled",
                    "(unset)",
                    "true"
                ),
                (
                    QuickSettings,
                    "tiles",
                    "9 tiles",
                    "7 tiles: flashlight, internet, bt, dnd, dark, rotation, \
                     custom(org.fossify.gallery/.Tile)"
                ),
            ]
        );
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);
        // The tile of an app nobody installs is left out, with a note; sync
        // is being disabled, so no hint about it.
        assert!(
            p.notes.iter().any(|n| n.contains("org.missing")),
            "{:?}",
            p.notes
        );
        assert!(
            !p.notes.iter().any(|n| n == plan::SYNC_HINT),
            "{:?}",
            p.notes
        );

        let (store, dir) = temp_store("flags");
        let mut snap = store.create(&dev.info, "test.toml").unwrap();
        let report =
            apply::apply(&dev, &FakeInstaller, &p, Some(&store), &mut snap, |_| {}).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let again = plan::build(&dev, &want, PlanOptions::default()).unwrap();
        assert!(again.is_clean(), "left over: {:#?}", again.changes);

        let mut stored = store.latest_active(&dev.info).unwrap().unwrap();
        let r = apply::undo(&dev, &mut stored, Some(&store), |_, _| {}).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        let after = dev.snapshot();
        assert_eq!(after.device_config, before.device_config);
        assert_eq!(after.dc_sync, before.dc_sync);
        assert_eq!(
            after.settings, before.settings,
            "the old tile layout is back"
        );
        // Undo again: every step is already in place, nothing fails.
        let mut stored = store.list(&dev.info).unwrap().pop().unwrap();
        assert!(stored.undone);
        let r = apply::undo(&dev, &mut stored, None, |_, _| {}).unwrap();
        assert!(r.failed.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn device_config_hints_and_old_androids() {
        let dev = FakeDevice::new();
        let flags = desired("[device_config.activity_manager]\nmax_cached_processes = 32");
        let p = plan::build(&dev, &flags, PlanOptions::default()).unwrap();
        assert!(p.is_clean(), "{:#?}", p.changes);
        assert!(
            p.notes.iter().any(|n| n == plan::SYNC_HINT),
            "{:?}",
            p.notes
        );

        let mut old = FakeDevice::new();
        old.info.sdk = 30;
        let p = plan::build(&old, &flags, PlanOptions::default()).unwrap();
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);
        let sync = desired("[device_config]\nsync = \"disabled\"");
        let p = plan::build(&old, &sync, PlanOptions::default()).unwrap();
        assert!(p.blockers[0].contains("Android 12"), "{:?}", p.blockers);
        old.info.sdk = 28;
        let p = plan::build(&old, &flags, PlanOptions::default()).unwrap();
        assert!(p.blockers[0].contains("Android 10"), "{:?}", p.blockers);
    }

    #[test]
    fn short_tile_layouts_warn_and_unknown_tiles_stay_pending() {
        let dev = FakeDevice::new();
        let p = plan::build(
            &dev,
            &desired("[quick_settings]\ntiles = [\"bt\", \"flashlight\"]"),
            PlanOptions::default(),
        )
        .unwrap();
        assert!(
            p.changes[0]
                .warning
                .as_deref()
                .unwrap()
                .contains("fewer than 6")
        );

        // SystemUI drops a tile it doesn't know, so the change never sticks
        // and `apply`'s verification reports it.
        let want = desired(
            "[quick_settings]\ntiles = [\"bt\", \"flashlight\", \"dnd\", \"dark\", \"rotation\", \"internet\", \"bogus\"]",
        );
        let p = plan::build(&dev, &want, PlanOptions::default()).unwrap();
        let mut snap = crate::snapshot::Snapshot {
            id: "t".into(),
            created: String::new(),
            device: dev.info.clone(),
            profile: String::new(),
            entries: Vec::new(),
            undone: false,
        };
        apply::apply(&dev, &FakeInstaller, &p, None, &mut snap, |_| {}).unwrap();
        let after = plan::build(&dev, &want, PlanOptions::default()).unwrap();
        assert_eq!(after.changes.len(), 1);
        assert_eq!(after.changes[0].from, "6 tiles", "all but the unknown one");
    }

    #[test]
    fn capture_records_tiles_and_sync() {
        let dev = FakeDevice::new();
        dev.run(&Action::SetDeviceConfigSync {
            mode: "persistent".into(),
        })
        .unwrap();
        let opts = |all_settings, portable| capture::Options {
            all_settings,
            portable,
            on_fdroid: None,
        };
        for all in [false, true] {
            let text = capture::capture(&dev, &opts(all, false)).unwrap();
            assert!(
                text.contains("[device_config]\nsync = \"disabled\""),
                "{text}"
            );
            assert!(
                text.contains("\"custom(com.android.chrome/org.chromium.QsTile)\""),
                "{text}"
            );
            assert!(!text.contains("sysui_qs_tiles"), "{text}");
            let p = plan::build(&dev, &desired(&text), PlanOptions::default()).unwrap();
            assert!(p.is_clean(), "{:#?}", p.changes);
        }
        let portable = capture::capture(&dev, &opts(false, true)).unwrap();
        assert!(
            !portable.contains(
                "
[quick_settings]"
            ),
            "{portable}"
        );
        assert!(
            portable.contains("# [quick_settings] left out"),
            "{portable}"
        );
    }

    #[test]
    fn compare_shows_flags_and_tiles() {
        let dev = FakeDevice::new();
        let a = crate::compare::Side::device(&dev).unwrap();
        let b = crate::compare::Side::profile(desired(FLAGS_AND_TILES), "flags.toml".into());
        let c = crate::compare::compare(&a, &b, false).unwrap();
        let differ: Vec<(&str, Option<&str>, Option<&str>)> = c
            .differ
            .iter()
            .filter(|r| matches!(r.kind, Kind::DeviceConfig | Kind::QuickSettings))
            .map(|r| (r.subject.as_str(), r.a.as_deref(), r.b.as_deref()))
            .collect();
        assert_eq!(differ.len(), 5, "{differ:#?}");
        assert!(differ.contains(&("server sync", Some("enabled"), Some("disabled"))));
        assert!(differ.contains(&(
            "activity_manager/max_cached_processes",
            Some("32"),
            Some("64")
        )));
        assert!(differ.contains(&(
            "privacy/location_indicators_enabled",
            Some("(unset)"),
            Some("true")
        )));
        assert!(differ.iter().any(|(s, _, _)| *s == "tiles"));
    }

    // ------------------------------------------------- disconnects mid-run

    /// Everything the PROFILE touches is back where it started.
    fn assert_restored(before: &State, after: &State) {
        assert_eq!(after.user_apps, before.user_apps);
        assert_eq!(after.removed, before.removed);
        assert_eq!(after.disabled, before.disabled);
        assert_eq!(after.settings, before.settings);
        assert_eq!(after.roles, before.roles);
        assert_eq!(after.night_mode, before.night_mode);
        assert_eq!(after.power, before.power);
        assert_eq!(
            after.perms.get("com.android.chrome"),
            before.perms.get("com.android.chrome")
        );
        for ((pkg, op), mode) in &after.appops {
            assert_eq!(mode, "default", "{pkg} {op}");
        }
    }

    #[test]
    fn a_dropped_stream_still_journals_the_undo() {
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let link = Flaky::new(&dev);
        *link.drop_after.borrow_mut() = Some("disable com.google.android.youtube".into());
        let p = plan::build(&link, &desired(PROFILE), PlanOptions::default()).unwrap();
        let (store, dir) = temp_store("dropped");
        let mut snap = store.create(&dev.info, "test.toml").unwrap();
        let r = apply::apply(&link, &FakeInstaller, &p, Some(&store), &mut snap, |_| {}).unwrap();

        // The command ran, but its exit code never arrived: droidstate
        // can't tell, so it reports a failure and carries on...
        assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
        assert!(
            r.failed[0].1.contains("connection dropped"),
            "{:?}",
            r.failed
        );
        assert!(!r.disconnected);
        assert_eq!(r.applied, p.changes.len() - 1);
        assert!(
            dev.snapshot()
                .disabled
                .contains("com.google.android.youtube")
        );
        // ...and journals the undo anyway, since the change may have happened.
        assert!(
            snap.entries
                .iter()
                .any(|e| e.summary.contains("com.google.android.youtube:")),
            "{:#?}",
            snap.entries
        );

        *link.drop_after.borrow_mut() = None;
        let mut stored = store.latest_active(&dev.info).unwrap().unwrap();
        let u = apply::undo(&link, &mut stored, Some(&store), |_, _| {}).unwrap();
        assert!(u.failed.is_empty(), "{:?}", u.failed);
        assert_restored(&before, &dev.snapshot());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_dropped_stream_for_a_command_that_never_ran_undoes_cleanly() {
        // Same as above, but the device never got the command: the journaled
        // undo must find it already in place and skip it, not fail or flip it.
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let link = Flaky::new(&dev);
        *dev.fail_on.borrow_mut() = Some("disable com.google.android.youtube".into());
        let p = plan::build(&link, &desired(PROFILE), PlanOptions::default()).unwrap();
        let mut snap = Store::at("unused").create(&dev.info, "t").unwrap();
        // Make the simulated failure look like a dropped stream.
        struct Dropping<'a>(&'a Flaky<'a>);
        impl Target for Dropping<'_> {
            fn info(&self) -> Result<DeviceInfo> {
                self.0.info()
            }
            fn packages(&self) -> Result<PackageInventory> {
                self.0.packages()
            }
            fn settings(&self, ns: Namespace) -> Result<BTreeMap<String, String>> {
                self.0.settings(ns)
            }
            fn permissions(&self, pkg: &str) -> Result<Option<PkgPermissions>> {
                self.0.permissions(pkg)
            }
            fn appop(&self, pkg: &str, op: &str) -> Result<String> {
                self.0.appop(pkg, op)
            }
            fn role_holders(&self, role: &str) -> Result<Vec<String>> {
                self.0.role_holders(role)
            }
            fn night_mode(&self) -> Result<String> {
                self.0.night_mode()
            }
            fn power_whitelist(&self) -> Result<PowerWhitelist> {
                self.0.power_whitelist()
            }
            fn input_methods(&self) -> Result<InputMethods> {
                self.0.input_methods()
            }
            fn notifications(&self) -> Result<Notifications> {
                self.0.notifications()
            }
            fn device_config(&self, namespace: &str) -> Result<BTreeMap<String, String>> {
                self.0.device_config(namespace)
            }
            fn device_config_sync(&self) -> Result<String> {
                self.0.device_config_sync()
            }
            fn features(&self) -> Result<BTreeSet<String>> {
                self.0.features()
            }
            fn run(&self, action: &Action) -> Result<()> {
                self.0.run(action).map_err(|e| {
                    crate::adb::ConnectionLost::dropped(format!("{e:#}, then the stream broke"))
                })
            }
            fn install(&self, apks: &[Vec<u8>]) -> Result<()> {
                self.0.install(apks)
            }
        }
        let t = Dropping(&link);
        let r = apply::apply(&t, &FakeInstaller, &p, None, &mut snap, |_| {}).unwrap();
        assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
        assert!(
            !dev.snapshot()
                .disabled
                .contains("com.google.android.youtube")
        );
        assert!(
            snap.entries
                .iter()
                .any(|e| e.summary.contains("com.google.android.youtube:"))
        );
        *dev.fail_on.borrow_mut() = None;
        let u = apply::undo(&t, &mut snap, None, |_, _| {}).unwrap();
        assert!(u.failed.is_empty(), "{:?}", u.failed);
        assert!(snap.undone);
        assert_restored(&before, &dev.snapshot());
    }

    #[test]
    fn a_device_that_vanishes_mid_apply_stops_the_run_and_undoes_after_reconnecting() {
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let link = Flaky::new(&dev);
        let p = plan::build(&link, &desired(PROFILE), PlanOptions::default()).unwrap();
        assert!(p.changes.len() > 8, "{}", p.changes.len());
        link.runs_left.set(Some(5));
        let (store, dir) = temp_store("vanished");
        let mut snap = store.create(&dev.info, "test.toml").unwrap();
        let r = apply::apply(&link, &FakeInstaller, &p, Some(&store), &mut snap, |_| {}).unwrap();

        assert!(r.disconnected);
        assert_eq!(r.failed.len(), 1, "{:?}", r.failed);
        assert!(
            r.failed[0].1.contains("device disconnected"),
            "{:?}",
            r.failed
        );
        assert!(r.not_attempted > 0);
        assert_eq!(
            r.applied + r.failed.len() + r.not_attempted,
            p.changes.len()
        );
        // It stopped at the first sign instead of waiting on every change.
        assert_eq!(link.calls_while_gone.get(), 1);
        // Everything that happened is on disk.
        let stored = store.latest_active(&dev.info).unwrap().unwrap();
        assert_eq!(stored.entries.len(), snap.entries.len());
        assert!(!stored.entries.is_empty());

        // Undo while it's still gone: stops at once and loses nothing.
        let mut stored = store.latest_active(&dev.info).unwrap().unwrap();
        let n = stored.entries.len();
        let u = apply::undo(&link, &mut stored, Some(&store), |_, _| {}).unwrap();
        assert!(u.disconnected);
        assert_eq!(u.not_attempted, n - 1);
        assert_eq!(link.calls_while_gone.get(), 2);
        let kept = store.latest_active(&dev.info).unwrap().unwrap();
        assert_eq!(kept.entries.len(), n);

        // Plug it back in and undo again, as the message says.
        link.reconnect();
        let mut stored = store.latest_active(&dev.info).unwrap().unwrap();
        let u = apply::undo(&link, &mut stored, Some(&store), |_, _| {}).unwrap();
        assert!(u.failed.is_empty() && !u.disconnected, "{:?}", u.failed);
        assert_restored(&before, &dev.snapshot());
        assert!(store.latest_active(&dev.info).unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn finishing_an_interrupted_apply_then_undoing_both_runs() {
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let link = Flaky::new(&dev);
        let want = desired(PROFILE);
        let (store, dir) = temp_store("finish");

        let p = plan::build(&link, &want, PlanOptions::default()).unwrap();
        link.runs_left.set(Some(7));
        let mut first = store.create(&dev.info, "test.toml").unwrap();
        let r = apply::apply(&link, &FakeInstaller, &p, Some(&store), &mut first, |_| {}).unwrap();
        assert!(r.disconnected);

        // Reconnect, plan again (only what's left), apply the rest.
        link.reconnect();
        let rest = plan::build(&link, &want, PlanOptions::default()).unwrap();
        assert!(rest.changes.len() < p.changes.len());
        let mut second = store.create(&dev.info, "test.toml").unwrap();
        let r = apply::apply(
            &link,
            &FakeInstaller,
            &rest,
            Some(&store),
            &mut second,
            |_| {},
        )
        .unwrap();
        assert!(r.failed.is_empty() && !r.disconnected, "{:?}", r.failed);
        assert!(
            plan::build(&link, &want, PlanOptions::default())
                .unwrap()
                .is_clean()
        );

        // `droidstate undo` twice takes the device all the way back.
        for _ in 0..2 {
            let mut s = store.latest_active(&dev.info).unwrap().unwrap();
            let u = apply::undo(&link, &mut s, Some(&store), |_, _| {}).unwrap();
            assert!(u.failed.is_empty(), "{:?}", u.failed);
        }
        assert!(store.latest_active(&dev.info).unwrap().is_none());
        assert_restored(&before, &dev.snapshot());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_device_that_vanishes_mid_undo_keeps_the_rest_for_a_retry() {
        let dev = FakeDevice::new();
        let before = dev.snapshot();
        let link = Flaky::new(&dev);
        let p = plan::build(&link, &desired(PROFILE), PlanOptions::default()).unwrap();
        let (store, dir) = temp_store("undo-vanished");
        let mut snap = store.create(&dev.info, "test.toml").unwrap();
        let r = apply::apply(&link, &FakeInstaller, &p, Some(&store), &mut snap, |_| {}).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        let total = snap.entries.len();

        link.runs_left.set(Some(3));
        let mut stored = store.latest_active(&dev.info).unwrap().unwrap();
        let u = apply::undo(&link, &mut stored, Some(&store), |_, _| {}).unwrap();
        assert!(u.disconnected);
        assert_eq!(link.calls_while_gone.get(), 1);
        let left = store.latest_active(&dev.info).unwrap().unwrap();
        assert!(!left.undone);
        assert!(left.entries.len() < total && !left.entries.is_empty());
        assert_eq!(left.entries.len(), u.not_attempted + u.failed.len());

        link.reconnect();
        let mut stored = store.latest_active(&dev.info).unwrap().unwrap();
        let u = apply::undo(&link, &mut stored, Some(&store), |_, _| {}).unwrap();
        assert!(u.failed.is_empty(), "{:?}", u.failed);
        assert_restored(&before, &dev.snapshot());
        assert!(store.latest_active(&dev.info).unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }
}
