use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use droidstate::adb::AdbServer;
use droidstate::android::{AdbTarget, Target};
use droidstate::apply::{self, Event};
use droidstate::config::{self, Desired};
use droidstate::fetch::NetInstaller;
use droidstate::plan::{self, PlanOptions};
use droidstate::profiles;
use droidstate::render::{self, BOLD, CYAN, DIM, GREEN, RED, YELLOW, paint};
use droidstate::snapshot::{Snapshot, Store};
use droidstate::{capture, compare};

mod fleet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const STARTER: &str = include_str!("../examples/starter.toml");

#[derive(Parser)]
#[command(
    name = "droidstate",
    version,
    about = "Declarative configuration for Android devices over ADB",
    long_about = "Describe a phone in droidstate.toml — packages to remove or disable, apps to \
                  install, settings, permissions, app-ops, default apps, feature flags and more \
                  — then plan, apply, detect drift and undo, on one device or many. No root \
                  needed.",
    after_help = "Start with `droidstate capture -o droidstate.toml` or `droidstate init`."
)]
struct Cli {
    /// Device serial (see `droidstate devices`). Defaults to $ANDROID_SERIAL or the only device.
    /// plan, apply, drift and undo take several: `-s A -s B` or `-s A,B`.
    #[arg(short, long, global = true, value_delimiter = ',')]
    serial: Vec<String>,

    /// Run plan, apply, drift or undo on every attached device.
    #[arg(long, global = true, conflicts_with = "serial")]
    all_devices: bool,

    /// Profile file.
    #[arg(short, long, global = true, default_value = "droidstate.toml")]
    file: PathBuf,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show what `apply` would change on the device.
    Plan {
        /// Print the plan as JSON.
        #[arg(long)]
        json: bool,
        /// Ignore device guards and the critical-package list.
        #[arg(long)]
        force: bool,
    },
    /// Make the device match the profile (shows the plan and asks first).
    Apply {
        /// Don't ask for confirmation.
        #[arg(short, long)]
        yes: bool,
        /// Ignore device guards and the critical-package list.
        #[arg(long)]
        force: bool,
    },
    /// Exit 0 if the device matches the profile, 2 if it drifted, 1 if the check was blocked.
    Drift {
        #[arg(long)]
        json: bool,
    },
    /// Undo the most recent apply on this device.
    Undo {
        /// List snapshots instead of undoing.
        #[arg(long)]
        list: bool,
        /// Undo this snapshot id instead of the latest.
        #[arg(long)]
        id: Option<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Write a profile describing the device as it is now.
    Capture {
        /// Output file (default: stdout).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Include every setting, not just the curated list.
        #[arg(long)]
        all_settings: bool,
        /// Look up installed apps on F-Droid and mark them "fdroid".
        #[arg(long)]
        fdroid: bool,
        /// For setting up other phones: no [device] guard, and apps are
        /// looked up on F-Droid (implies --fdroid).
        #[arg(long)]
        portable: bool,
        /// Overwrite the output file if it exists.
        #[arg(long)]
        overwrite: bool,
    },
    /// Show what differs between two devices, two profiles, or a device and
    /// a profile. Exit 0 if they match, 2 if they differ.
    #[command(
        after_help = "Each side is a profile file or a device serial; `device` (or leaving B \
                      out) means the device picked by --serial / $ANDROID_SERIAL.\n\n\
                      Examples:\n  \
                        droidstate compare old-phone.toml          # a capture vs this device\n  \
                        droidstate compare SERIAL1 SERIAL2         # two attached devices\n  \
                        droidstate compare work.toml home.toml     # two profiles"
    )]
    Compare {
        /// First side: a profile file, a device serial, or `device`.
        a: String,
        /// Second side (default: the selected device).
        b: Option<String>,
        /// Print the comparison as JSON.
        #[arg(long)]
        json: bool,
        /// Also list what only a device has when comparing it with a profile.
        #[arg(long)]
        all: bool,
        /// Compare every setting on devices, not just the curated list.
        #[arg(long)]
        all_settings: bool,
    },
    /// Check the profile for mistakes without touching a device.
    Validate,
    /// Write a commented starter droidstate.toml.
    Init {
        #[arg(long)]
        overwrite: bool,
    },
    /// List built-in profiles, or print one.
    Profiles { name: Option<String> },
    /// Show what's inside APK files: package, versions, SDK range, CPU
    /// architectures, required hardware and the signer to pin.
    Inspect {
        #[arg(required = true)]
        apks: Vec<PathBuf>,
    },
    /// List attached devices.
    Devices,
    /// Connect to a device over wireless debugging (`ip:port`).
    Connect { addr: String },
    /// Disconnect a wireless device.
    Disconnect { addr: String },
    /// Pair with a device for wireless debugging (Android 11+).
    Pair {
        /// The ip:port shown under "Pair device with pairing code".
        addr: String,
        /// The six-digit pairing code.
        code: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            anstream::eprintln!("{} {e:#}", paint(RED.bold(), "error:"));
            ExitCode::from(1)
        }
    }
}

