//! Profile display labels and self-contained HTML reports.

use std::io;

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
    ("Stake11111111111111111111111111111111111111", "Stake"),
    ("Vote111111111111111111111111111111111111111", "Vote"),
    (
        "AddressLookupTab1e1111111111111111111111111",
        "Address Lookup Table",
    ),
    (
        "BPFLoaderUpgradeab1e11111111111111111111111",
        "BPF Loader Upgradeable",
    ),
    ("LoaderV411111111111111111111111111111111111", "Loader v4"),
    (
        "Ed25519SigVerify111111111111111111111111111",
        "Ed25519 Precompile",
    ),
    (
        "KeccakSecp256k11111111111111111111111111111",
        "Secp256k1 Precompile",
    ),
    (
        "Secp256r1SigVerify1111111111111111111111111",
        "Secp256r1 Precompile",
    ),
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
        "675kPX9MHTjS2zt1qfr1NYHuzeLXfQM9H24wFSUt1Mp8",
        "Raydium AMM v4",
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
        "metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s",
        "Metaplex Token Metadata",
    ),
    (
        "cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG",
        "Meteora DAMM v2",
    ),
    (
        "LBUZKhRxPF3XUpBCjp4YzTKgLccjZhTSDM9YuVaPwxo",
        "Meteora DLMM",
    ),
    ("SQDS4ep65T869zMMBKyuUq6aD6EgTu8psMjkvj52pCf", "Squads v4"),
    (
        "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44",
        "Subscriptions",
    ),
    ("PhoeNiXZ8ByJGLkxNfZRnkUfjvmuYqLR89jjFHGqdXY", "Phoenix"),
    ("dRiftyHA39MWEi3m9aunc5MzRF1JYuBsbn6VPcn33UH", "Drift"),
    (
        "KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD",
        "Kamino Lending",
    ),
];

/// Display label for a recognized program address in the terminal and HTML reports.
#[must_use]
pub fn program_name(address: &str) -> Option<&'static str> {
    PROGRAM_NAMES
        .iter()
        .find(|(id, _)| *id == address)
        .map(|(_, name)| *name)
}

/// Format a compute-unit count with comma thousands separators.
#[must_use]
pub fn units(mut cu: u64) -> String {
    let mut buf = [0u8; 26];
    let mut pos = buf.len();
    let mut digits = 0;
    loop {
        if digits > 0 && digits % 3 == 0 {
            pos -= 1;
            buf[pos] = b',';
        }
        pos -= 1;
        buf[pos] = b'0' + (cu % 10) as u8;
        cu /= 10;
        digits += 1;
        if cu == 0 {
            break;
        }
    }
    // SAFETY: `buf[pos..]` contains only ASCII digits and commas.
    std::str::from_utf8(&buf[pos..])
        .expect("ASCII digits and commas")
        .to_owned()
}

/// Format a signed compute-unit delta with an explicit sign and thousands separators.
#[must_use]
pub fn signed_units(delta: i128) -> String {
    let sign = if delta < 0 { '-' } else { '+' };
    let abs = delta.unsigned_abs();
    if let Ok(value) = u64::try_from(abs) {
        format!("{sign}{}", units(value))
    } else {
        format!("{delta:+}")
    }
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

/// Streams UTF-8 JSON into a `Vec<u8>` while escaping `<`, `>`, and `&` in one pass
/// so embedded `<script type="application/json">` blocks cannot be broken prematurely.
struct ScriptJsonWriter<'a>(&'a mut Vec<u8>);

impl io::Write for ScriptJsonWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut start = 0;
        for (i, &byte) in buf.iter().enumerate() {
            let escaped: &[u8] = match byte {
                b'<' => br"\u003c",
                b'>' => br"\u003e",
                b'&' => br"\u0026",
                _ => continue,
            };
            self.0.extend_from_slice(&buf[start..i]);
            self.0.extend_from_slice(escaped);
            start = i + 1;
        }
        self.0.extend_from_slice(&buf[start..]);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_script_json(out: &mut Vec<u8>, value: &impl Serialize) -> serde_json::Result<()> {
    serde_json::to_writer(ScriptJsonWriter(out), value)
}

/// Render an offline HTML report with the profile data embedded in the file.
///
/// # Errors
///
/// Returns an error if the flame graph fails to reconcile or JSON serialization fails.
pub fn html(profile: &Profile) -> anyhow::Result<String> {
    let root = crate::flame::graph(profile)?;
    let mut records = Vec::new();
    stack_records(&root, None, &mut records);
    let mut template = include_str!("view.html");
    let estimated = template.len()
        + include_str!("report.css").len()
        + include_str!("report_inspector.js").len()
        + include_str!("report_flame.js").len()
        + include_str!("report_tables.js").len()
        + include_str!("report.js").len()
        + records.len() * 96
        + 4096;
    let mut page = Vec::with_capacity(estimated);
    while let Some((before, rest)) = template.split_once("{{") {
        let (key, after) = rest.split_once("}}").expect("closed report placeholder");
        page.extend_from_slice(before.as_bytes());
        match key {
            "REPORT_CSS" => page.extend_from_slice(include_str!("report.css").as_bytes()),
            "PROFILE_JSON" => write_script_json(&mut page, profile)?,
            "FLAME_JSON" => write_script_json(&mut page, &records)?,
            "PROGRAM_NAMES" => write_script_json(&mut page, &PROGRAM_NAMES)?,
            "INSPECTOR_JS" => {
                page.extend_from_slice(include_str!("report_inspector.js").as_bytes())
            }
            "FLAME_JS" => page.extend_from_slice(include_str!("report_flame.js").as_bytes()),
            "TABLES_JS" => page.extend_from_slice(include_str!("report_tables.js").as_bytes()),
            "APP_JS" => page.extend_from_slice(include_str!("report.js").as_bytes()),
            _ => anyhow::bail!("unknown report placeholder: {key}"),
        }
        template = after;
    }
    page.extend_from_slice(template.as_bytes());
    Ok(String::from_utf8(page).expect("HTML report is valid UTF-8"))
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
