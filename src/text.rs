use anyhow::Result;
use std::{collections::BTreeMap, fmt::Write as _};
use svm_profiler::{
    diff,
    profile::{self, Profile},
};

pub(super) fn display(p: &Profile, top: usize) -> Result<String> {
    let mut out = String::new();
    writeln!(
        out,
        "{}   {} CU   {}",
        p.name,
        p.transaction_cu,
        p.outcome.error.as_deref().unwrap_or("success")
    )?;
    writeln!(
        out,
        "{}   slot {}   matched uninstrumented LiteSVM\n",
        p.runtime, p.slot
    )?;
    if !p.outcome.failure_path.is_empty() {
        let path = p
            .outcome
            .failure_path
            .iter()
            .map(|i| format!("[{i}]"))
            .collect::<Vec<_>>()
            .join(" → ");
        writeln!(out, "Failed invocation path {path}\n")?;
    }
    writeln!(
        out,
        "{:>8} {:>8} {:>8} {:>8} {:>8}  Invocation",
        "Total", "Self", "Guest", "Syscall", "Runtime"
    )?;
    fn show(out: &mut String, p: &Profile, parent: Option<usize>) -> Result<()> {
        for f in p.frames.iter().filter(|f| f.parent == parent) {
            let unit = |v: Option<u64>| v.map_or_else(|| "?".into(), |v| v.to_string());
            writeln!(
                out,
                "{:>8} {:>8} {:>8} {:>8} {:>8}  {}[{}] {}",
                unit(f.inclusive_cu),
                unit(f.exclusive_cu),
                f.guest_cu,
                f.syscall_cu,
                unit(f.runtime_cu),
                "  ".repeat(f.depth.saturating_sub(1)),
                f.index,
                f.program
            )?;
            if let Some(failure) = &f.failure {
                write!(out, "  [{}] {}", f.index, failure.error)?;
                if let (Some(required), Some(charged)) = (failure.required_heap_cu, f.heap_cu) {
                    write!(
                        out,
                        ", heap setup required {required} CU with {charged} CU available"
                    )?;
                }
                if let Some(index) = failure.terminal_syscall {
                    let call = &f.syscalls[index].charge;
                    write!(out, " at {}", call.name)?;
                    if let Some(pc) = call.pc {
                        write!(out, " (PC {pc})")?;
                    }
                } else if let Some(status) = failure.guest_return_status {
                    write!(out, " (guest return {status:#x})")?;
                }
                if let (Some(before), Some(cost)) = (f.entry_remaining_cu, f.inclusive_cu) {
                    write!(out, ", remaining budget {before} → {} CU", before - cost)?;
                }
                writeln!(out)?;
            }
            if let Some(cost) = f.heap_cu.filter(|cost| *cost > 0) {
                writeln!(
                    out,
                    "  [{}] runtime includes {cost} CU for VM heap setup",
                    f.index
                )?;
            }
            show(out, p, Some(f.index))?;
        }
        Ok(())
    }
    show(&mut out, p, None)?;
    if p.unattributed_cu > 0 {
        writeln!(out, "{} CU outside observed frames", p.unattributed_cu)?;
    }
    if top > 0 {
        let mut functions: Vec<_> = p
            .frames
            .iter()
            .flat_map(|frame| frame.functions.iter().map(move |f| (frame.index, f)))
            .collect();
        functions.sort_by_key(|(index, f)| {
            (
                std::cmp::Reverse(f.guest_cu + f.syscall_cu),
                *index,
                f.entry_pc,
            )
        });
        if !functions.is_empty() {
            writeln!(out, "\nGuest functions by self CU")?;
            for (index, f) in functions.into_iter().take(top) {
                let name = f.name.as_deref().unwrap_or("unnamed function");
                writeln!(
                    out,
                    "{:>8}  [{index}] {name} at PC {} ({} calls)",
                    f.guest_cu + f.syscall_cu,
                    f.entry_pc,
                    f.calls
                )?;
            }
        }
        let mut sites = Vec::new();
        let mut phases = Vec::new();
        for f in &p.frames {
            for phase in &f.phases.rows {
                if phase.name != "Unclassified" {
                    phases.push((phase.guest_cu + phase.syscall_cu, f.index, &phase.name));
                }
            }
            if let Some(cost) = f.runtime_cu.filter(|cost| *cost > 0) {
                sites.push((cost, format!("[{}] runtime / unresolved", f.index)));
            }
            let mut locations = BTreeMap::new();
            for site in &f.sites {
                for pc in site.pc_hits.keys() {
                    locations.insert((Some(site.stack), *pc), site);
                }
            }
            let mut calls = BTreeMap::new();
            for c in &f.syscalls {
                if let Some(cu) = c.charge.exclusive_cu {
                    let e = calls
                        .entry((&c.charge.name, c.charge.pc, c.stack))
                        .or_insert((0u64, 0u64, 0u64));
                    e.0 += cu;
                    e.1 += 1;
                    e.2 += c.charge.pda_attempts.unwrap_or(0);
                }
            }
            for ((name, pc, stack), (cu, n, attempts)) in calls {
                let loc = pc
                    .and_then(|pc| locations.get(&(stack, pc)))
                    .map(|s| caller_location(f, s).unwrap_or_else(|| location(s)))
                    .filter(|s| !s.is_empty());
                let suffix = loc
                    .or_else(|| pc.map(|pc| format!("pc {pc}")))
                    .unwrap_or_default();
                let rounds = if attempts > 0 {
                    format!(" ({attempts} derivation rounds)")
                } else {
                    String::new()
                };
                sites.push((cu, format!("[{}] {name} ×{n}{rounds}  {suffix}", f.index)));
            }
            for s in f.sites.iter().filter(|s| s.guest_cu > 0) {
                let suffix = caller_location(f, s).unwrap_or_else(|| location(s));
                sites.push((
                    s.guest_cu,
                    format!(
                        "[{}] {}  {suffix}",
                        f.index,
                        s.source
                            .first()
                            .and_then(|s| s.function.as_deref())
                            .unwrap_or("unresolved guest instructions")
                    ),
                ));
            }
        }
        if !phases.is_empty() {
            phases.sort_by_key(|p| std::cmp::Reverse(p.0));
            writeln!(out, "\nFramework phases (exclusive CU)")?;
            for (cu, index, name) in phases.into_iter().take(top) {
                writeln!(out, "{cu:>8}  [{index}] {name}")?;
            }
        }
        sites.retain(|s| s.0 > 0);
        sites.sort_by_key(|s| std::cmp::Reverse(s.0));
        if !sites.is_empty() {
            writeln!(out, "\nHot spots (exclusive CU)")?;
            for (cu, label) in sites.into_iter().take(top) {
                writeln!(out, "{cu:>8}  {label}")?;
            }
        }
    }
    writeln!(
        out,
        "\n{} / {} CU mapped to a source line, {} changed accounts",
        p.source_line_cu,
        p.transaction_cu,
        p.outcome.accounts.len()
    )?;
    if let Some(check) = &p.node_observation {
        if check.differences.is_empty() && !check.post_accounts_recorded {
            writeln!(
                out,
                "Matched {} failure status, CU, logs and return data. Source post-accounts unavailable.",
                check.sdk
            )?;
        } else if check.differences.is_empty() {
            writeln!(
                out,
                "Matched {} capture: status, CU, logs, return data and visible account changes",
                check.sdk
            )?;
        } else {
            writeln!(
                out,
                "{} capture differs in {}",
                check.sdk,
                check.differences.join(", ")
            )?;
        }
        for limitation in &check.limitations {
            writeln!(out, "  {limitation}")?;
        }
    }
    if let Some(archive) = &p.archive {
        writeln!(
            out,
            "Historical inputs at slot {}, transaction {}. Local runtime and historical bank parity are unverified.",
            archive.slot, archive.transaction_index
        )?;
    }
    Ok(out)
}