fn load_profile(path: &Path) -> Result<Desired> {
    if !path.exists() {
        bail!(
            "{} not found. Create one with `droidstate init`, or `droidstate capture -o {}` \
             to start from your phone as it is.",
            path.display(),
            path.display()
        );
    }
    let d = config::load(path)?;
    if d.is_empty() {
        bail!("{} doesn't ask for anything yet", path.display());
    }
    Ok(d)
}

fn connect(serial: Option<&str>) -> Result<AdbTarget> {
    AdbTarget::select(AdbServer::from_env(), serial)
}

enum Operand {
    File(PathBuf, Box<Desired>),
    Device(AdbTarget),
}

/// A `compare` side: an existing file, `device`, or an attached serial.
fn operand(spec: Option<&str>, serial: Option<&str>) -> Result<Operand> {
    let spec = match spec {
        None | Some("device") => return Ok(Operand::Device(connect(serial)?)),
        Some(s) => s,
    };
    let path = Path::new(spec);
    if path.is_file() {
        let d = config::load(path)?;
        return Ok(Operand::File(path.to_path_buf(), Box::new(d)));
    }
    let attached = AdbServer::from_env()
        .devices()
        .map(|ds| ds.iter().any(|d| d.serial == spec))
        .unwrap_or(false);
    if attached {
        return Ok(Operand::Device(connect(Some(spec))?));
    }
    bail!("`{spec}` is neither a profile file nor an attached device (see `droidstate devices`)")
}

fn side(o: &Operand) -> Result<compare::Side<'_>> {
    Ok(match o {
        Operand::File(path, d) => {
            let label = if d.sources.len() > 1 {
                format!("{} ({})", path.display(), d.sources.join(" + "))
            } else {
                path.display().to_string()
            };
            compare::Side::profile((**d).clone(), label)
        }
        Operand::Device(t) => compare::Side::device(t)?,
    })
}

fn confirm(question: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("not running in a terminal; pass --yes to confirm");
    }
    anstream::print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// What one device's apply came to.
pub struct Applied {
    pub applied: usize,
    pub failed: usize,
    /// Changes still pending when the device was read again afterwards.
    pub pending: usize,
    pub verified: bool,
}

