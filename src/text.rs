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
        "{}   slot {}   stock execution matched\n",
        p.runtime, p.slot
    )?;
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
            show(out, p, Some(f.index))?;
        }
        Ok(())
    }
    show(&mut out, p, None)?;
    if p.unattributed_cu > 0 {
        writeln!(out, "{} CU outside observed frames", p.unattributed_cu)?;
    }
    if top > 0 {
        let mut sites = Vec::new();
        for f in &p.frames {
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
            for s in &f.sites {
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
        "\n{} / {} CU mapped to a source line; {} changed accounts",
        p.source_line_cu,
        p.transaction_cu,
        p.outcome.accounts.len()
    )?;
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

pub(super) fn display_diff(rows: &[diff::Comparison], top: usize) -> Result<String> {
    let mut out = String::new();
    for r in rows {
        writeln!(
            out,
            "{}   {} → {} CU ({:+})",
            r.scenario, r.before_cu, r.after_cu, r.delta_cu
        )?;
        if r.changes.is_empty() {
            writeln!(out, "  Same observed outcome and account changes")?;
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
    if rows.len() > 1 {
        let mut sorted: Vec<_> = rows.iter().collect();
        sorted.sort_by_key(|r| r.delta_cu);
        if let Some(worst) = sorted.last() {
            writeln!(
                out,
                "{} fixtures, median delta {:+} CU (nearest rank), largest increase {:+} CU on {}",
                rows.len(),
                sorted[(rows.len() - 1) / 2].delta_cu,
                worst.delta_cu,
                worst.scenario
            )?;
        }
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
