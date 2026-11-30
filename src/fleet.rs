//! `plan`, `apply`, `drift` and `undo` on several devices at once, for a
//! family's phones or a shelf of test devices: `--all-devices`, or more than
//! one `--serial`. Part of the command-line binary, not the library.
//!
//! Every device is read in parallel and its plan shown, then one question
//! covers them all. Devices whose plan is blocked (a `[device]` guard that
//! doesn't fit, say) are skipped rather than stopping the others. Each
//! device gets its own undo snapshot, exactly as if it had been run alone.

use crate::{Cli, Cmd, apply_plan, confirm, load_profile, undo_snapshot};
use anyhow::{Result, bail};
use droidstate::adb::AdbServer;
use droidstate::android::{AdbTarget, Target, parallel_map};
use droidstate::config::Desired;
use droidstate::fetch::NetInstaller;
use droidstate::plan::{self, Plan, PlanOptions};
use droidstate::render::{self, BOLD, DIM, GREEN, RED, YELLOW, paint};
use droidstate::snapshot::{Snapshot, Store};
use serde::Serialize;
use std::process::ExitCode;
use std::sync::Mutex;

/// A device the command was asked to run on, reachable or not.
struct Device {
    serial: String,
    target: Result<AdbTarget>,
}

/// How many devices to work on at once (`DROIDSTATE_DEVICES`, default 8).
/// Each one already runs a few adb streams of its own.
fn workers() -> usize {
    std::env::var("DROIDSTATE_DEVICES")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n: &usize| *n >= 1)
        .unwrap_or(8)
        .min(64)
}

fn devices(cli: &Cli) -> Result<Vec<Device>> {
    let server = AdbServer::from_env();
    let serials: Vec<String> = if cli.all_devices {
        let all = server.devices()?;
        if all.is_empty() {
            bail!(
                "no Android devices found. Plug them in with USB debugging on, or use \
                 `droidstate connect <ip:port>` for wireless debugging."
            );
        }
        all.into_iter().map(|d| d.serial).collect()
    } else {
        let mut v: Vec<String> = Vec::new();
        for s in &cli.serial {
            if !v.contains(s) {
                v.push(s.clone());
            }
        }
        v
    };
    Ok(serials
        .into_iter()
        .map(|serial| Device {
            target: AdbTarget::select(server.clone(), Some(&serial)),
            serial,
        })
        .collect())
}

/// Handle a multi-device command; `None` for commands that don't take devices.
pub fn run(cli: &Cli) -> Result<Option<ExitCode>> {
    Ok(Some(match &cli.cmd {
        Cmd::Plan { json, force } => check(cli, *json, PlanOptions { force: *force }, false)?,
        Cmd::Drift { json } => check(cli, *json, PlanOptions::default(), true)?,
        Cmd::Apply { yes, force } => apply(cli, *yes, *force)?,
        Cmd::Undo { list, id, yes } => {
            if id.is_some() {
                bail!("--id names one snapshot on one device; pick the device with --serial");
            }
            undo(cli, *list, *yes)?
        }
        _ => return Ok(None),
    }))
}

// ------------------------------------------------------------------ output

enum Status {
    Unreachable(String),
    Blocked(usize),
    Changes(usize),
    InSync,
}

impl Status {
    fn of(r: &Result<Plan>) -> Self {
        match r {
            Err(e) => Status::Unreachable(format!("{e:#}")),
            Ok(p) if !p.blockers.is_empty() => Status::Blocked(p.blockers.len()),
            Ok(p) if !p.is_clean() => Status::Changes(p.changes.len()),
            Ok(_) => Status::InSync,
        }
    }

