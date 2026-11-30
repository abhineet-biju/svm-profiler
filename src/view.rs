//! Profile display labels and self-contained HTML reports.

use serde::Serialize;

use crate::{
    flame::{FlameKind, FlameNode},
    profile::Profile,
};

const PROGRAM_NAMES: &[(&str, &str)] = &[
    ("11111111111111111111111111111111", "System"),
    (
        "ComputeBudget111111111111111111111111111111",
        "Compute Budget",
    ),
    (
        "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
        "Associated Token",
    ),
    ("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA", "Token"),
    ("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb", "Token-2022"),
    ("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr", "Memo"),
    ("Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo", "Memo v1"),
    ("JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4", "Jupiter v6"),
    (
        "CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK",
        "Raydium CLMM",
    ),
    (
        "CPMMoo8L3F4NbTegBCKVNunggL7H1ZpdTHKxQB5qKP1C",
        "Raydium CPMM",
    ),
    (
        "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc",
        "Orca Whirlpool",
    ),
    ("T1TANpTeScyeqVzzgNViGDNrkQ6qHz9KrSBS4aNXvGT", "Titan"),
    (
        "SySTEM1eSU2p4BGQfQpimFEWWSC1XDFeun3Nqzz3rT7",
        "Light System",
    ),
    (
        "compr6CUsB5m2jS4Y3831ztGSTnDpnKJTKS95d64XVq",
        "Light Account Compression",
    ),
    (
        "BGUMAp9Gq7iTEuizy4pqaxsTyUCBK68MDfK752saRPUY",
        "Metaplex Bubblegum",
    ),
    (
        "mcmt6YrQEMKw8Mw43FmpRLmf7BqRnFMKmAcbxE3xkAW",
        "Metaplex Compression",
    ),
    (
        "mnoopTCrg4p8ry25e4bcWA9XZjbNjMTfgYVGGEdRsf3",
        "Metaplex Noop",
    ),
    (
        "cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG",
        "Meteora DAMM v2",
    ),
    ("SQDS4ep65T869zMMBKyuUq6aD6EgTu8psMjkvj52pCf", "Squads v4"),
    (
        "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44",
        "Subscriptions",
    ),
];

/// Display label for a recognized program address in the terminal and HTML reports.
pub fn program_name(address: &str) -> Option<&'static str> {
    PROGRAM_NAMES
        .iter()
        .find(|(id, _)| *id == address)
        .map(|(_, name)| *name)
}

/// Format a compute-unit count for display.
pub fn units(cu: u64) -> String {
    let digits = cu.to_string();
    let mut grouped = String::new();
    for (i, digit) in digits.char_indices() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[derive(Serialize)]
struct StackRecord<'a> {
    label: &'a str,
    kind: FlameKind,
    parent: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame: Option<usize>,
    direct: String,
}

fn stack_records<'a>(node: &'a FlameNode, parent: Option<usize>, rows: &mut Vec<StackRecord<'a>>) {
    let index = rows.len();
    rows.push(StackRecord {
        label: &node.label,
        kind: node.kind,
        parent,
        frame: node.frame,
        direct: node.self_cu.to_string(),
    });
    for child in &node.children {
        stack_records(child, Some(index), rows);
    }
}

fn script_json(value: &impl Serialize) -> serde_json::Result<String> {
    // Raw script text ends at </script>, including in application/json elements.
    Ok(serde_json::to_string(value)?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026"))
}

/// Render an offline HTML report with the profile data embedded in the file.
pub fn html(profile: &Profile) -> anyhow::Result<String> {
    let root = crate::flame::graph(profile)?;
    let mut records = Vec::new();
    stack_records(&root, None, &mut records);
    let mut template = include_str!("view.html");
    let mut page = String::new();
    while let Some((before, rest)) = template.split_once("{{") {
        let (key, after) = rest.split_once("}}").expect("closed report placeholder");
        page.push_str(before);
        match key {
            "REPORT_CSS" => page.push_str(include_str!("report.css")),
            "PROFILE_JSON" => page.push_str(&script_json(profile)?),
            "FLAME_JSON" => page.push_str(&script_json(&records)?),
            "PROGRAM_NAMES" => page.push_str(&script_json(&PROGRAM_NAMES)?),
            "INSPECTOR_JS" => page.push_str(include_str!("report_inspector.js")),
            "FLAME_JS" => page.push_str(include_str!("report_flame.js")),
            "TABLES_JS" => page.push_str(include_str!("report_tables.js")),
            "APP_JS" => page.push_str(include_str!("report.js")),
            _ => anyhow::bail!("unknown report placeholder: {key}"),
        }
        template = after;
    }
    page.push_str(template);
    Ok(page)
}

#[cfg(test)]
mod tests {
    use crate::{fixture::Fixture, profile::profile};
    use std::path::Path;

    #[test]
    fn preserve_markup_inside_the_json_record() -> anyhow::Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
        let fixture = Fixture::load(&dir.join("create-ata.json"))?;
        let mut report = profile(&fixture, &dir)?;
        report.name = "report </script> & <program> {{FLAME_JSON}}".to_owned();
        let page = super::html(&report)?;
        let raw = page
            .split_once(r#"<script id="data" type="application/json">"#)
            .expect("report has a data element")
            .1
            .split_once("</script>")
            .expect("data element is closed")
            .0;
        assert!(!raw.contains('<'));
        let data: serde_json::Value = serde_json::from_str(raw)?;
        assert_eq!(data["name"], report.name);
        assert_eq!(data["transaction_cu"], report.transaction_cu);
        let graph = page
            .split_once(r#"<script id="flame-data" type="application/json">"#)
            .expect("report has a flame graph")
            .1
            .split_once("</script>")
            .expect("flame data element is closed")
            .0;
        assert!(!graph.contains('<'));
        let rows: Vec<serde_json::Value> = serde_json::from_str(graph)?;
        assert_eq!(rows[0]["label"], format!("Transaction · {}", report.name));
        assert!(rows.iter().any(|row| row["frame"] == 0));
        let total: u64 = rows
            .iter()
            .map(|row| row["direct"].as_str().unwrap().parse::<u64>().unwrap())
            .sum();
        assert_eq!(total, report.transaction_cu);
        Ok(())
    }
}
