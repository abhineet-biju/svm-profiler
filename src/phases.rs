//! Group exclusive compute by the most specific phase identifiable on the observed call path.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::{
    profile::{Caller, Site},
    symbols::SourceFrame,
};

#[derive(Debug, Clone, Serialize)]
pub struct SitePhase {
    pub name: String,
    /// A caller stack ID, or None when the evidence is in the site's own inline frames.
    pub caller: Option<u32>,
    /// Index into that caller's or site's source frames, innermost frame first.
    pub source_index: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct PhaseCost {
    pub name: String,
    pub guest_cu: u64,
    pub syscall_cu: u64,
}

#[derive(Debug, Serialize)]
pub struct PhaseSummary {
    pub classified_cu: u64,
    pub rows: Vec<PhaseCost>,
    pub runtime_cu: Option<u64>,
}

#[derive(Clone, Copy, Default)]
struct Path<'a> {
    anchor_instruction: Option<(&'a str, &'a str)>,
    pinocchio_entrypoint: bool,
    phase: Option<(&'a str, Option<u32>, usize)>,
}

impl<'a> Path<'a> {
    fn visit(mut self, source: &'a [SourceFrame], caller: Option<u32>) -> Self {
        for (index, symbol) in source.iter().enumerate().rev() {
            let Some(name) = symbol.function.as_deref() else {
                continue;
            };
            // Anchor's generated global wrapper calls <program module>::<instruction>.
            // A same-named function elsewhere in the workspace is insufficient evidence.
            if let Some(pair) = name.split_once("::__private::__global::") {
                self.anchor_instruction = Some(pair);
            }
            if name.starts_with("pinocchio::entrypoint::process_entrypoint")
                || name.starts_with("pinocchio::entrypoint::process_program_input")
            {
                self.pinocchio_entrypoint = true;
            }
            let kind = symbol.phase.as_deref().or_else(|| {
                if let Some((program, instruction)) = self.anchor_instruction {
                    let mut path = name.split("::");
                    if path.next() == Some(program)
                        && path.next().is_some()
                        && path.next() == Some(instruction)
                        && path.next().is_none()
                    {
                        return Some("Anchor instruction handler");
                    }
                }
                if self.pinocchio_entrypoint
                    && name.ends_with("::process_instruction")
                    && !name.starts_with('<')
                {
                    return Some("Program instruction handler");
                }
                None
            });
            if let Some(kind) = kind {
                self.phase = Some((kind, caller, index));
            }
        }
        self
    }
}

/// Attribute each site's guest and syscall CU once, preferring an inline match
/// at the site over an enclosing matched guest caller. Native work and unresolved
/// meter charges stay with the invocation.
pub fn summarize(
    stacks: &[Caller],
    sites: &mut [Site],
    syscall_cu: u64,
    runtime_cu: Option<u64>,
) -> PhaseSummary {
    let mut paths = vec![Path::default()];
    for (index, caller) in stacks.iter().enumerate() {
        // Guest stacks are interned in execution order. A caller's parent has
        // already been seen, and stack zero denotes the program entrypoint.
        let path = paths[caller.parent as usize].visit(&caller.source, Some(index as u32 + 1));
        paths.push(path);
    }
    let mut rows = BTreeMap::<String, (u64, u64)>::new();
    let mut classified_cu = 0;
    let mut site_syscall_cu = 0;
    for site in sites {
        let evidence = paths[site.stack as usize].visit(&site.source, None).phase;
        site.phase = evidence.map(|(name, caller, source_index)| SitePhase {
            name: name.to_owned(),
            caller,
            source_index,
        });
        let name = site
            .phase
            .as_ref()
            .map_or("Unclassified", |phase| phase.name.as_str());
        if evidence.is_some() {
            classified_cu += site.guest_cu + site.syscall_cu;
        }
        site_syscall_cu += site.syscall_cu;
        let cost = rows.entry(name.to_owned()).or_default();
        cost.0 += site.guest_cu;
        cost.1 += site.syscall_cu;
    }
    // A host call can have a known debit without a corresponding guest PC.
    if syscall_cu > site_syscall_cu {
        rows.entry("Unclassified".into()).or_default().1 += syscall_cu - site_syscall_cu;
    }
    let mut rows: Vec<_> = rows
        .into_iter()
        .filter(|(_, (guest, syscall))| guest + syscall > 0)
        .map(|(name, (guest_cu, syscall_cu))| PhaseCost {
            name,
            guest_cu,
            syscall_cu,
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.guest_cu + row.syscall_cu));
    PhaseSummary {
        classified_cu,
        rows,
        runtime_cu,
    }
}
