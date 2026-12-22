//! Compute-unit flame graphs from metered invocations and observed guest call stacks.

use std::{cmp::Reverse, fmt::Write as _};

use anyhow::{Context, Result, ensure};

use crate::{
    hash::FxHashMap,
    profile::{Invocation, Profile},
    view::program_name,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FlameKind {
    Transaction,
    Invocation,
    Guest,
    Syscall,
    Runtime,
    Heap,
    Unattributed,
}

#[derive(Debug)]
pub struct FlameNode {
    pub label: String,
    pub kind: FlameKind,
    pub frame: Option<usize>,
    /// Charged directly to this stack. Guest self cost excludes the syscall child blocks.
    pub self_cu: u64,
    pub inclusive_cu: u64,
    /// Solana invocation cost excluding child CPIs, including its own guest, syscalls and runtime.
    pub invocation_self_cu: Option<u64>,
    /// The transaction or dispatcher outcome when observed.
    pub succeeded: Option<bool>,
    pub children: Vec<FlameNode>,
}

impl FlameNode {
    fn leaf(label: String, kind: FlameKind, cu: u64) -> Self {
        Self {
            label,
            kind,
            frame: None,
            self_cu: cu,
            inclusive_cu: cu,
            invocation_self_cu: None,
            succeeded: None,
            children: Vec::new(),
        }
    }

    /// Brendan Gregg folded stacks. Each positive weight is exclusive, in CU.
    #[must_use]
    pub fn folded(&self) -> String {
        fn visit(node: &FlameNode, path: &mut String, output: &mut String) {
            let prefix = path.len();
            if prefix > 0 {
                path.push(';');
            }
            for c in node.label.chars() {
                if c == ';' || c == '%' || c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                    for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                        write!(path, "%{byte:02X}").expect("writing to a String");
                    }
                } else {
                    path.push(c);
                }
            }
            if node.self_cu > 0 {
                writeln!(output, "{path} {}", node.self_cu).expect("writing to a String");
            }
            for child in &node.children {
                visit(child, path, output);
            }
            path.truncate(prefix);
        }
        let mut output = String::new();
        visit(self, &mut String::new(), &mut output);
        output
    }
}

struct PendingNode {
    parent: Option<usize>,
    boundary: Option<u64>,
    node: FlameNode,
}

struct Builder {
    nodes: Vec<PendingNode>,
    unattributed: u64,
}

impl Builder {
    fn push(&mut self, parent: Option<usize>, label: String, kind: FlameKind) -> usize {
        let index = self.nodes.len();
        self.nodes.push(PendingNode {
            parent,
            boundary: None,
            node: FlameNode::leaf(label, kind, 0),
        });
        index
    }

    fn add(&mut self, index: usize, cu: u64) -> Result<()> {
        let cost = &mut self.nodes[index].node.self_cu;
        *cost = cost.checked_add(cu).context("flame stack CU overflow")?;
        Ok(())
    }

