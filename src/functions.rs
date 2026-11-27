use std::{cmp::Reverse, collections::BTreeMap};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::{profile::Site, stack::StackEntry, symbols::SourceFrame};

/// Costs for one executed guest function, identified by its entry PC in this ELF.
#[derive(Debug, Default, Serialize)]
pub struct GuestFunction {
    pub entry_pc: u64,
    pub name: Option<String>,
    pub calls: u64,
    pub observed_instructions: u64,
    pub guest_cu: u64,
    pub syscall_cu: u64,
    /// Includes guest callees in this invocation. Recursive execution counts once.
    pub inclusive_cu: u64,
}

struct Path {
    entry_pc: u64,
    parent: Option<usize>,
    calls: u64,
    observed: u64,
    guest: u64,
    syscall: u64,
    descendants: u64,
}

pub(crate) fn summarize(
    root: Option<u64>,
    stacks: &[StackEntry],
    stack_ids: &[u32],
    sites: &[Site],
    resolved: &BTreeMap<u64, Vec<SourceFrame>>,
) -> Result<Vec<GuestFunction>> {
    let Some(root) = root else {
        ensure!(
            stacks.is_empty() && sites.is_empty(),
            "missing guest entry PC"
        );
        return Ok(Vec::new());
    };
    let path = |entry_pc, parent| Path {
        entry_pc,
        parent,
        calls: 0,
        observed: 0,
        guest: 0,
        syscall: 0,
        descendants: 0,
    };
    let mut paths = Vec::with_capacity(stacks.len() + 1);
    paths.push(path(root, None));
    for edge in stacks {
        let parent = edge.parent as usize;
        ensure!(parent < paths.len(), "guest call precedes its parent");
        paths.push(path(edge.target_pc, Some(parent)));
    }
    let mut previous = None;
    for &id in stack_ids {
        let path = paths
            .get_mut(id as usize)
            .context("unknown executed guest call path")?;
        path.calls += u64::from(previous == path.parent);
        path.observed += 1;
        previous = Some(id as usize);
    }
    for site in sites {
        let path = paths
            .get_mut(site.stack as usize)
            .context("unknown guest call path")?;
        path.guest += site.guest_cu;
        path.syscall += site.syscall_cu;
    }
    let mut functions = BTreeMap::new();
    for index in (0..paths.len()).rev() {
        let path = &paths[index];
        let row = functions
            .entry(path.entry_pc)
            .or_insert_with(|| GuestFunction {
                entry_pc: path.entry_pc,
                name: resolved
                    .get(&path.entry_pc)
                    .and_then(|frames| frames.last())
                    .and_then(|f| f.function.clone()),
                ..GuestFunction::default()
            });
        row.calls += path.calls;
        row.observed_instructions += path.observed;
        row.guest_cu += path.guest;
        row.syscall_cu += path.syscall;
        let inclusive = path.guest + path.syscall + path.descendants;
        let mut ancestors = std::iter::successors(path.parent, |&i| paths[i].parent);
        if !ancestors.any(|i| paths[i].entry_pc == path.entry_pc) {
            row.inclusive_cu += inclusive;
        }
        if let Some(i) = path.parent {
            paths[i].descendants += inclusive;
        }
    }
    let mut functions: Vec<_> = functions.into_values().collect();
    functions.sort_by_key(|f| (Reverse(f.guest_cu + f.syscall_cu), f.entry_pc));
    Ok(functions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recursive_costs_roll_up_once_and_repeated_calls_keep_their_count() -> Result<()> {
        let edge = |parent, target_pc| StackEntry {
            parent,
            target_pc,
            call_pc: 0,
        };
        let site = |stack, guest_cu, syscall_cu| Site {
            phase: None,
            stack,
            source: vec![],
            pc_hits: BTreeMap::from([(1, guest_cu)]),
            pc_hits_without_guest_cu: BTreeMap::new(),
            guest_cu,
            syscall_cu,
        };
        // A calls B twice. B calls A once. The nested A calls C.
        let edges = [edge(0, 20), edge(1, 10), edge(2, 30)];
        let sites = [site(0, 3, 0), site(1, 3, 0), site(2, 2, 0), site(3, 4, 16)];
        let trace = [0, 1, 2, 3, 3, 3, 3, 2, 1, 0, 1, 0];
        let rows = summarize(Some(10), &edges, &trace, &sites, &BTreeMap::new())?;
        let costs: Vec<_> = rows
            .iter()
            .map(|f| (f.entry_pc, f.calls, f.guest_cu, f.inclusive_cu))
            .collect();
        assert_eq!(costs, [(30, 1, 4, 20), (10, 2, 5, 28), (20, 2, 3, 25)]);
        Ok(())
    }
}
