//! An in-memory Android that follows the same rules as the real commands
//! (verified against an API 35 emulator), for end-to-end tests of
//! plan → apply → drift → undo without hardware.

use crate::android::{
    Action, DeviceInfo, Namespace, PackageInventory, PkgPermissions, PowerWhitelist, Source, Target,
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
        Self {
            info: DeviceInfo {
                serial: "fake-1".into(),
                hardware_serial: "FAKE0001".into(),
                manufacturer: "samsung".into(),
                model: "SM-TEST".into(),
                sdk: 35,
                release: "15".into(),
                abis: vec!["x86_64".into(), "arm64-v8a".into()],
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
                .any(|n| n.contains("left 3 essential package(s) alone")),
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
}
