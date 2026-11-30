//! Render a measured compute-unit tree as a standalone, zoomable flame graph.

use std::fmt::Write;

use anyhow::{Context, Result, ensure};

use crate::{
    flame::{FlameKind, FlameNode},
    view::units,
};

const WIDTH: u32 = 1200;
const MARGIN: u32 = 24;
const PLOT_WIDTH: u32 = WIDTH - 2 * MARGIN;
const PLOT_TOP: usize = 161;
const ROW: usize = 19;
const FOOTER: usize = 36;

struct Frame<'a> {
    node: &'a FlameNode,
    parent: Option<usize>,
    depth: usize,
    start: u64,
}

fn layout<'a>(
    node: &'a FlameNode,
    parent: Option<usize>,
    depth: usize,
    start: u64,
    frames: &mut Vec<Frame<'a>>,
) -> Result<()> {
    ensure!(
        node.invocation_self_cu
            .is_none_or(|own| own <= node.inclusive_cu),
        "invocation self CU exceeds inclusive CU for {}",
        node.label
    );
    let id = frames.len();
    if node.inclusive_cu > 0 {
        frames.push(Frame {
            node,
            parent,
            depth,
            start,
        });
    }
    let mut next = start;
    for child in &node.children {
        layout(child, Some(id), depth + 1, next, frames)?;
        next = next
            .checked_add(child.inclusive_cu)
            .context("flame graph coordinate exceeds u64")?;
    }
    ensure!(
        (next - start).checked_add(node.self_cu) == Some(node.inclusive_cu),
        "flame graph direct and child costs do not reconcile for {}",
        node.label
    );
    Ok(())
}

fn xml_text(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => escaped.push(' '),
            c => escaped.push(c),
        }
    }
    escaped
}

fn fit_label(label: &str, width: f64) -> String {
    let columns = ((width - 10.0) / 6.7) as usize;
    if label.chars().count() <= columns {
        label.to_owned()
    } else if columns >= 7 {
        let mut short: String = label.chars().take(columns - 1).collect();
        short.push('…');
        short
    } else {
        String::new()
    }
}

fn kind_class(kind: FlameKind) -> &'static str {
    match kind {
        FlameKind::Transaction => "transaction",
        FlameKind::Invocation => "invocation",
        FlameKind::Guest => "guest",
        FlameKind::Syscall => "syscall",
        FlameKind::Runtime | FlameKind::Heap => "runtime",
        FlameKind::Unattributed => "unattributed",
    }
}

