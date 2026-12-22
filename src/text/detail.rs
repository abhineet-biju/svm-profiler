use std::{borrow::Cow, cmp::Reverse, collections::BTreeMap, fmt::Write as _};

use anyhow::Result;
use svm_profiler::{
    meter::SyscallCharge,
    profile::{Invocation, Site},
    symbols::SourceFrame,
};

use super::{format_percent, safe_line, units};

#[derive(Default)]
struct SyscallTotal {
    cu: u64,
    calls: usize,
    unmetered: usize,
    rounds: u64,
}

impl SyscallTotal {
    fn add(&mut self, charge: &SyscallCharge) {
        self.calls += 1;
        if let Some(cu) = charge.exclusive_cu {
            self.cu += cu;
        } else {
            self.unmetered += 1;
        }
        self.rounds += charge.pda_attempts.unwrap_or_default();
    }

    fn label(&self, name: &str) -> String {
        let mut label = format!("{} ×{}", safe_line(name), self.calls);
        if self.rounds > 0 {
            let _ = write!(label, " · {} PDA rounds", self.rounds);
        }
        if self.unmetered > 0 {
            let _ = write!(label, " · {} unmetered", self.unmetered);
        }
        label
    }
}

pub(super) fn frame_detail(
    out: &mut String,
    f: &Invocation,
    transaction_cu: u64,
    top: usize,
) -> Result<()> {
    let status = match f.succeeded {
        Some(true) => "succeeded",
        Some(false) => "failed",
        None => "status unknown",
    };
    let cost = |v: Option<u64>| v.map_or_else(|| "—".into(), units);
    writeln!(
        out,
        "\nInvocation [{}] · {} · {status}",
        f.index,
        super::program_label(&f.program)
    )?;
    writeln!(out, "  Program  {}", safe_line(&f.program))?;
    if let Some(parent) = f.parent {
        writeln!(out, "  Caller   [{parent}] · invocation depth {}", f.depth)?;
    }
    let share = f.inclusive_cu.map_or_else(String::new, |cu| {
        format!(" ({} of tx)", format_percent(cu, transaction_cu))
    });
    writeln!(
        out,
        "  CU       {} total{share} · {} self",
        cost(f.inclusive_cu),
        cost(f.exclusive_cu)
    )?;
    let unmetered = f
        .syscalls
        .iter()
        .filter(|c| c.charge.exclusive_cu.is_none())
        .count();
    let syscall_cu = (unmetered == 0 || unmetered < f.syscalls.len()).then_some(f.syscall_cu);
    writeln!(
        out,
        "  Self CU  {} guest · {} syscall · {} runtime",
        units(f.guest_cu),
        cost(syscall_cu),
        cost(f.runtime_cu)
    )?;
    if unmetered > 0 {
        writeln!(
            out,
            "           Syscall total covers measured calls only · {unmetered} unmetered"
        )?;
    }
    if let Some(entry) = f.entry_remaining_cu {
        write!(out, "  Budget   {} CU at entry", units(entry))?;
        if let Some(left) = f.inclusive_cu.and_then(|spent| entry.checked_sub(spent)) {
            write!(out, " · {} CU at exit", units(left))?;
        }
        writeln!(out)?;
    }
    if let (Some(entry), Some(last)) = (f.entry_pc, f.last_pc) {
        writeln!(out, "  Guest    entry PC {entry} · last observed PC {last}")?;
    }
    if let Some(charged) = f.heap_cu.filter(|&cu| cu > 0) {
        writeln!(out, "  Heap     {} CU of runtime", units(charged))?;
    }
    failure(out, f)?;

    if top > 0 && !f.syscalls.is_empty() {
        let mut totals = BTreeMap::<&str, SyscallTotal>::new();
        for call in &f.syscalls {
            totals
                .entry(&call.charge.name)
                .or_default()
                .add(&call.charge);
        }
        let mut rows: Vec<_> = totals.into_iter().collect();
        rows.sort_by_key(|(name, total)| {
            (total.unmetered == total.calls, Reverse(total.cu), *name)
        });
        writeln!(out, "\nSyscalls by measured self CU")?;
        for (name, total) in rows.into_iter().take(top) {
            let measured = (total.calls > total.unmetered).then_some(total.cu);
            writeln!(out, "{:>9}  {}", cost(measured), total.label(name))?;
        }
    }
    Ok(())
}

type RankedRow = (Reverse<u64>, usize, String);

fn write_rows(out: &mut String, title: &str, mut rows: Vec<RankedRow>, top: usize) -> Result<()> {
    if !rows.is_empty() {
        rows.sort_unstable();
        writeln!(out, "\n{title}")?;
        for (Reverse(cu), index, label) in rows.into_iter().take(top) {
            writeln!(out, "{:>9}  [{index}] {label}", units(cu))?;
        }
    }
    Ok(())
}

