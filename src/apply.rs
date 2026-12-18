//! Executing a [`Plan`] and undoing a [`Snapshot`].

use crate::adb::Lost;
use crate::android::{Action, Target, component_matches};
use crate::fetch::Installer;
use crate::plan::{Change, Plan};
use crate::snapshot::{Entry, Snapshot, Store};
use anyhow::Result;

pub enum Event<'a> {
    Start {
        change: &'a Change,
    },
    Done {
        change: &'a Change,
        detail: Option<String>,
    },
    Failed {
        change: &'a Change,
        error: String,
    },
}

#[derive(Debug, Default)]
pub struct Report {
    pub applied: usize,
    pub failed: Vec<(String, String)>,
    /// The device disconnected and didn't come back, so the run stopped.
    /// Everything done before that is in the snapshot.
    pub disconnected: bool,
    /// Changes (apply) or snapshot entries (undo) never attempted because
    /// the device disconnected.
    pub not_attempted: usize,
    /// Apps installed without a signer pin: (package, signer SHA-256).
    pub unpinned: Vec<(String, String)>,
}

fn run_action(
    target: &dyn Target,
    installer: &dyn Installer,
    a: &Action,
    report: &mut Report,
) -> Result<Option<String>> {
    match a {
        Action::InstallApk {
            package,
            source,
            cert,
        } => {
            let done = installer.install(target, package, source, cert.as_deref())?;
            if !done.pinned
                && let Some(signer) = &done.signer
            {
                report.unpinned.push((package.clone(), signer.clone()));
            }
            let signer = match (&done.signer, done.pinned) {
                (Some(s), true) => format!(", signer {}… pinned ✓", &s[..12]),
                (Some(s), false) => format!(", signer {}…", &s[..12]),
                (None, _) => String::new(),
            };
            Ok(Some(format!("{}{signer}", done.summary)))
        }
        Action::AddRoleHolder { role, package } => target.run(a).map(|()| None).map_err(|e| {
            e.context(format!(
                "Android refused to make {package} the {} app; it may not qualify for that role",
                crate::android::role_alias(role)
            ))
        }),
        Action::SetKeyboard { ime } => {
            // Use the device's own id for the input method (`ime` takes
            // nothing else). A keyboard installed moments ago can take a
            // moment to be registered, so look a few times.
            let mut tries = 0;
            let found = loop {
                let found: Vec<String> = target
                    .input_methods()?
                    .available
                    .into_iter()
                    .filter(|c| crate::android::component_matches(ime, c))
                    .collect();
                tries += 1;
                if !found.is_empty() || tries >= 10 {
                    break found;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            };
            let pkg = crate::android::component_package(ime);
            match found.as_slice() {
                [one] => target.run(&Action::SetKeyboard { ime: one.clone() })?,
                [] if ime.contains('/') => {
                    anyhow::bail!("no input method {ime} on this device")
                }
                [] => anyhow::bail!("{pkg} is not a keyboard (it has no input method)"),
                [first, ..] => anyhow::bail!(
                    "{pkg} has several input methods; name one in the profile as `{}`",
                    crate::android::short_component(first)
                ),
            }
            Ok(None)
        }
        Action::AllowListener { component } if !component.contains('/') => {
            let comps: Vec<String> = target
                .notifications()?
                .listener_services
                .into_iter()
                .filter(|c| crate::android::component_package(c) == component)
                .collect();
            if comps.is_empty() {
                anyhow::bail!("{component} doesn't ask for notification access");
            }
            for c in comps {
                target.run(&Action::AllowListener { component: c })?;
            }
            Ok(None)
        }
        other => target.run(other).map(|()| None),
    }
}

/// Apply every change in order. A failing change doesn't stop the others;
/// each change's undo is journaled as soon as any of its actions ran, or
/// might have: when the connection drops mid-command. Undo checks each step
/// against the device first, so journaling a change that never took effect
/// is harmless, while missing one that did would leave it unrevertable.
///
/// If the device disconnects and doesn't come back (the adb layer has
/// already waited for it), the run stops instead of failing every remaining
/// change one wait at a time.
pub fn apply(
    target: &dyn Target,
    installer: &dyn Installer,
    plan: &Plan,
    store: Option<&Store>,
    snapshot: &mut Snapshot,
    mut on: impl FnMut(Event),
) -> Result<Report> {
    let mut report = Report::default();
    // Packages whose install failed: later changes to them are skipped
    // with a clear reason instead of failing with a confusing one.
    let mut failed_installs: Vec<String> = Vec::new();
    for (n, change) in plan.changes.iter().enumerate() {
        if report.disconnected {
            report.not_attempted = plan.changes.len() - n;
            break;
        }
        if let Some(pkg) = change.actions.iter().find_map(|a| {
            a.target_package()
                .filter(|p| failed_installs.iter().any(|f| f == p))
        }) {
            let error = format!("skipped: installing {pkg} failed");
            report.failed.push((change.subject.clone(), error.clone()));
            on(Event::Failed { change, error });
            continue;
        }
        on(Event::Start { change });
        let mut ran = 0;
        let mut maybe_ran = false;
        let mut detail = None;
        let mut error = None;
        for a in &change.actions {
            match run_action(target, installer, a, &mut report) {
                Ok(d) => {
                    ran += 1;
                    detail = detail.or(d);
                }
                Err(e) => {
                    match crate::adb::connection_lost(&e) {
                        Some(Lost::Dropped) => maybe_ran = true,
                        Some(Lost::Gone) => report.disconnected = true,
                        None => {}
                    }
                    error = Some(format!("{e:#}"));
                    break;
                }
            }
        }
        if (ran > 0 || maybe_ran) && !change.undo.is_empty() {
            snapshot.entries.push(Entry {
                summary: format!(
                    "{} {}: {} -> {}",
                    change.kind.heading(),
                    change.subject,
                    change.from,
                    change.to
                ),
                undo: change.undo.clone(),
            });
            if let Some(store) = store {
                store.save(snapshot)?;
            }
        }
        match error {
            None => {
                report.applied += 1;
                on(Event::Done { change, detail });
            }
            Some(e) => {
                if let Some(Action::InstallApk { package, .. }) = change.actions.first() {
                    failed_installs.push(package.clone());
                }
                report.failed.push((change.subject.clone(), e.clone()));
                on(Event::Failed { change, error: e });
            }
        }
    }
    Ok(report)
}

/// Is this action's effect already in place? Lets undo skip steps that
/// something else (another snapshot, the user, an OTA) already reverted.
pub fn satisfied(target: &dyn Target, a: &Action) -> Result<bool> {
    use crate::android::PkgState::*;
    let pkg_state = |p: &str| target.packages().map(|inv| inv.state(p));
    Ok(match a {
        Action::RemoveForUser { package } | Action::Uninstall { package } => {
            matches!(pkg_state(package)?, Removed | Absent)
        }
        Action::RestoreForUser { package } => matches!(pkg_state(package)?, Enabled | Disabled),
        Action::Disable { package } => pkg_state(package)? == Disabled,
        Action::Enable { package } => pkg_state(package)? == Enabled,
        Action::InstallApk { .. } => false,
        Action::PutSetting {
            namespace,
            key,
            value,
        } => target
            .settings(*namespace)?
            .get(key)
            .is_some_and(|v| crate::config::same_setting(v, value)),
        Action::DeleteSetting { namespace, key } => !target.settings(*namespace)?.contains_key(key),
        Action::Grant {
            package,
            permission,
        } => target
            .permissions(package)?
            .is_some_and(|p| p.is_granted(permission)),
        Action::Revoke {
            package,
            permission,
        } => target
            .permissions(package)?
            .is_none_or(|p| !p.is_granted(permission)),
        Action::SetAppop { package, op, mode } => &target.appop(package, op)? == mode,
        Action::AddRoleHolder { role, package } => {
            target.role_holders(role)?.iter().any(|h| h == package)
        }
        Action::RemoveRoleHolder { role, package } => {
            !target.role_holders(role)?.iter().any(|h| h == package)
        }
        Action::SetNightMode { mode } => &target.night_mode()? == mode,
        Action::BatteryUnrestrict { package } => target.power_whitelist()?.contains(package),
        Action::BatteryOptimize { package } => !target.power_whitelist()?.user.contains(package),
        Action::SetKeyboard { ime } => target
            .input_methods()?
            .default
            .is_some_and(|d| component_matches(ime, &d)),
        Action::DisableKeyboard { ime } => !target
            .input_methods()?
            .enabled
            .iter()
            .any(|e| component_matches(ime, e)),
        Action::SetDnd { mode } => &target.notifications()?.dnd == mode,
        Action::AllowListener { component } => target
            .notifications()?
            .listeners
            .iter()
            .any(|l| component_matches(component, l)),
        Action::DisallowListener { component } => !target
            .notifications()?
            .listeners
            .iter()
            .any(|l| component_matches(component, l)),
        Action::AllowDndAccess { package } => target.notifications()?.dnd_access.contains(package),
        Action::DisallowDndAccess { package } => {
            !target.notifications()?.dnd_access.contains(package)
        }
        Action::PutDeviceConfig {
            namespace,
            key,
            value,
        } => target
            .device_config(namespace)?
            .get(key)
            .is_some_and(|v| crate::android::same_device_config(v, value)),
        Action::DeleteDeviceConfig { namespace, key } => {
            !target.device_config(namespace)?.contains_key(key)
        }
        Action::SetDeviceConfigSync { mode } => &target.device_config_sync()? == mode,
        Action::SetQsTiles { tiles } => target
            .settings(crate::android::Namespace::Secure)?
            .get(crate::android::QS_TILES_SETTING)
            .is_some_and(|v| crate::android::parse_tiles(v) == *tiles),
    })
}

/// Run a snapshot's undo actions, newest change first. Steps whose effect is
/// already in place are skipped. Entries that undo cleanly are dropped from
/// the snapshot; failures stay so a re-run can retry them. If the device
/// disconnects and doesn't come back, undo stops and keeps every entry it
/// didn't finish.
pub fn undo(
    target: &dyn Target,
    snapshot: &mut Snapshot,
    store: Option<&Store>,
    mut on: impl FnMut(&Action, Option<&str>),
) -> Result<Report> {
    let mut report = Report::default();
    let mut failed_entries = Vec::new();
    for (i, entry) in snapshot.entries.iter().enumerate().rev() {
        if report.disconnected {
            failed_entries.push(i);
            report.not_attempted += 1;
            continue;
        }
        let mut ok = true;
        for a in &entry.undo {
            let in_place = match satisfied(target, a) {
                Ok(yes) => Ok(yes),
                Err(e) if crate::adb::connection_lost(&e) == Some(Lost::Gone) => Err(e),
                // A read that failed for another reason: just try the step.
                Err(_) => Ok(false),
            };
            let result = match in_place {
                Ok(true) => {
                    on(a, None);
                    continue;
                }
                Ok(false) => target.run(a),
                Err(e) => Err(e),
            };
            match result {
                Ok(()) => on(a, None),
                Err(e) => {
                    if crate::adb::connection_lost(&e) == Some(Lost::Gone) {
                        report.disconnected = true;
                    }
                    let msg = format!("{e:#}");
                    on(a, Some(&msg));
                    report.failed.push((a.describe(), msg));
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            report.applied += 1;
        } else {
            failed_entries.push(i);
        }
    }
    let kept: Vec<Entry> = snapshot
        .entries
        .iter()
        .enumerate()
        .filter(|(i, _)| failed_entries.contains(i))
        .map(|(_, e)| e.clone())
        .collect();
    snapshot.entries = kept;
    snapshot.undone = snapshot.entries.is_empty();
    if let Some(store) = store {
        store.save(snapshot)?;
    }
    Ok(report)
}