    fn invocation(
        &mut self,
        root: usize,
        f: &Invocation,
        child_sites: &mut FxHashMap<(usize, usize), usize>,
    ) -> Result<()> {
        let names: FxHashMap<_, _> = f
            .functions
            .iter()
            .filter_map(|fun| Some((fun.entry_pc, fun.name.as_deref()?)))
            .collect();
        let mut functions = FxHashMap::default();
        let mut guest = |parent, pc| {
            *functions.entry((parent, pc)).or_insert_with(|| {
                let name = names.get(&pc).map_or_else(
                    || format!("guest PC {pc}"),
                    |name| format!("guest {name} [PC {pc}]"),
                );
                self.push(Some(parent), name, FlameKind::Guest)
            })
        };
        let mut stacks = vec![f.entry_pc.map_or(root, |pc| guest(root, pc))];
        for edge in &f.stacks {
            let parent = *stacks
                .get(edge.parent as usize)
                .context("missing guest parent in flame graph")?;
            stacks.push(guest(parent, edge.target_pc));
        }
        for site in &f.sites {
            let stack = *stacks
                .get(site.stack as usize)
                .context("missing guest stack in flame graph")?;
            self.add(stack, site.guest_cu)?;
        }
        let mut syscalls = FxHashMap::default();
        for call in &f.syscalls {
            let stack = match call.stack {
                Some(id) => *stacks
                    .get(id as usize)
                    .context("missing syscall stack in flame graph")?,
                None => root,
            };
            let charge = &call.charge;
            let syscall = *syscalls
                .entry((stack, &charge.name, charge.pc))
                .or_insert_with(|| {
                    let label = match charge.pc {
                        Some(pc) => format!("syscall {} [PC {pc}]", charge.name),
                        None => format!("syscall {}", charge.name),
                    };
                    self.push(Some(stack), label, FlameKind::Syscall)
                });
            // A measured runtime remainder already contains unresolved local debits.
            if f.runtime_cu.is_none() {
                let total = self.nodes[syscall].boundary.get_or_insert(0);
                *total = total
                    .checked_add(charge.inclusive_cu)
                    .context("flame syscall CU overflow")?;
            }
            self.add(syscall, charge.exclusive_cu.unwrap_or(0))?;
            for &child in &charge.child_frames {
                ensure!(
                    child_sites.insert((f.index, child), syscall).is_none(),
                    "multiple syscall parents for invocation {child}"
                );
            }
        }
        let heap = f.heap_cu.unwrap_or(0);
        let residual = if let Some(runtime) = f.runtime_cu {
            runtime
                .checked_sub(heap)
                .context("heap exceeds runtime charge")?
        } else {
            // Without a self meter the profile keeps even the known heap debit in its remainder.
            self.unattributed = self
                .unattributed
                .checked_sub(heap)
                .context("unaccounted VM heap charge")?;
            0
        };
        for (cu, label, kind) in [
            (heap, "VM heap", FlameKind::Heap),
            (residual, "Runtime / unresolved", FlameKind::Runtime),
        ] {
            if cu > 0 {
                let node = self.push(Some(root), label.into(), kind);
                self.add(node, cu)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<FlameNode> {
        while let Some(PendingNode {
            parent,
            boundary,
            mut node,
        }) = self.nodes.pop()
        {
            node.inclusive_cu = node
                .children
                .iter()
                .try_fold(node.self_cu, |cu, child| cu.checked_add(child.inclusive_cu))
                .context("flame stack CU overflow")?;
            if let Some(total) = boundary {
                let remaining = total
                    .checked_sub(node.inclusive_cu)
                    .context("flame stack exceeds its measured boundary")?;
                if remaining > 0 {
                    // The narrowest measured boundary contains this cost, even if its owner is unknown.
                    self.unattributed = self
                        .unattributed
                        .checked_sub(remaining)
                        .context("flame graph is missing attributed CU")?;
                    node.children.push(FlameNode::leaf(
                        "Unattributed".into(),
                        FlameKind::Unattributed,
                        remaining,
                    ));
                    node.inclusive_cu = total;
                }
            }
            node.children.sort_by(|a, b| {
                (Reverse(a.inclusive_cu), &a.label).cmp(&(Reverse(b.inclusive_cu), &b.label))
            });
            if let Some(index) = parent {
                if node.inclusive_cu > 0 {
                    self.nodes[index].node.children.push(node);
                }
            } else {
                ensure!(self.unattributed == 0, "flame graph exceeds attributed CU");
                return Ok(node);
            }
        }
        anyhow::bail!("flame graph is missing the transaction root")
    }
}

/// Build a physical call tree. Child CPIs sit under their observed syscall when available.
///
/// # Errors
///
/// Returns an error if invocation parents, stacks, or compute totals do not reconcile.
pub fn graph(profile: &Profile) -> Result<FlameNode> {
    let mut tree = Builder {
        nodes: Vec::new(),
        unattributed: profile.unattributed_cu,
    };
    let root = tree.push(
        None,
        format!("Transaction · {}", profile.name),
        FlameKind::Transaction,
    );
    tree.nodes[root].boundary = Some(profile.transaction_cu);
    tree.nodes[root].node.succeeded = Some(profile.outcome.error.is_none());
    let mut invocations = FxHashMap::default();
    let mut child_sites = FxHashMap::default();
    let mut frames: Vec<_> = profile.frames.iter().collect();
    frames.sort_by_key(|frame| (frame.depth, frame.index));
    for frame in frames {
        let parent = match frame.parent {
            Some(id) => *child_sites
                .get(&(id, frame.index))
                .or_else(|| invocations.get(&id))
                .context("missing CPI parent in flame graph")?,
            None => root,
        };
        let name = program_name(&frame.program).unwrap_or(&frame.program);
        let index = tree.push(
            Some(parent),
            format!("[{}] {name}", frame.index),
            FlameKind::Invocation,
        );
        ensure!(
            invocations.insert(frame.index, index).is_none(),
            "duplicate flame graph invocation {}",
            frame.index
        );
        tree.nodes[index].boundary = frame.inclusive_cu;
        tree.nodes[index].node.frame = Some(frame.index);
        tree.nodes[index].node.invocation_self_cu = frame.exclusive_cu;
        tree.nodes[index].node.succeeded = frame.succeeded;
        tree.invocation(index, frame, &mut child_sites)?;
    }
    tree.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_debits_stay_at_the_narrowest_measured_boundary() -> Result<()> {
        let mut tree = Builder {
            nodes: Vec::new(),
            unattributed: 50,
        };
        let root = tree.push(None, "tx".into(), FlameKind::Transaction);
        tree.nodes[root].boundary = Some(100);
        let ix = tree.push(Some(root), "ix".into(), FlameKind::Invocation);
        tree.nodes[ix].boundary = Some(75);
        let host = tree.push(Some(ix), "host".into(), FlameKind::Syscall);
        tree.nodes[host].boundary = Some(60);
        tree.add(host, 50)?;
        assert_eq!(
            tree.finish()?.folded(),
            "tx;ix;host 50\ntx;ix;host;Unattributed 10\ntx;ix;Unattributed 15\ntx;Unattributed 25\n"
        );
        Ok(())
    }
}
