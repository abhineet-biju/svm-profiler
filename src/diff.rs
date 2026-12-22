//! Compare baseline and candidate profiles for compute regressions and behavioral changes.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::profile::{Profile, Site};

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub scenario: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixture: Option<std::path::PathBuf>,
    pub input_sha256: String,
    pub baseline_programs: BTreeMap<String, String>,
    pub candidate_programs: BTreeMap<String, String>,
    pub baseline_observation_differences: Vec<&'static str>,
    pub before_cu: u64,
    pub after_cu: u64,
    pub delta_cu: i128,
    pub changes: Vec<String>,
    pub cost_changes: Vec<CostChange>,
    pub synthetic_rent_changes: BTreeMap<String, (Option<u64>, Option<u64>)>,
}

#[derive(Debug, Serialize)]
pub struct Suite {
    pub fixtures: Vec<Comparison>,
    pub p50_delta_cu: i128,
    pub p95_delta_cu: i128,
    pub highest_candidate_cu: u64,
    pub highest_cost_scenario: String,
}

impl Suite {
    /// Summarize per-fixture comparisons with nearest-rank delta percentiles.
    ///
    /// # Errors
    ///
    /// Returns an error if `fixtures` is empty.
    pub fn summarize(fixtures: Vec<Comparison>) -> Result<Self> {
        let highest = fixtures
            .iter()
            .max_by_key(|r| r.after_cu)
            .context("no fixtures compared")?;
        let highest_candidate_cu = highest.after_cu;
        let highest_cost_scenario = highest.scenario.clone();
        let mut deltas: Vec<_> = fixtures.iter().map(|r| r.delta_cu).collect();
        deltas.sort_unstable();
        let nearest_rank = |percent: usize| deltas[(deltas.len() * percent).div_ceil(100) - 1];
        Ok(Self {
            p50_delta_cu: nearest_rank(50),
            p95_delta_cu: nearest_rank(95),
            fixtures,
            highest_candidate_cu,
            highest_cost_scenario,
        })
    }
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

/// Compare two profiles produced from identical transaction inputs.
///
/// # Errors
///
/// Returns an error if the two profiles do not share the same `input_sha256`.
pub fn compare(base: &Profile, candidate: &Profile) -> Result<Comparison> {
    ensure!(
        base.input_sha256 == candidate.input_sha256,
        "the transaction or its initial state differs between runs"
    );
    let changes = collect_behavioral_changes(base, candidate);
    let cost_changes = compute_cost_changes(base, candidate);
    let synthetic_rent_changes = compute_synthetic_rent_changes(base, candidate);
    Ok(Comparison {
        scenario: base.name.clone(),
        fixture: None,
        input_sha256: base.input_sha256.clone(),
        baseline_programs: base.program_sha256.clone(),
        candidate_programs: candidate.program_sha256.clone(),
        baseline_observation_differences: base
            .node_observation
            .as_ref()
            .map(|o| o.differences.clone())
            .unwrap_or_default(),
        before_cu: base.transaction_cu,
        after_cu: candidate.transaction_cu,
        delta_cu: i128::from(candidate.transaction_cu) - i128::from(base.transaction_cu),
        changes,
        cost_changes,
        synthetic_rent_changes,
    })
}

fn collect_behavioral_changes(base: &Profile, candidate: &Profile) -> Vec<String> {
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
    fn post_states(p: &Profile) -> BTreeMap<&str, Option<&crate::runner::AccountDigest>> {
        p.outcome
            .accounts
            .iter()
            .map(|a| (a.address.as_str(), a.after.as_ref()))
            .collect()
    }
    let old = post_states(base);
    let new = post_states(candidate);
    for id in old
        .keys()
        .chain(new.keys())
        .copied()
        .collect::<BTreeSet<_>>()
    {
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
    changes
}

fn compute_synthetic_rent_changes(
    base: &Profile,
    candidate: &Profile,
) -> BTreeMap<String, (Option<u64>, Option<u64>)> {
    base.synthetic_program_rent
        .keys()
        .chain(candidate.synthetic_program_rent.keys())
        .filter_map(|k| {
            let before = base.synthetic_program_rent.get(k).copied();
            let after = candidate.synthetic_program_rent.get(k).copied();
            (before != after).then(|| (k.clone(), (before, after)))
        })
        .collect()
}

fn compute_cost_changes(base: &Profile, candidate: &Profile) -> Vec<CostChange> {
    fn named(p: &Profile) -> BTreeSet<&str> {
        p.frames
            .iter()
            .filter(|f| {
                f.sites
                    .iter()
                    .any(|s| s.source.iter().any(|l| l.function.is_some()))
            })
            .map(|f| f.program.as_str())
            .collect()
    }
    let comparable: BTreeSet<_> = named(base)
        .intersection(&named(candidate))
        .copied()
        .collect();
    let before = costs(base, &comparable);
    let after = costs(candidate, &comparable);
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
    cost_changes
}

fn program_output(p: &Profile) -> impl Iterator<Item = &str> {
    p.logs
        .iter()
        .map(String::as_str)
        .filter(|s| s.starts_with("Program log: ") || s.starts_with("Program data: "))
}

fn site_name(site: &Site) -> &str {
    site.source
        .iter()
        .find_map(|s| s.function.as_deref())
        .unwrap_or("unresolved guest code")
}

fn costs(profile: &Profile, comparable: &BTreeSet<&str>) -> BTreeMap<(String, String), (u64, u64)> {
    let mut entries = BTreeMap::new();
    let mut add = |program: &str, label: String, hits: u64, cu: u64| {
        let entry = entries.entry((program.into(), label)).or_insert((0, 0));
        entry.0 += hits;
        entry.1 += cu;
    };
    for frame in &profile.frames {
        let has_names = comparable.contains(frame.program.as_str());
        for site in &frame.sites {
            add(
                &frame.program,
                if has_names {
                    site_name(site)
                } else {
                    "guest instructions"
                }
                .to_owned(),
                site.pc_hits.values().sum(),
                site.guest_cu,
            );
        }
        for call in &frame.syscalls {
            if let Some(cu) = call.charge.exclusive_cu {
                let caller = call
                    .stack
                    .and_then(|id| id.checked_sub(1))
                    .and_then(|i| frame.stacks.get(i as usize))
                    .and_then(|caller| {
                        caller
                            .source
                            .iter()
                            .find_map(|frame| frame.function.as_deref())
                    });
                let operation = match caller.filter(|_| has_names) {
                    Some(caller) => format!("{} from {caller}", call.charge.name),
                    None => call.charge.name.clone(),
                };
                add(&frame.program, operation, 1, cu);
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
