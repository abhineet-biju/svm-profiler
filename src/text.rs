use std::{borrow::Cow, collections::BTreeMap, fmt::Write as _};

use anyhow::{Context, Result};
use svm_profiler::{
    diff,
    profile::{Invocation, Profile},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

mod detail;
pub(super) use detail::guest_site;
pub(super) use svm_profiler::view::{program_name, signed_units, units};

pub(super) fn safe_line(text: &str) -> Cow<'_, str> {
    if !text.chars().any(char::is_control) {
        return Cow::Borrowed(text);
    }
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            safe.extend(c.escape_default());
        } else {
            safe.push(c);
        }
    }
    Cow::Owned(safe)
}

pub(super) fn format_percent(part: u64, total: u64) -> String {
    if total == 0 {
        return "—".into();
    }
    let tenths = (u128::from(part) * 1_000 + u128::from(total) / 2) / u128::from(total);
    format!("{}.{}%", tenths / 10, tenths % 10)
}

pub(super) fn format_signed_percent(delta: i128, base: u64) -> Option<String> {
    if base == 0 {
        return None;
    }
    let sign = if delta < 0 { '-' } else { '+' };
    let tenths = (delta.unsigned_abs() * 1_000 + u128::from(base) / 2) / u128::from(base);
    Some(format!("{sign}{}.{}%", tenths / 10, tenths % 10))
}

/// Truncate `text` to at most `max_width` terminal columns (with `…`) and pad with spaces
/// to exact `max_width` display columns.
fn write_fitted_column(out: &mut String, text: &str, max_width: usize) {
    let width = text.width();
    if width <= max_width {
        out.push_str(text);
        for _ in 0..(max_width - width) {
            out.push(' ');
        }
        return;
    }
    let target = max_width.saturating_sub(1);
    let mut used = 0;
    for ch in text.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if used + ch_width > target {
            break;
        }
        out.push(ch);
        used += ch_width;
    }
    if max_width > 0 {
        out.push('…');
        used += 1;
    }
    for _ in used..max_width {
        out.push(' ');
    }
}

pub(super) fn frame_order(profile: &Profile) -> Vec<&Invocation> {
    let mut children = BTreeMap::<_, Vec<_>>::new();
    for frame in &profile.frames {
        children.entry(frame.parent).or_default().push(frame);
    }
    let mut order = Vec::with_capacity(profile.frames.len());
    let mut pending = children.remove(&None).unwrap_or_default();
    pending.reverse();
    while let Some(frame) = pending.pop() {
        order.push(frame);
        if let Some(nested) = children.remove(&Some(frame.index)) {
            pending.extend(nested.into_iter().rev());
        }
    }
    order
}

pub(super) fn program_label(id: &str) -> Cow<'_, str> {
    if let Some(name) = program_name(id) {
        Cow::Borrowed(name)
    } else if id.is_ascii() && id.len() > 18 {
        Cow::Owned(format!("{}…{}", &id[..8], &id[id.len() - 6..]))
    } else {
        safe_line(id)
    }
}

