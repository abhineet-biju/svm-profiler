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

fn write_xml_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push(' '),
            c => out.push(c),
        }
    }
}

fn write_fit_label(out: &mut String, label: &str, suffix: &str, width: f64) {
    if width <= 10.0 {
        return;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "width > 10.0 ensures a non-negative finite column count"
    )]
    let columns = ((width - 10.0) / 6.7) as usize;
    let total_chars = label.chars().count() + suffix.chars().count();
    if total_chars <= columns {
        write_xml_text(out, label);
        write_xml_text(out, suffix);
    } else if columns >= 7 {
        let mut remaining = columns - 1;
        for ch in label.chars().chain(suffix.chars()).take(remaining) {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => out.push(' '),
                c => out.push(c),
            }
            remaining -= 1;
        }
        let _ = remaining;
        out.push('…');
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

fn write_header(svg: &mut String, root: &FlameNode, height: usize) -> Result<()> {
    let total = units(root.inclusive_cu);
    let status = if root.succeeded == Some(false) {
        " · Failed"
    } else {
        ""
    };
    writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" viewBox="0 0 {WIDTH} {height}" role="group" aria-labelledby="title desc" style="display:block;width:100%;height:auto">"#
    )?;
    svg.push_str(r#"<title id="title">"#);
    write_xml_text(svg, &root.label);
    writeln!(
        svg,
        r#" — Compute flame graph</title><desc id="desc">Width represents compute units. Callers are below their callees. Select a frame to zoom. Use the arrow keys to move between frames, Enter to zoom, and Escape to go back.</desc>"#
    )?;
    writeln!(svg, "<style>{}</style>", include_str!("flame_svg.css"))?;
    writeln!(
        svg,
        r##"<rect width="100%" height="100%" fill="#faf9f5"/>"##
    )?;
    write!(
        svg,
        r#"<g class="head"><text x="24" y="25" class="kicker">SVM PROFILER</text><text x="24" y="56" class="heading">Compute flame graph</text>
<text x="1176" y="54" text-anchor="end" class="total">{total} CU</text>
<svg x="24" y="65" width="1152" height="23"><text y="15" class="name">"#
    )?;
    write_xml_text(svg, &root.label);
    writeln!(
        svg,
        r#"{status}</text></svg></g>
<path d="M24 92H1176" class="rule"/>"#
    )?;
    Ok(())
}

fn write_legend_and_controls(svg: &mut String) -> Result<()> {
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
    Ok(())
}

fn write_frames(
    svg: &mut String,
    frames: &[Frame<'_>],
    total_cu: u64,
    max_depth: usize,
) -> Result<()> {
    writeln!(
        svg,
        r#"<g id="frames" data-top="{PLOT_TOP}" data-row="{ROW}" data-margin="{MARGIN}" data-width="{PLOT_WIDTH}" data-footer="{FOOTER}">"#
    )?;
    #[allow(
        clippy::cast_precision_loss,
        reason = "SVG pixel coordinates need only visual floating-point precision"
    )]
    let scale = f64::from(PLOT_WIDTH) / total_cu as f64;
    let h = ROW - 1;
    for (id, f) in frames.iter().enumerate() {
        let node = f.node;
        let class = kind_class(node.kind);
        let depth = f.depth;
        let start = f.start;
        let cu = node.inclusive_cu;
        let own = node.self_cu;
        #[allow(
            clippy::cast_precision_loss,
            reason = "SVG pixel coordinates need only visual floating-point precision"
        )]
        let (x, width) = (f64::from(MARGIN) + start as f64 * scale, cu as f64 * scale);
        let y = PLOT_TOP + (max_depth - depth) * ROW;
        let tab = if id == 0 { 0 } else { -1 };
        let (status, state) = if node.succeeded == Some(false) {
            (" · failed", " failed")
        } else {
            ("", "")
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

        write!(
            svg,
            r#"<g class="frame {class}{state}" role="button" tabindex="{tab}" data-parent=""#
        )?;
        match f.parent {
            Some(parent) => write!(svg, "{parent}")?,
            None => svg.push_str("-1"),
        }
        write!(
            svg,
            r#"" data-depth="{depth}" data-start="{start}" data-cu="{cu}" data-self="{own}" data-own="{own_value}" data-own-kind="{own_kind}"><title>"#
        )?;
        write_xml_text(svg, &node.label);
        write!(
            svg,
            r#"{status}
{} CU inclusive · {} CU {own_kind}</title><svg x="{x}" y="{y}" width="{width}" height="{h}" overflow="hidden"><rect width="100%" height="100%"/><text x="5" y="13">"#,
            units(cu),
            units(own_value)
        )?;
        write_fit_label(svg, short, status, width);
        writeln!(svg, "</text></svg></g>")?;
    }
    Ok(())
}

fn write_axis(svg: &mut String, total_cu: u64, bottom: usize) -> Result<()> {
    writeln!(
        svg,
        r#"</g><g id="axis" transform="translate(0 {bottom})"><path class="rule" d="M24 2H1176"/>"#
    )?;
    for quarter in 0..=4u32 {
        let x = MARGIN + quarter * PLOT_WIDTH / 4;
        let cu = u64::try_from(u128::from(total_cu) * u128::from(quarter) / 4)
            .expect("quarter fraction fits in u64");
        let anchor = match quarter {
            0 => "start",
            4 => "end",
            _ => "middle",
        };
        writeln!(
            svg,
            r#"<path class="rule" d="M{x} 2v4"/><text class="tick" x="{x}" y="22" text-anchor="{anchor}">{} CU</text>"#,
            units(cu)
        )?;
    }
    writeln!(
        svg,
        "</g><script><![CDATA[{}]]></script></svg>",
        include_str!("flame_svg.js")
    )?;
    Ok(())
}

/// The SVG retains its labels, geometry and CU values when scripting is unavailable.
///
/// # Errors
///
/// Returns an error if the flame graph weights do not reconcile or overflow `u64`.
pub fn render(root: &FlameNode) -> Result<String> {
    let mut frames = Vec::new();
    layout(root, None, 0, 0, &mut frames)?;
    let max_depth = frames.iter().map(|f| f.depth).max().unwrap_or(0);
    let bottom = PLOT_TOP + (max_depth + 1) * ROW;
    let height = bottom + FOOTER;
    let mut svg = String::with_capacity(frames.len() * 320 + 8192);
    write_header(&mut svg, root, height)?;
    if root.inclusive_cu == 0 {
        writeln!(
            svg,
            r#"<text x="24" y="131">No compute units were consumed.</text></svg>"#
        )?;
        return Ok(svg);
    }
    write_legend_and_controls(&mut svg)?;
    write_frames(&mut svg, &frames, root.inclusive_cu, max_depth)?;
    write_axis(&mut svg, root.inclusive_cu, bottom)?;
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
