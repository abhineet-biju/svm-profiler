use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use serde::Serialize;

use crate::profile::{Profile, Site};

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub scenario: String,
    pub input_sha256: String,
    pub baseline_programs: BTreeMap<String, String>,
    pub candidate_programs: BTreeMap<String, String>,
    pub before_cu: u64,
    pub after_cu: u64,
    pub delta_cu: i128,
    pub changes: Vec<String>,
    pub cost_changes: Vec<CostChange>,
}

#[derive(Debug, Serialize)]
pub struct CostChange {
    pub program: String,
    pub operation: String,
    pub before_cu: u64,
    pub after_cu: u64,
    pub delta_cu: i128,
    pub before_events: u64,
    pub after_events: u64,
}

pub fn compare(base: &Profile, candidate: &Profile) -> Result<Comparison> {
    ensure!(
        base.input_sha256 == candidate.input_sha256,
        "the transaction or its initial state differs between runs"
    );
    let mut changes = Vec::new();
    if base.outcome.error != candidate.outcome.error {
        changes.push(format!(
            "execution result: {:?} -> {:?}",
            base.outcome.error, candidate.outcome.error
        ));
    }
    if base.outcome.return_program != candidate.outcome.return_program
        || base.outcome.return_data_base64 != candidate.outcome.return_data_base64
    {
        changes.push("return data changed".into());
    }
    if base.outcome.fee != candidate.outcome.fee {
        changes.push(format!(
            "fee: {} -> {} lamports",
            base.outcome.fee, candidate.outcome.fee
        ));
    }
    let states = |p: &Profile| {
        p.outcome
            .accounts
            .iter()
            .map(|a| (a.address.clone(), a.after.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let old = states(base);
    let new = states(candidate);
    for id in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
        if old.get(id) != new.get(id) {
            changes.push(format!("account {id} has a different post-state"));
        }
    }
    if base.outcome.inner_instructions != candidate.outcome.inner_instructions {
        changes.push("inner instructions changed".into());
    }
    if program_output(base).ne(program_output(candidate)) {
        changes.push("program log or event output changed".into());
    }
    let before = costs(base);
    let after = costs(candidate);
    let mut cost_changes = Vec::new();
    for key in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let (before_events, before_cu) = before.get(key).copied().unwrap_or_default();
        let (after_events, after_cu) = after.get(key).copied().unwrap_or_default();
        if (before_events, before_cu) != (after_events, after_cu) {
            cost_changes.push(CostChange {
                program: key.0.clone(),
                operation: key.1.clone(),
                before_cu,
                after_cu,
                delta_cu: i128::from(after_cu) - i128::from(before_cu),
                before_events,
                after_events,
            });
        }
    }
    cost_changes.sort_by_key(|c| std::cmp::Reverse(c.delta_cu.abs()));
    Ok(Comparison {
        scenario: base.name.clone(),
        input_sha256: base.input_sha256.clone(),
        baseline_programs: base.program_sha256.clone(),
        candidate_programs: candidate.program_sha256.clone(),
        before_cu: base.transaction_cu,
        after_cu: candidate.transaction_cu,
        delta_cu: i128::from(candidate.transaction_cu) - i128::from(base.transaction_cu),
        changes,
        cost_changes,
    })
}

fn program_output(p: &Profile) -> impl Iterator<Item = &str> {
    p.logs
        .iter()
        .map(String::as_str)
        .filter(|s| s.starts_with("Program log: ") || s.starts_with("Program data: "))
}

pub(crate) fn site_name(site: &Site) -> &str {
    site.source
        .iter()
        .find_map(|s| s.function.as_deref())
        .unwrap_or("unresolved guest code")
}

fn costs(profile: &Profile) -> BTreeMap<(String, String), (u64, u64)> {
    let mut entries = BTreeMap::new();
    let mut add = |program: &str, label: String, hits: u64, cu: u64| {
        let entry = entries.entry((program.into(), label)).or_insert((0, 0));
        entry.0 += hits;
        entry.1 += cu;
    };
    for frame in &profile.frames {
        for site in &frame.sites {
            add(
                &frame.program,
                site_name(site).to_owned(),
                site.pc_hits.values().sum(),
                site.guest_cu,
            );
        }
        for call in &frame.syscalls {
            if let Some(cu) = call.charge.exclusive_cu {
                add(&frame.program, call.charge.name.clone(), 1, cu);
            }
        }
        if let Some(cu) = frame.runtime_cu.filter(|cu| *cu > 0) {
            add(&frame.program, "runtime".into(), 1, cu);
        }
    }
    if profile.unattributed_cu > 0 {
        add(
            "transaction",
            "unattributed".into(),
            1,
            profile.unattributed_cu,
        );
    }
    entries
}