    fn text(&self, drift: bool) -> String {
        match self {
            Status::Unreachable(e) => paint(RED, &format!("error: {}", first_line(e))),
            Status::Blocked(n) => paint(RED, &format!("blocked: {n} problem(s)")),
            Status::Changes(n) if drift => paint(YELLOW, &format!("drifted: {n} change(s)")),
            Status::Changes(n) => paint(YELLOW, &format!("{n} change(s)")),
            Status::InSync => paint(GREEN, "in sync"),
        }
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn header(serial: &str, label: Option<&str>) -> String {
    match label {
        Some(l) => format!(
            "{} {}\n",
            paint(BOLD, &format!("── {l}")),
            paint(DIM, serial)
        ),
        None => format!("{}\n", paint(BOLD, &format!("── {serial}"))),
    }
}

/// One line per device: serial, model, outcome.
fn table(rows: &[(String, String, String)]) -> String {
    let w0 = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
    let w1 = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for (serial, label, status) in rows {
        let pad = w1 - label.chars().count();
        out.push_str(&format!(
            "  {serial:<w0$}  {}{}  {status}\n",
            paint(DIM, label),
            " ".repeat(pad)
        ));
    }
    out
}

fn label_of(r: &Result<Plan>) -> String {
    r.as_ref().map(|p| p.device.label()).unwrap_or_default()
}

#[derive(Serialize)]
struct JsonDevice<'a> {
    serial: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<&'a Plan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn plan_all(devs: &[Device], desired: &Desired, opts: PlanOptions) -> Vec<Result<Plan>> {
    let plans = parallel_map(devs, workers(), |d| match &d.target {
        Ok(t) => plan::build(t, desired, opts),
        Err(e) => Err(anyhow::anyhow!("{e:#}")),
    });
    let keys: Vec<Option<String>> = plans
        .iter()
        .map(|p| p.as_ref().ok().map(|p| p.device.storage_key()))
        .collect();
    plans
        .into_iter()
        .enumerate()
        .map(|(i, p)| match same_device_as(devs, &keys, i) {
            Some(first) => Err(anyhow::anyhow!("same phone as {first}, skipped")),
            None => p,
        })
        .collect()
}

/// A phone attached over USB and Wi-Fi at once shows up twice; it must be
/// worked on once. Returns the serial it was first seen under.
fn same_device_as<'a>(devs: &'a [Device], keys: &[Option<String>], i: usize) -> Option<&'a str> {
    let key = keys[i].as_ref()?;
    let first = keys.iter().position(|k| k.as_ref() == Some(key))?;
    (first < i).then(|| devs[first].serial.as_str())
}

// ------------------------------------------------------------ plan / drift