/// Apply a plan to a device (already confirmed), save its undo snapshot,
/// then read the device again to verify. Progress goes to `out`, either
/// straight to the terminal or into one device's buffer.
#[allow(clippy::too_many_arguments)]
fn apply_plan(
    target: &AdbTarget,
    desired: &Desired,
    plan: &plan::Plan,
    force: bool,
    installer: &NetInstaller,
    store: &Store,
    profile: &str,
    out: &mut dyn FnMut(String),
) -> Result<Applied> {
    let mut snap = store.create(&plan.device, profile)?;
    let report = apply::apply(target, installer, plan, Some(store), &mut snap, |ev| {
        match ev {
            Event::Start { change } if change.kind == plan::Kind::Install => out(format!(
                "  {} {}\n",
                paint(CYAN, "…"),
                paint(DIM, &format!("installing {}", change.subject))
            )),
            Event::Start { .. } => {}
            Event::Done { change, detail } => {
                // Installs report what actually happened instead.
                let what = match detail {
                    Some(d) => format!("installed {d}"),
                    None => format!("-> {}", change.to),
                };
                out(format!(
                    "  {} {} {}\n",
                    paint(GREEN, "✓"),
                    change.subject,
                    paint(DIM, &what)
                ));
            }
            Event::Failed { change, error } => out(format!(
                "  {} {}: {}\n",
                paint(RED, "✗"),
                change.subject,
                droidstate::android::error_summary(&error)
            )),
        }
    })?;
    if !snap.entries.is_empty() {
        out(format!(
            "\n{}\n",
            paint(
                DIM,
                &format!(
                    "Snapshot {} saved. `droidstate undo` reverts this run.",
                    snap.id
                )
            )
        ));
    }
    if !report.unpinned.is_empty() {
        out(format!(
            "\n{}\n",
            paint(
                DIM,
                "Pin these signers so a future install can't be swapped for someone else's APK:"
            )
        ));
        for (pkg, signer) in &report.unpinned {
            out(format!("    {}  cert = \"{signer}\"\n", paint(BOLD, pkg)));
        }
    }
    if report.disconnected {
        // Nothing to verify against: the device is gone.
        out(format!(
            "{}\n",
            paint(
                RED,
                &format!(
                    "The device disconnected and didn't come back. Applied {}, failed {}, \
                     not attempted {}.",
                    report.applied,
                    report.failed.len(),
                    report.not_attempted
                )
            )
        ));
        out(format!(
            "{}\n",
            paint(
                DIM,
                "Reconnect it, then run `droidstate apply` to finish, or `droidstate undo` \
                 to revert what was done."
            )
        ));
        return Ok(Applied {
            applied: report.applied,
            failed: report.failed.len(),
            pending: report.failed.len() + report.not_attempted,
            verified: false,
        });
    }
    // Verify: read the device again and see what didn't stick.
    let after = plan::build(target, desired, PlanOptions { force })?;
    if after.is_clean() {
        out(format!(
            "{}\n",
            paint(
                GREEN,
                &format!(
                    "Applied {} change(s). Verified: the device matches the profile.",
                    report.applied
                )
            )
        ));
    } else {
        out(format!(
            "{}\n",
            paint(
                YELLOW,
                &format!(
                    "Applied {}, failed {}. {} change(s) still pending:",
                    report.applied,
                    report.failed.len(),
                    after.changes.len()
                )
            )
        ));
        for c in &after.changes {
            out(format!(
                "    {} {}  {} -> {}\n",
                paint(YELLOW, "~"),
                c.subject,
                c.from,
                c.to
            ));
        }
    }
    Ok(Applied {
        applied: report.applied,
        failed: report.failed.len(),
        pending: after.changes.len(),
        verified: after.is_clean(),
    })
}

/// Revert a snapshot (already confirmed). Returns how many steps failed.
fn undo_snapshot(
    target: &AdbTarget,
    snap: &mut Snapshot,
    store: &Store,
    out: &mut dyn FnMut(String),
) -> Result<usize> {
    let report = apply::undo(target, snap, Some(store), |a, err| match err {
        None => out(format!("  {} {}\n", paint(GREEN, "✓"), a.describe())),
        Some(e) => out(format!(
            "  {} {}: {}\n",
            paint(RED, "✗"),
            a.describe(),
            droidstate::android::error_summary(e)
        )),
    })?;
    if report.disconnected {
        out(format!(
            "{}\n",
            paint(
                YELLOW,
                &format!(
                    "The device disconnected; {} change(s) are still to undo. Reconnect it \
                     and run `droidstate undo` again.",
                    snap.entries.len()
                )
            )
        ));
    } else if report.failed.is_empty() {
        out(format!("{}\n", paint(GREEN, "Reverted.")));
    } else {
        out(format!(
            "{}\n",
            paint(
                YELLOW,
                &format!(
                    "{} step(s) failed; run `droidstate undo` again to retry them.",
                    report.failed.len()
                )
            )
        ));
    }
    Ok(report.failed.len())
}