/// The SVG retains its labels, geometry and CU values when scripting is unavailable.
pub fn render(root: &FlameNode) -> Result<String> {
    let mut frames = Vec::new();
    layout(root, None, 0, 0, &mut frames)?;
    let max_depth = frames.iter().map(|f| f.depth).max().unwrap_or(0);
    let bottom = PLOT_TOP + (max_depth + 1) * ROW;
    let height = bottom + FOOTER;
    let name = xml_text(&root.label);
    let total = units(root.inclusive_cu);
    let status = if root.succeeded == Some(false) {
        " · Failed"
    } else {
        ""
    };
    let mut svg = String::new();
    writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" viewBox="0 0 {WIDTH} {height}" role="group" aria-labelledby="title desc" style="display:block;width:100%;height:auto">"#
    )?;
    writeln!(
        svg,
        r#"<title id="title">{name} — Compute flame graph</title><desc id="desc">Width represents compute units. Callers are below their callees. Select a frame to zoom. Use the arrow keys to move between frames, Enter to zoom, and Escape to go back.</desc>"#
    )?;
    writeln!(svg, "<style>{}</style>", include_str!("flame_svg.css"))?;
    writeln!(
        svg,
        r##"<rect width="100%" height="100%" fill="#faf9f5"/>"##
    )?;
    writeln!(
        svg,
        r#"<g class="head"><text x="24" y="25" class="kicker">SVM PROFILER</text><text x="24" y="56" class="heading">Compute flame graph</text>
<text x="1176" y="54" text-anchor="end" class="total">{total} CU</text>
<svg x="24" y="65" width="1152" height="23"><text y="15" class="name">{name}{status}</text></svg></g>
<path d="M24 92H1176" class="rule"/>"#
    )?;
    if root.inclusive_cu == 0 {
        writeln!(
            svg,
            r#"<text x="24" y="131">No compute units were consumed.</text></svg>"#
        )?;
        return Ok(svg);
    }

    for (x, class, label) in [
        (24, "invocation", "Program"),
        (136, "guest", "Guest function"),
        (296, "syscall", "Syscall"),
        (398, "runtime", "Runtime / heap"),
        (565, "unattributed", "Unattributed"),
    ] {
        writeln!(
            svg,
            r#"<g transform="translate({x} 108)"><rect class="{class}" width="11" height="11"/><text x="17" y="10" class="legend">{label}</text></g>"#
        )?;
    }
    writeln!(
        svg,
        r#"<g id="reset" role="button" tabindex="-1" aria-disabled="true" aria-label="Reset zoom"><rect x="1080" y="101" width="96" height="25" rx="2"/><text x="1128" y="118" text-anchor="middle">Reset zoom</text></g>
<svg x="24" y="133" width="1152" height="22"><text y="15" id="detail" aria-live="polite">Select a frame to zoom. Width is proportional to CU.</text></svg>"#
    )?;
    writeln!(
        svg,
        r#"<g id="frames" data-top="{PLOT_TOP}" data-row="{ROW}" data-margin="{MARGIN}" data-width="{PLOT_WIDTH}" data-footer="{FOOTER}">"#
    )?;
    let scale = f64::from(PLOT_WIDTH) / root.inclusive_cu as f64;
    for (id, f) in frames.iter().enumerate() {
        let node = f.node;
        let class = kind_class(node.kind);
        let label = xml_text(&node.label);
        let parent = f.parent.map_or(-1, |i| i as i64);
        let depth = f.depth;
        let start = f.start;
        let cu = node.inclusive_cu;
        let own = node.self_cu;
        let x = f64::from(MARGIN) + start as f64 * scale;
        let width = cu as f64 * scale;
        let y = PLOT_TOP + (max_depth - depth) * ROW;
        let h = ROW - 1;
        let tab = if id == 0 { 0 } else { -1 };
        let status = if node.succeeded == Some(false) {
            " · failed"
        } else {
            ""
        };
        let state = if node.succeeded == Some(false) {
            " failed"
        } else {
            ""
        };
        let own_kind = if node.invocation_self_cu.is_some() {
            "invocation self"
        } else {
            "direct"
        };
        let own_value = node.invocation_self_cu.unwrap_or(own);
        let short = node
            .label
            .strip_prefix("guest ")
            .or_else(|| node.label.strip_prefix("syscall "))
            .unwrap_or(&node.label);
        let short = xml_text(&fit_label(&format!("{short}{status}"), width));
        writeln!(
            svg,
            r#"<g class="frame {class}{state}" role="button" tabindex="{tab}" data-parent="{parent}" data-depth="{depth}" data-start="{start}" data-cu="{cu}" data-self="{own}" data-own="{own_value}" data-own-kind="{own_kind}"><title>{label}{status}
{} CU inclusive · {} CU {own_kind}</title><svg x="{x}" y="{y}" width="{width}" height="{h}" overflow="hidden"><rect width="100%" height="100%"/><text x="5" y="13">{short}</text></svg></g>"#,
            units(cu),
            units(own_value)
        )?;
    }
    writeln!(
        svg,
        r#"</g><g id="axis" transform="translate(0 {bottom})"><path class="rule" d="M24 2H1176"/>"#
    )?;
    for quarter in 0..=4u32 {
        let x = MARGIN + quarter * PLOT_WIDTH / 4;
        let cu = u128::from(root.inclusive_cu) * u128::from(quarter) / 4;
        let anchor = match quarter {
            0 => "start",
            4 => "end",
            _ => "middle",
        };
        writeln!(
            svg,
            r#"<path class="rule" d="M{x} 2v4"/><text class="tick" x="{x}" y="22" text-anchor="{anchor}">{} CU</text>"#,
            units(cu as u64)
        )?;
    }
    writeln!(
        svg,
        "</g><script><![CDATA[{}]]></script></svg>",
        include_str!("flame_svg.js")
    )?;
    Ok(svg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_cost_report_keeps_guest_text_inert_and_rejects_inconsistent_weights() -> Result<()> {
        let mut root = FlameNode {
            label: "a</title><script>&\u{0}b".into(),
            kind: FlameKind::Transaction,
            frame: None,
            self_cu: 0,
            inclusive_cu: 0,
            invocation_self_cu: None,
            succeeded: Some(false),
            children: Vec::new(),
        };
        let svg = render(&root)?;
        assert!(svg.contains("a&lt;/title&gt;&lt;script&gt;&amp; b"));
        assert!(svg.contains("No compute units were consumed."));
        assert!(!svg.contains("<script>"));
        root.self_cu = u64::MAX;
        root.inclusive_cu = u64::MAX;
        root.children.push(FlameNode {
            label: "one".into(),
            kind: FlameKind::Guest,
            frame: None,
            self_cu: 1,
            inclusive_cu: 1,
            invocation_self_cu: None,
            succeeded: None,
            children: Vec::new(),
        });
        assert!(render(&root).is_err());
        Ok(())
    }
}