/// `plan` (exit 1 if any device is blocked or unreachable) and `drift`
/// (that, else 2 if any device drifted, else 0).
fn check(cli: &Cli, json: bool, opts: PlanOptions, drift: bool) -> Result<ExitCode> {
    let desired = load_profile(&cli.file)?;
    let devs = devices(cli)?;
    let plans = plan_all(&devs, &desired, opts);
    let statuses: Vec<Status> = plans.iter().map(Status::of).collect();
    let bad = statuses
        .iter()
        .any(|s| matches!(s, Status::Unreachable(_) | Status::Blocked(_)));
    let changed = statuses.iter().any(|s| matches!(s, Status::Changes(_)));
    let code = if bad {
        1
    } else if drift && changed {
        2
    } else {
        0
    };

    if json {
        let out: Vec<JsonDevice> = devs
            .iter()
            .zip(&plans)
            .map(|(d, p)| JsonDevice {
                serial: &d.serial,
                plan: p.as_ref().ok(),
                error: p.as_ref().err().map(|e| format!("{e:#}")),
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(ExitCode::from(code));
    }

    for (d, p) in devs.iter().zip(&plans) {
        match p {
            // `drift` only details the devices that need attention.
            Ok(p) if drift && p.is_clean() && p.blockers.is_empty() => {}
            Ok(p) => {
                anstream::print!(
                    "{}{}\n",
                    header(&d.serial, None),
                    render::plan_text(p, &desired.sources)
                );
            }
            Err(e) => anstream::print!(
                "{}  {} {e:#}\n\n",
                header(&d.serial, None),
                paint(RED, "error:")
            ),
        }
    }
    let rows: Vec<(String, String, String)> = devs
        .iter()
        .zip(&plans)
        .zip(&statuses)
        .map(|((d, p), s)| (d.serial.clone(), label_of(p), s.text(drift)))
        .collect();
    anstream::print!("{}", table(&rows));
    let n = |f: fn(&Status) -> bool| statuses.iter().filter(|s| f(s)).count();
    anstream::println!(
        "\n{} {} device(s): {} {}, {} in sync, {} blocked, {} unreachable",
        paint(BOLD, if drift { "Drift:" } else { "Plan:" }),
        devs.len(),
        n(|s| matches!(s, Status::Changes(_))),
        if drift { "drifted" } else { "with changes" },
        n(|s| matches!(s, Status::InSync)),
        n(|s| matches!(s, Status::Blocked(_))),
        n(|s| matches!(s, Status::Unreachable(_))),
    );
    Ok(ExitCode::from(code))
}

// ------------------------------------------------------------------- apply

fn apply(cli: &Cli, yes: bool, force: bool) -> Result<ExitCode> {
    let desired = load_profile(&cli.file)?;
    let devs = devices(cli)?;
    let plans = plan_all(&devs, &desired, PlanOptions { force });
    let statuses: Vec<Status> = plans.iter().map(Status::of).collect();

    for (d, p) in devs.iter().zip(&plans) {
        match p {
            Ok(p) if p.is_clean() && p.blockers.is_empty() => {}
            Ok(p) => anstream::print!(
                "{}{}\n",
                header(&d.serial, None),
                render::plan_text(p, &desired.sources)
            ),
            Err(e) => anstream::print!(
                "{}  {} {e:#}\n\n",
                header(&d.serial, None),
                paint(RED, "error:")
            ),
        }
    }
    let rows: Vec<(String, String, String)> = devs
        .iter()
        .zip(&plans)
        .zip(&statuses)
        .map(|((d, p), s)| (d.serial.clone(), label_of(p), s.text(false)))
        .collect();
    anstream::print!("{}", table(&rows));

    // Devices with something to do and nothing blocking it.
    let ready: Vec<(usize, &AdbTarget, &Plan)> = devs
        .iter()
        .zip(&plans)
        .enumerate()
        .filter_map(|(i, (d, p))| match (&d.target, p) {
            (Ok(t), Ok(p)) if p.blockers.is_empty() && !p.is_clean() => Some((i, t, p)),
            _ => None,
        })
        .collect();
    let skipped = statuses
        .iter()
        .filter(|s| matches!(s, Status::Unreachable(_) | Status::Blocked(_)))
        .count();
    if ready.is_empty() {
        anstream::println!(
            "\n{}",
            if skipped == 0 {
                paint(GREEN, "Every device matches the profile.")
            } else {
                paint(
                    YELLOW,
                    "Nothing to apply on the devices that could be checked.",
                )
            }
        );
        return Ok(ExitCode::from(u8::from(skipped > 0)));
    }
    let question = format!(
        "\nApply to {} device(s){}?",
        ready.len(),
        if skipped > 0 {
            format!(" (skipping {skipped} blocked or unreachable)")
        } else {
            String::new()
        }
    );
    if !yes && !confirm(&question)? {
        anstream::println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }

    let store = Store::open_default()?;
    // One installer for every device: each APK is downloaded once.
    let installer = NetInstaller::new().force(force).quiet(true);
    let profile = cli.file.display().to_string();
    let print = Mutex::new(());
    anstream::println!(
        "\n{}",
        paint(DIM, &format!("Applying to {} device(s)…", ready.len()))
    );
    let results = parallel_map(&ready, workers(), |(i, t, p)| {
        let mut buf = header(&devs[*i].serial, Some(&p.device.label()));
        let r = apply_plan(
            t,
            &desired,
            p,
            force,
            &installer,
            &store,
            &profile,
            &mut |s| buf.push_str(&s),
        );
        if let Err(e) = &r {
            buf.push_str(&format!("  {} {e:#}\n", paint(RED, "error:")));
        }
        // Each device's whole report at once, as soon as it is done.
        let _turn = print.lock().unwrap();
        anstream::print!("\n{buf}");
        r.map_err(|e| format!("{e:#}"))
    });

    let mut rows: Vec<(String, String, String)> = Vec::new();
    let mut all_ok = skipped == 0;
    for (i, (d, p)) in devs.iter().zip(&plans).enumerate() {
        let status = match ready.iter().position(|(j, _, _)| *j == i) {
            Some(k) => match &results[k] {
                Ok(a) if a.verified => paint(GREEN, &format!("applied {}, verified", a.applied)),
                Ok(a) => {
                    all_ok = false;
                    paint(
                        YELLOW,
                        &format!(
                            "applied {}, failed {}, {} still pending",
                            a.applied, a.failed, a.pending
                        ),
                    )
                }
                Err(e) => {
                    all_ok = false;
                    paint(RED, &format!("error: {}", first_line(e)))
                }
            },
            None => match &statuses[i] {
                Status::InSync => paint(GREEN, "in sync"),
                s => paint(DIM, "skipped, ") + &s.text(false),
            },
        };
        rows.push((d.serial.clone(), label_of(p), status));
    }
    anstream::print!("\n{}", table(&rows));
    let verified = results
        .iter()
        .filter(|r| r.as_ref().is_ok_and(|a| a.verified))
        .count();
    anstream::println!(
        "\n{} {verified} of {} device(s) verified{}",
        paint(BOLD, "Applied:"),
        ready.len(),
        if skipped > 0 {
            format!(", {skipped} skipped")
        } else {
            String::new()
        }
    );
    Ok(if all_ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

// -------------------------------------------------------------------- undo

fn undo(cli: &Cli, list: bool, yes: bool) -> Result<ExitCode> {
    let devs = devices(cli)?;
    let store = Store::open_default()?;
    // (label, snapshots) per device.
    let read: Vec<Result<(String, String, Vec<Snapshot>)>> =
        parallel_map(&devs, workers(), |d| match &d.target {
            Ok(t) => {
                let info = t.info()?;
                Ok((info.storage_key(), info.label(), store.list(&info)?))
            }
            Err(e) => Err(anyhow::anyhow!("{e:#}")),
        });
    let keys: Vec<Option<String>> = read
        .iter()
        .map(|r| r.as_ref().ok().map(|(k, _, _)| k.clone()))
        .collect();
    let found: Vec<Result<(String, Vec<Snapshot>)>> = read
        .into_iter()
        .enumerate()
        .map(|(i, r)| match same_device_as(&devs, &keys, i) {
            Some(first) => Err(anyhow::anyhow!("same phone as {first}, skipped")),
            None => r.map(|(_, label, snaps)| (label, snaps)),
        })
        .collect();

    if list {
        for (d, f) in devs.iter().zip(&found) {
            match f {
                Ok((label, snaps)) => {
                    anstream::print!("{}", header(&d.serial, Some(label)));
                    if snaps.is_empty() {
                        anstream::println!("  {}", paint(DIM, "no snapshots"));
                    }
                    for s in snaps.iter().rev() {
                        anstream::println!(
                            "  {}  {}  {} change(s)  {}  {}",
                            paint(BOLD, &s.id),
                            s.created,
                            s.entries.len(),
                            if s.undone {
                                paint(DIM, "undone")
                            } else {
                                paint(GREEN, "active")
                            },
                            paint(DIM, &s.profile)
                        );
                    }
                }
                Err(e) => anstream::print!(
                    "{}  {} {e:#}\n",
                    header(&d.serial, None),
                    paint(RED, "error:")
                ),
            }
        }
        anstream::println!(
            "{}",
            paint(DIM, &format!("stored in {}", store.root().display()))
        );
        return Ok(ExitCode::SUCCESS);
    }

    let mut todo: Vec<(usize, &AdbTarget, Snapshot)> = Vec::new();
    let mut unreachable = 0;
    for (i, (d, f)) in devs.iter().zip(&found).enumerate() {
        match (f, &d.target) {
            (Ok((label, snaps)), Ok(t)) => {
                let Some(s) = snaps
                    .iter()
                    .rev()
                    .find(|s| !s.undone && !s.entries.is_empty())
                else {
                    anstream::print!(
                        "{}  {}\n",
                        header(&d.serial, Some(label)),
                        paint(DIM, "nothing to undo")
                    );
                    continue;
                };
                anstream::print!(
                    "{}  {} {} ({}, {})\n",
                    header(&d.serial, Some(label)),
                    paint(BOLD, "Undo snapshot"),
                    s.id,
                    s.created,
                    s.profile
                );
                for (_, a) in s.undo_actions() {
                    anstream::println!("    {} {}", paint(YELLOW, "~"), a.describe());
                }
                todo.push((i, t, s.clone()));
            }
            (Err(e), _) | (_, Err(e)) => {
                unreachable += 1;
                anstream::print!(
                    "{}  {} {e:#}\n",
                    header(&d.serial, None),
                    paint(RED, "error:")
                );
            }
        }
    }
    if todo.is_empty() {
        anstream::println!("\nNothing to undo.");
        return Ok(ExitCode::from(u8::from(unreachable > 0)));
    }
    if !yes && !confirm(&format!("\nRevert on {} device(s)?", todo.len()))? {
        anstream::println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }
    let print = Mutex::new(());
    let failed: Vec<Result<usize, String>> = parallel_map(&todo, workers(), |(i, t, s)| {
        let mut snap = s.clone();
        let mut buf = header(&devs[*i].serial, None);
        let r = undo_snapshot(t, &mut snap, &store, &mut |line| buf.push_str(&line));
        if let Err(e) = &r {
            buf.push_str(&format!("  {} {e:#}\n", paint(RED, "error:")));
        }
        let _turn = print.lock().unwrap();
        anstream::print!("\n{buf}");
        r.map_err(|e| format!("{e:#}"))
    });
    let ok = failed.iter().all(|r| matches!(r, Ok(0)));
    anstream::println!(
        "\n{} {} of {} device(s) reverted",
        paint(BOLD, "Undo:"),
        failed.iter().filter(|r| matches!(r, Ok(0))).count(),
        todo.len()
    );
    Ok(if ok && unreachable == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}