fn tree(out: &mut String, frames: &[&Invocation], total_cu: u64, width: usize) -> Result<()> {
    if frames.is_empty() {
        writeln!(out, "\nNo invocations recorded.")?;
        return Ok(());
    }
    let last: BTreeMap<_, _> = frames.iter().map(|f| (f.parent, f.index)).collect();
    let heads = [
        "Total CU", "Share", "Self CU", "Guest", "Syscall", "Runtime",
    ];
    let mut widths = heads.map(str::len);
    let rows: Vec<_> = frames
        .iter()
        .map(|&f| {
            let share = f
                .inclusive_cu
                .map_or_else(|| "—".into(), |cu| format_percent(cu, total_cu));
            let costs = [
                f.inclusive_cu.map_or_else(|| "—".into(), units),
                share,
                f.exclusive_cu.map_or_else(|| "—".into(), units),
                units(f.guest_cu),
                units(f.syscall_cu),
                f.runtime_cu.map_or_else(|| "—".into(), units),
            ];
            for (col_width, cost) in widths.iter_mut().zip(&costs) {
                *col_width = (*col_width).max(cost.width());
            }
            (f, costs)
        })
        .collect();
    let width = width.clamp(30, 120);
    let columns = if width >= widths.iter().sum::<usize>() + 12 + 28 {
        6
    } else if width >= widths[..3].iter().sum::<usize>() + 6 + 20 {
        3
    } else {
        2
    };
    let label_width = width
        .saturating_sub(widths[..columns].iter().sum::<usize>() + 2 * columns)
        .max(6);
    out.push('\n');
    write_fitted_column(out, "Invocation", label_width);
    for (&heading, &size) in heads[..columns].iter().zip(&widths) {
        write!(out, "  {heading:>size$}")?;
    }
    writeln!(out)?;
    let mut guides = Vec::new();
    for (f, costs) in rows {
        let depth = f.depth.saturating_sub(1);
        guides.truncate(depth.saturating_sub(1));
        let mut label = String::new();
        if depth > 0 {
            for &more in &guides {
                label.push_str(if more { "│  " } else { "   " });
            }
            let more = last.get(&f.parent) != Some(&f.index);
            label.push_str(if more { "├─ " } else { "└─ " });
            guides.push(more);
        }
        let status = if f.succeeded == Some(false) { "! " } else { "" };
        write!(label, "[{}] {status}{}", f.index, program_label(&f.program))?;
        write_fitted_column(out, &label, label_width);
        for (value, &size) in costs[..columns].iter().zip(&widths) {
            write!(out, "  {value:>size$}")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

pub(super) fn display(
    p: &Profile,
    top: usize,
    frame: Option<usize>,
    logs: bool,
    width: usize,
) -> Result<String> {
    let frames = frame_order(p);
    let selected = frame
        .map(|id| {
            frames
                .iter()
                .copied()
                .find(|f| f.index == id)
                .with_context(|| format!("no invocation [{id}] in this transaction"))
        })
        .transpose()?;
    let mut out = String::new();
    let status = if p.outcome.error.is_some() {
        "FAILED"
    } else {
        "SUCCEEDED"
    };
    writeln!(out, "{}", safe_line(&p.name))?;
    writeln!(
        out,
        "{status}   {} CU   fee {} lamports   slot {}",
        units(p.transaction_cu),
        units(p.outcome.fee),
        p.slot
    )?;
    if let Some(error) = &p.outcome.error {
        writeln!(out, "{}", safe_line(error))?;
    }
    if !p.outcome.failure_path.is_empty() {
        let path = p
            .outcome
            .failure_path
            .iter()
            .filter_map(|id| frames.iter().find(|f| f.index == *id))
            .map(|f| format!("[{}] {}", f.index, program_label(&f.program)))
            .collect::<Vec<_>>();
        writeln!(out, "Failed call   {}", path.join(" → "))?;
        if selected.is_none()
            && let Some(leaf) = frames
                .iter()
                .find(|f| Some(&f.index) == p.outcome.failure_path.last())
            && leaf.failure.as_ref().is_some_and(|fail| {
                fail.terminal_syscall.is_some()
                    || fail.required_heap_cu.is_some()
                    || fail.exhausted_budget_steps.is_some()
                    || !p
                        .outcome
                        .error
                        .as_deref()
                        .unwrap_or_default()
                        .contains(&fail.error)
            })
        {
            detail::failure(&mut out, leaf)?;
        }
    }
    if let Some(f) = selected {
        detail::frame_detail(&mut out, f, p.transaction_cu, top)?;
        detail::rankings(&mut out, &[f], top)?;
    } else {
        tree(&mut out, &frames, p.transaction_cu, width)?;
        if p.unattributed_cu > 0 {
            writeln!(
                out,
                "{} CU outside observed invocations",
                units(p.unattributed_cu)
            )?;
        }
        detail::rankings(&mut out, &frames, top)?;
    }
    writeln!(
        out,
        "\n{} / {} CU ({}) mapped to source lines · {} changed account{}",
        units(p.source_line_cu),
        units(p.transaction_cu),
        format_percent(p.source_line_cu, p.transaction_cu),
        p.outcome.accounts.len(),
        if p.outcome.accounts.len() == 1 {
            ""
        } else {
            "s"
        }
    )?;
    writeln!(out, "{}\nMatched uninstrumented LiteSVM", p.runtime)?;
    if let Some(check) = &p.node_observation {
        if check.differences.is_empty() {
            writeln!(
                out,
                "Matched {} capture{}",
                safe_line(&check.sdk),
                if check.post_accounts_recorded {
                    ", including visible account changes"
                } else {
                    " (post-accounts unavailable)"
                }
            )?;
        } else {
            writeln!(
                out,
                "{} capture differs in {}",
                safe_line(&check.sdk),
                check.differences.join(", ")
            )?;
        }
        for limitation in &check.limitations {
            writeln!(out, "  {}", safe_line(limitation))?;
        }
    }
    if let Some(a) = &p.archive {
        writeln!(
            out,
            "Historical inputs at slot {}, transaction {}. Historical bank parity is unverified.",
            a.slot, a.transaction_index
        )?;
    }
    if logs {
        writeln!(out, "\nTransaction logs")?;
        if p.logs.is_empty() {
            writeln!(out, "No logs recorded.")?;
        }
        for line in &p.logs {
            writeln!(out, "{}", safe_line(line))?;
        }
    }
    Ok(out)
}

pub(super) fn display_diff(suite: &diff::Suite, top: usize) -> Result<String> {
    let mut out = String::new();
    for r in &suite.fixtures {
        let pct = format_signed_percent(r.delta_cu, r.before_cu)
            .map_or_else(String::new, |p| format!(", {p}"));
        writeln!(
            out,
            "{}   {} → {} CU ({}{pct})",
            safe_line(&r.scenario),
            units(r.before_cu),
            units(r.after_cu),
            signed_units(r.delta_cu),
        )?;
        if !r.baseline_observation_differences.is_empty() {
            writeln!(
                out,
                "  Baseline differs from captured test in {}",
                safe_line(&r.baseline_observation_differences.join(", "))
            )?;
        }
        if r.changes.is_empty() {
            writeln!(out, "  Same observed outcome and account changes")?;
        }
        for (id, (before, after)) in &r.synthetic_rent_changes {
            writeln!(
                out,
                "  Generated deployment rent changed for {id}: {before:?} → {after:?} lamports"
            )?;
        }
        for change in &r.changes {
            writeln!(out, "  {}", safe_line(change))?;
        }
        for c in r.cost_changes.iter().take(top) {
            writeln!(
                out,
                "  {:>10} CU  {}  {}  ({} → {} events)",
                signed_units(c.delta_cu),
                program_label(&c.program),
                safe_line(&c.operation),
                units(c.before_events),
                units(c.after_events)
            )?;
        }
    }
    if suite.fixtures.len() > 1 {
        writeln!(
            out,
            "{} fixtures. Change in CU: p50 {}, p95 {} (nearest rank). Highest candidate cost: {} CU in {}.",
            suite.fixtures.len(),
            signed_units(suite.p50_delta_cu),
            signed_units(suite.p95_delta_cu),
            units(suite.highest_candidate_cu),
            safe_line(&suite.highest_cost_scenario)
        )?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use svm_profiler::{fixture::Fixture, profile};

    #[test]
    fn drilldown_uses_the_recorded_id_and_prints_guest_logs_as_text() -> Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
        let fixture = Fixture::load(&dir.join("create-ata.json"))?;
        let mut p = profile::profile(&fixture, &dir)?;
        let frames = frame_order(&p);
        let token = frames[1];
        assert_ne!(token.index, 1);
        let (id, program) = (token.index, token.program.clone());
        p.logs.push("guest\x1b[2J\nmessage".into());
        let report = display(&p, 0, Some(id), true, 80)?;
        assert!(report.contains(&program));
        assert!(report.contains(r"[2J\nmessage"));
        assert!(!report.contains('\x1b'));
        assert!(display(&p, 0, Some(usize::MAX), false, 80).is_err());
        Ok(())
    }

    #[test]
    fn wide_unicode_labels_fit_exact_display_width() {
        let mut out = String::new();
        write_fitted_column(&mut out, "日本語プログラム", 8);
        assert_eq!(out.width(), 8);
        assert!(out.ends_with('…') || out.ends_with("… "));
    }
}
