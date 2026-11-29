//! Human-readable plan output.

use crate::plan::{Change, Kind, Plan};
use anstyle::{AnsiColor, Style};
use std::fmt::Write;

pub const BOLD: Style = Style::new().bold();
pub const DIM: Style = Style::new().dimmed();
pub const GREEN: Style = AnsiColor::Green.on_default();
pub const RED: Style = AnsiColor::Red.on_default();
pub const YELLOW: Style = AnsiColor::Yellow.on_default();
pub const CYAN: Style = AnsiColor::Cyan.on_default();

pub fn paint(style: Style, text: &str) -> String {
    format!("{style}{text}{style:#}")
}

/// `+` for things appearing, `-` for things going away, `~` otherwise.
pub fn marker(c: &Change) -> (char, Style) {
    match (c.kind, c.to.as_str()) {
        (Kind::Install, _) => ('+', GREEN),
        (_, "removed" | "(unset)") => ('-', RED),
        (_, "enabled" | "granted") => ('+', GREEN),
        (_, "disabled" | "denied") => ('-', RED),
        _ => ('~', YELLOW),
    }
}

pub fn plan_text(plan: &Plan, sources: &[String]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} {}  {}",
        paint(BOLD, "droidstate"),
        plan.device.label(),
        paint(DIM, &plan.device.serial)
    );
    let _ = writeln!(
        out,
        "{}",
        paint(DIM, &format!("profile: {}", sources.join(" + ")))
    );

    let width = plan
        .changes
        .iter()
        .map(|c| c.subject.len())
        .max()
        .unwrap_or(0)
        .min(52);
    let mut last: Option<Kind> = None;
    for c in &plan.changes {
        if last != Some(c.kind) {
            let _ = writeln!(out, "\n  {}", paint(BOLD, c.kind.heading()));
            last = Some(c.kind);
        }
        let (m, style) = marker(c);
        let _ = writeln!(
            out,
            "    {} {:<width$}  {} {} {}",
            paint(style, &m.to_string()),
            c.subject,
            paint(DIM, &c.from),
            paint(DIM, "->"),
            paint(style, &c.to),
        );
        if let Some(w) = &c.warning {
            let _ = writeln!(out, "      {}", paint(YELLOW, &format!("! {w}")));
        }
    }
    if !plan.notes.is_empty() {
        let _ = writeln!(out, "\n  {}", paint(BOLD, "notes"));
        for n in &plan.notes {
            let _ = writeln!(out, "    {} {}", paint(DIM, "·"), paint(DIM, n));
        }
    }
    if !plan.blockers.is_empty() {
        let _ = writeln!(out, "\n  {}", paint(RED.bold(), "blocked"));
        for b in &plan.blockers {
            let _ = writeln!(out, "    {} {b}", paint(RED, "x"));
        }
    }
    let _ = writeln!(out);
    let _ = write!(out, "{}", summary(plan));
    out
}

pub fn summary(plan: &Plan) -> String {
    if !plan.blockers.is_empty() {
        let n = plan.blockers.len();
        return format!(
            "{} {n} problem{} must be fixed before anything is applied{}.
",
            paint(RED.bold(), "Blocked:"),
            if n == 1 { "" } else { "s" },
            if plan.changes.is_empty() {
                String::new()
            } else {
                format!(" ({} other change(s) waiting)", plan.changes.len())
            }
        );
    }
    if plan.changes.is_empty() {
        return format!(
            "{}\n",
            paint(GREEN, "No changes. The device matches the profile.")
        );
    }
    let mut counts: Vec<(Kind, usize)> = Vec::new();
    for c in &plan.changes {
        match counts.iter_mut().find(|(k, _)| *k == c.kind) {
            Some((_, n)) => *n += 1,
            None => counts.push((c.kind, 1)),
        }
    }
    let parts: Vec<String> = counts.iter().map(|(k, n)| k.count(*n)).collect();
    let n = plan.changes.len();
    format!(
        "{} {n} change{} ({})\n",
        paint(BOLD, "Plan:"),
        if n == 1 { "" } else { "s" },
        parts.join(", ")
    )
}