fn location(site: &profile::Site) -> String {
    site.source
        .iter()
        .find_map(|f| Some(format!("{}:{}", f.file.as_ref()?, f.line?)))
        .unwrap_or_default()
}

pub(super) fn display_diff(suite: &diff::Suite, top: usize) -> Result<String> {
    let mut out = String::new();
    for r in &suite.fixtures {
        writeln!(
            out,
            "{}   {} → {} CU ({:+})",
            r.scenario, r.before_cu, r.after_cu, r.delta_cu
        )?;
        if !r.baseline_observation_differences.is_empty() {
            writeln!(
                out,
                "  Baseline differs from captured test in {}",
                r.baseline_observation_differences.join(", ")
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
            writeln!(out, "  {change}")?;
        }
        for c in r.cost_changes.iter().take(top) {
            writeln!(
                out,
                "  {:+8} CU  {}  {}  ({} → {} events)",
                c.delta_cu, c.program, c.operation, c.before_events, c.after_events
            )?;
        }
    }
    if suite.fixtures.len() > 1 {
        writeln!(
            out,
            "{} fixtures. Change in CU: p50 {:+}, p95 {:+} (nearest rank). Highest candidate cost: {} CU in {}.",
            suite.fixtures.len(),
            suite.p50_delta_cu,
            suite.p95_delta_cu,
            suite.highest_candidate_cu,
            suite.highest_cost_scenario
        )?;
    }
    Ok(out)
}

fn caller_location(f: &profile::Invocation, site: &profile::Site) -> Option<String> {
    let mut stack = site.stack;
    let mut layers = vec![site.source.as_slice()];
    while let Some(parent) = stack.checked_sub(1).and_then(|i| f.stacks.get(i as usize)) {
        layers.push(&parent.source);
        stack = parent.parent;
    }
    layers.into_iter().flatten().find_map(|s| {
        let file = s.file.as_deref()?;
        let line = s.line?;
        if file.contains("/.cargo/registry/")
            || file.contains("/rustc/")
            || file.contains("/rust/library/")
            || file.starts_with("library/")
            || file.starts_with("/cargo/registry/")
        {
            return None;
        }
        Some(format!("{file}:{line}"))
    })
}