pub(super) fn failure(out: &mut String, f: &Invocation) -> Result<()> {
    if let Some(fail) = &f.failure {
        write!(out, "  Failure  {}", safe_line(&fail.error))?;
        if let Some(call) = fail.terminal_syscall.and_then(|i| f.syscalls.get(i)) {
            write!(out, " at {}", safe_line(&call.charge.name))?;
            if let Some(pc) = call.charge.pc {
                write!(out, " (PC {pc})")?;
            }
        } else if let Some(status) = fail.guest_return_status {
            write!(out, " (guest return {status:#x})")?;
        }
        writeln!(out)?;
        if let Some(required) = fail.required_heap_cu {
            writeln!(out, "           Heap setup required {} CU", units(required))?;
        }
        if let Some(steps) = fail.exhausted_budget_steps {
            writeln!(
                out,
                "           {} funded steps after the last meter checkpoint",
                units(steps)
            )?;
        }
    }
    Ok(())
}

pub(super) fn rankings(out: &mut String, frames: &[&Invocation], top: usize) -> Result<()> {
    if top == 0 {
        return Ok(());
    }
    let mut functions = Vec::new();
    let mut phases = Vec::new();
    let mut sites = Vec::new();
    for &f in frames {
        for fun in &f.functions {
            let calls = if fun.calls == 1 { "call" } else { "calls" };
            let mut label = if let Some(name) = &fun.name {
                format!(
                    "{} · PC {} · {} {calls}",
                    safe_line(name),
                    fun.entry_pc,
                    units(fun.calls)
                )
            } else {
                format!("PC {} · {} {calls}", fun.entry_pc, units(fun.calls))
            };
            if fun.observed_instructions != fun.guest_cu {
                write!(
                    label,
                    " · {} observed steps / {} guest CU",
                    units(fun.observed_instructions),
                    units(fun.guest_cu)
                )?;
            }
            functions.push((Reverse(fun.guest_cu + fun.syscall_cu), f.index, label));
        }
        for phase in &f.phases.rows {
            if phase.name != "Unclassified" {
                phases.push((
                    Reverse(phase.guest_cu + phase.syscall_cu),
                    f.index,
                    safe_line(&phase.name).into_owned(),
                ));
            }
        }
        if let Some(cu) = f.runtime_cu.filter(|&cu| cu > 0) {
            sites.push((Reverse(cu), f.index, "runtime".into()));
        }
        let mut locations = BTreeMap::new();
        for site in &f.sites {
            for pc in site.pc_hits.keys() {
                locations.insert((site.stack, *pc), site);
            }
            if site.guest_cu > 0 {
                sites.push((Reverse(site.guest_cu), f.index, guest_site(f, site)));
            }
        }
        let mut calls = BTreeMap::<_, SyscallTotal>::new();
        for call in &f.syscalls {
            calls
                .entry((call.charge.name.as_str(), call.charge.pc, call.stack))
                .or_default()
                .add(&call.charge);
        }
        for ((name, pc, stack), total) in calls {
            if total.cu > 0 {
                let mut label = total.label(name);
                if let Some(pc) = pc {
                    write!(label, " · PC {pc}")?;
                    if let Some(source) = stack
                        .and_then(|s| locations.get(&(s, pc)))
                        .and_then(|site| source_location(f, site))
                    {
                        write!(label, " · {source}")?;
                    }
                }
                sites.push((Reverse(total.cu), f.index, label));
            }
        }
    }
    write_rows(out, "Guest functions by self CU", functions, top)?;
    write_rows(out, "Framework phases by self CU", phases, top)?;
    write_rows(out, "Hot spots by self CU", sites, top)
}

pub(crate) fn guest_site(f: &Invocation, site: &Site) -> String {
    let mut label = site
        .source
        .iter()
        .find_map(|s| s.function.as_deref())
        .map(safe_line)
        .map_or_else(|| "guest".into(), Cow::into_owned);
    if let Some((pc, _)) = site.pc_hits.iter().max_by_key(|&(pc, hits)| {
        (
            hits - site.pc_hits_without_guest_cu.get(pc).unwrap_or(&0),
            Reverse(*pc),
        )
    }) {
        if site.pc_hits.len() == 1 {
            let _ = write!(label, " · PC {pc}");
        } else if site.guest_cu > 0 {
            let _ = write!(
                label,
                " · {} PCs (hottest guest PC {pc})",
                site.pc_hits.len()
            );
        } else {
            let _ = write!(label, " · {} observed PCs", site.pc_hits.len());
        }
    }
    if let Some(location) = source_location(f, site) {
        let _ = write!(label, " · {location}");
    }
    label
}

fn source_location(f: &Invocation, site: &Site) -> Option<String> {
    let caller = |stack: u32| stack.checked_sub(1).and_then(|i| f.stacks.get(i as usize));
    let callers = std::iter::successors(caller(site.stack), |c| caller(c.parent));
    let location = |frame: &SourceFrame| {
        let file = frame.file.as_deref()?;
        let line = frame.line?;
        Some(format!("{}:{line}", safe_line(file)))
    };
    let project_location = |frame: &SourceFrame| {
        let file = frame.file.as_deref()?;
        if file.contains("/.cargo/registry/")
            || file.contains("/rustc/")
            || file.contains("/rust/library/")
            || file.starts_with("library/")
            || file.starts_with("/cargo/registry/")
        {
            return None;
        }
        location(frame)
    };
    site.source
        .iter()
        .find_map(project_location)
        .or_else(|| {
            callers
                .flat_map(|c| &c.source)
                .find_map(project_location)
                .map(|loc| format!("caller {loc}"))
        })
        .or_else(|| site.source.iter().find_map(location))
}