fn write_new(path: &Path, text: &str, overwrite: bool) -> Result<()> {
    if path.exists() && !overwrite {
        bail!("{} already exists (use --overwrite)", path.display());
    }
    std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
}

fn run(cli: Cli) -> Result<ExitCode> {
    if cli.all_devices || cli.serial.len() > 1 {
        let one = match &cli.cmd {
            Cmd::Capture { .. } => Some("capture"),
            Cmd::Compare { .. } => Some("compare"),
            _ => None,
        };
        if let Some(name) = one {
            bail!(
                "`{name}` works on one device; pick it with --serial (compare can name two \
                 devices: `droidstate compare SERIAL1 SERIAL2`)"
            );
        }
        if let Some(code) = fleet::run(&cli)? {
            return Ok(code);
        }
    }
    let serial = cli.serial.first().map(String::as_str);
    match cli.cmd {
        Cmd::Plan { json, force } => {
            let desired = load_profile(&cli.file)?;
            let target = connect(serial)?;
            let plan = plan::build(&target, &desired, PlanOptions { force })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else {
                anstream::print!("{}", render::plan_text(&plan, &desired.sources));
                if !plan.is_clean() && plan.blockers.is_empty() {
                    anstream::println!(
                        "{}",
                        paint(DIM, "Run `droidstate apply` to make these changes.")
                    );
                }
            }
            Ok(if plan.blockers.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }

        Cmd::Drift { json } => {
            let desired = load_profile(&cli.file)?;
            let target = connect(serial)?;
            let plan = plan::build(&target, &desired, PlanOptions::default())?;
            // 0 = in sync, 2 = drift, 1 = couldn't fully check (blocked).
            let code = if !plan.blockers.is_empty() {
                1
            } else if plan.is_clean() {
                0
            } else {
                2
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else if code == 0 {
                anstream::println!(
                    "{}",
                    paint(GREEN, "In sync: the device matches the profile.")
                );
            } else {
                anstream::print!("{}", render::plan_text(&plan, &desired.sources));
                if code == 2 {
                    anstream::println!("{}", paint(YELLOW, "Drift detected."));
                }
            }
            Ok(ExitCode::from(code))
        }

        Cmd::Apply { yes, force } => {
            let desired = load_profile(&cli.file)?;
            let target = connect(serial)?;
            let plan = plan::build(&target, &desired, PlanOptions { force })?;
            anstream::print!("{}", render::plan_text(&plan, &desired.sources));
            if !plan.blockers.is_empty() {
                bail!("the plan is blocked (see above); fix the profile or pass --force");
            }
            if plan.is_clean() {
                return Ok(ExitCode::SUCCESS);
            }
            if !yes && !confirm(&format!("\nApply to {}?", plan.device.label()))? {
                anstream::println!("Nothing changed.");
                return Ok(ExitCode::SUCCESS);
            }
            let store = Store::open_default()?;
            anstream::println!();
            let done = apply_plan(
                &target,
                &desired,
                &plan,
                force,
                &NetInstaller::new().force(force),
                &store,
                &cli.file.display().to_string(),
                &mut |s| anstream::print!("{s}"),
            )?;
            Ok(if done.verified {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }

        Cmd::Undo { list, id, yes } => {
            let target = connect(serial)?;
            let info = target.info()?;
            let store = Store::open_default()?;
            if list {
                let all = store.list(&info)?;
                if all.is_empty() {
                    anstream::println!("No snapshots for {}.", info.label());
                }
                for s in all.iter().rev() {
                    let state = if s.undone {
                        paint(DIM, "undone")
                    } else {
                        paint(GREEN, "active")
                    };
                    anstream::println!(
                        "{}  {}  {} change(s)  {}  {}",
                        paint(BOLD, &s.id),
                        s.created,
                        s.entries.len(),
                        state,
                        paint(DIM, &s.profile)
                    );
                }
                anstream::println!(
                    "{}",
                    paint(DIM, &format!("stored in {}", store.root().display()))
                );
                return Ok(ExitCode::SUCCESS);
            }
            let snap = match id {
                Some(id) => store
                    .list(&info)?
                    .into_iter()
                    .find(|s| s.id == id)
                    .with_context(|| format!("no snapshot `{id}` for this device"))?,
                None => match store.latest_active(&info)? {
                    Some(s) => s,
                    None => {
                        anstream::println!("Nothing to undo on {}.", info.label());
                        return Ok(ExitCode::SUCCESS);
                    }
                },
            };
            if snap.undone {
                anstream::println!("Snapshot {} was already undone.", snap.id);
                return Ok(ExitCode::SUCCESS);
            }
            anstream::println!(
                "{} {} ({}, {})",
                paint(BOLD, "Undo snapshot"),
                snap.id,
                snap.created,
                snap.profile
            );
            for (_, a) in snap.undo_actions() {
                anstream::println!("    {} {}", paint(YELLOW, "~"), a.describe());
            }
            if !yes && !confirm(&format!("\nRevert on {}?", info.label()))? {
                anstream::println!("Nothing changed.");
                return Ok(ExitCode::SUCCESS);
            }
            let mut snap = snap;
            let failed =
                undo_snapshot(&target, &mut snap, &store, &mut |s| anstream::print!("{s}"))?;
            Ok(if failed == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }

        Cmd::Capture {
            output,
            all_settings,
            fdroid,
            portable,
            overwrite,
        } => {
            let target = connect(serial)?;
            let installer = NetInstaller::new();
            let lookup = |p: &str| installer.on_fdroid(p);
            let text = capture::capture(
                &target,
                &capture::Options {
                    all_settings,
                    portable,
                    on_fdroid: if fdroid || portable {
                        Some(&lookup)
                    } else {
                        None
                    },
                },
            )?;
            match output {
                Some(path) => {
                    write_new(&path, &text, overwrite)?;
                    anstream::eprintln!(
                        "Wrote {}. Try `droidstate plan -f {}` next.",
                        path.display(),
                        path.display()
                    );
                }
                None => print!("{text}"),
            }
            Ok(ExitCode::SUCCESS)
        }

        Cmd::Compare {
            a,
            b,
            json,
            all,
            all_settings,
        } => {
            let (oa, ob) = (operand(Some(&a), serial)?, operand(b.as_deref(), serial)?);
            if let (Operand::Device(x), Operand::Device(y)) = (&oa, &ob)
                && x.serial() == y.serial()
            {
                bail!(
                    "both sides are device {}; name two devices, or a profile and a device",
                    x.serial()
                );
            }
            let sa = side(&oa)?;
            let sb = side(&ob)?;
            let c = compare::compare(&sa, &sb, all_settings)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&c)?);
            } else {
                anstream::print!("{}", compare::text(&c, all));
            }
            Ok(if c.is_same() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }

        Cmd::Validate => {
            let d = load_profile(&cli.file)?;
            let n = d.rule_count();
            anstream::println!(
                "{} {} ({} rule(s) from {})",
                paint(GREEN, "valid:"),
                cli.file.display(),
                n,
                d.sources.join(" + ")
            );
            Ok(ExitCode::SUCCESS)
        }

        Cmd::Init { overwrite } => {
            write_new(&cli.file, STARTER, overwrite)?;
            anstream::println!(
                "Wrote {}. Edit it, then run `droidstate plan`.",
                cli.file.display()
            );
            Ok(ExitCode::SUCCESS)
        }

        Cmd::Inspect { apks } => {
            for path in &apks {
                let bytes = std::fs::read(path)
                    .with_context(|| format!("cannot read {}", path.display()))?;
                let i =
                    droidstate::apk::inspect(&bytes).with_context(|| path.display().to_string())?;
                let row = |k: &str, v: String| {
                    anstream::println!("  {}  {v}", paint(DIM, &format!("{k:<10}")));
                };
                anstream::println!("{}", paint(BOLD, &path.display().to_string()));
                row("package", i.package.clone());
                if let Some(split) = &i.split {
                    row("split", split.clone());
                }
                row(
                    "version",
                    format!(
                        "{} (code {})",
                        i.version_name.as_deref().unwrap_or("?"),
                        i.version_code.map(|c| c.to_string()).unwrap_or("?".into())
                    ),
                );
                row(
                    "sdk",
                    format!(
                        "min {}{}",
                        i.min_sdk,
                        i.target_sdk
                            .map(|t| format!(", target {t}"))
                            .unwrap_or_default()
                    ),
                );
                row(
                    "abis",
                    if i.abis.is_empty() {
                        "none (runs on any CPU)".into()
                    } else {
                        i.abis.iter().cloned().collect::<Vec<_>>().join(", ")
                    },
                );
                if !i.required_features.is_empty() {
                    row(
                        "requires",
                        i.required_features
                            .iter()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
                match i.primary_signer() {
                    Some(s) => row("signer", s.to_string()),
                    None => row("signer", paint(YELLOW, "unsigned")),
                }
                if let Some(s) = i.primary_signer().filter(|_| i.split.is_none()) {
                    anstream::println!(
                        "\n  {}\n  \"{}\" = {{ apk = \"{}\", cert = \"{s}\" }}\n",
                        paint(DIM, "profile line:"),
                        i.package,
                        path.display().to_string().replace('\\', "/")
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Cmd::Profiles { name } => {
            match name {
                Some(n) => {
                    let n = n.strip_prefix("droidstate:").unwrap_or(&n);
                    let text =
                        profiles::get(n).with_context(|| format!("no built-in profile `{n}`"))?;
                    print!("{text}");
                }
                None => {
                    let w = profiles::ALL
                        .iter()
                        .map(|(n, _)| n.len())
                        .max()
                        .unwrap_or(0)
                        + 11;
                    for (n, text) in profiles::ALL {
                        anstream::println!(
                            "{}  {}",
                            paint(BOLD, &format!("{:<w$}", format!("droidstate:{n}"))),
                            profiles::description(text)
                        );
                    }
                    anstream::println!(
                        "\n{}",
                        paint(
                            DIM,
                            "Use one with `extends = [\"droidstate:<name>\"]` at the top of your profile."
                        )
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Cmd::Devices => {
            let server = AdbServer::from_env();
            let devices = server.devices()?;
            if devices.is_empty() {
                anstream::println!(
                    "No devices. Plug one in with USB debugging on, or `droidstate connect <ip:port>`."
                );
            }
            for d in devices {
                let state = match d.state.as_str() {
                    "device" => paint(GREEN, "ready"),
                    "unauthorized" => {
                        paint(YELLOW, "unauthorized (accept the prompt on the phone)")
                    }
                    other => paint(YELLOW, other),
                };
                anstream::println!(
                    "{:<24} {}  {}",
                    d.serial,
                    state,
                    paint(DIM, d.model.as_deref().unwrap_or(""))
                );
            }
            if let Ok(m) = server.mdns_services() {
                let lines: Vec<&str> = m.lines().filter(|l| !l.trim().is_empty()).collect();
                if !lines.is_empty() {
                    anstream::println!("\n{}", paint(BOLD, "wireless debugging (mDNS)"));
                    for l in lines {
                        anstream::println!("  {}", paint(DIM, l));
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Cmd::Connect { addr } => {
            let msg = AdbServer::from_env().connect_device(&addr)?;
            anstream::println!("{}", msg.trim());
            Ok(if msg.contains("connected to") {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }

        Cmd::Disconnect { addr } => {
            anstream::println!("{}", AdbServer::from_env().disconnect_device(&addr)?.trim());
            Ok(ExitCode::SUCCESS)
        }

        Cmd::Pair { addr, code } => {
            let msg = AdbServer::from_env().pair(&addr, &code)?;
            anstream::println!("{}", msg.trim());
            if msg.contains("Successfully paired") {
                anstream::println!(
                    "{}",
                    paint(
                        DIM,
                        "Now `droidstate connect <ip:port>` using the port shown on the Wireless debugging screen."
                    )
                );
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::from(1))
            }
        }
    }
}
