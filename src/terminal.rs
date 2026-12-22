use std::{
    io::{self, Write},
    time::Duration,
};

use anyhow::Result;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Attribute, Color, Print, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use svm_profiler::profile::{Invocation, Profile, Site};
use unicode_width::UnicodeWidthStr;

use crate::text::{format_percent, frame_order, guest_site, program_name, safe_line, units};

pub(super) fn explore(profile: &Profile) -> Result<()> {
    terminal::enable_raw_mode()?;
    let _screen = ScreenGuard;
    execute!(io::stdout(), EnterAlternateScreen, Hide)?;
    let mut explorer = Explorer::new(profile);
    loop {
        let (width, height) = terminal::size()?;
        let rows = explorer.draw(profile, usize::from(width), usize::from(height))?;
        loop {
            if !event::poll(Duration::from_millis(500))? {
                if terminal::size()? != (width, height) {
                    break;
                }
                continue;
            }
            match event::read()? {
                Event::Resize(..) => break,
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if !explorer.navigate(key, rows) {
                        return Ok(());
                    }
                    break;
                }
                _ => {}
            }
        }
    }
}

struct ScreenGuard;

impl Drop for ScreenGuard {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            SetAttribute(Attribute::Reset),
            Show,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Tree,
    Functions,
    Syscalls,
    Logs,
    Sites,
    Phases,
}

const VIEWS: [(View, &str); 6] = [
    (View::Tree, "1 Tree"),
    (View::Functions, "2 Functions"),
    (View::Syscalls, "3 Syscalls"),
    (View::Logs, "4 Logs"),
    (View::Sites, "5 Sites"),
    (View::Phases, "6 Phases"),
];

struct Explorer<'a> {
    frames: Vec<&'a Invocation>,
    sites: Vec<&'a Site>,
    selected: usize,
    default_focus: usize,
    view: View,
    top: usize,
    pan: usize,
    filter: String,
    filtering: bool,
    color: bool,
}

impl<'a> Explorer<'a> {
    fn new(profile: &'a Profile) -> Self {
        let frames = frame_order(profile);
        let default_focus = profile
            .outcome
            .failure_path
            .last()
            .and_then(|id| frames.iter().position(|f| f.index == *id))
            .or_else(|| frames.iter().position(|f| f.succeeded == Some(false)))
            .or_else(|| {
                frames
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, f)| f.exclusive_cu.unwrap_or(0))
                    .map(|(i, _)| i)
            })
            .unwrap_or(0);
        Self {
            frames,
            sites: Vec::new(),
            selected: default_focus,
            default_focus,
            view: View::Tree,
            top: 0,
            pan: 0,
            filter: String::new(),
            filtering: false,
            color: std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
        }
    }

    fn select_view(&mut self, view: View) {
        self.view = view;
        self.top = 0;
        self.pan = 0;
    }

    fn handle_filter_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.filtering = false,
            KeyCode::Esc => {
                self.filter.clear();
                self.filtering = false;
                self.top = 0;
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.top = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filter.push(c);
                self.top = 0;
            }
            _ => {}
        }
    }

    fn navigate(&mut self, key: KeyEvent, rows: usize) -> bool {
        use KeyCode::{
            BackTab, Char, Down, End, Enter, Esc, Home, Left, PageDown, PageUp, Right, Tab, Up,
        };
        if self.filtering {
            if key.code == Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return false;
            }
            self.handle_filter_key(key);
            return true;
        }
        let previous = self.selected;
        let last_frame = self.frames.len().saturating_sub(1);
        let focus = if self.view == View::Tree {
            &mut self.selected
        } else {
            &mut self.top
        };
        match key.code {
            Char('q') => return false,
            Esc => {
                if self.filter.is_empty() {
                    return false;
                }
                self.filter.clear();
                self.top = 0;
            }
            Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
            Char('/') => self.filtering = true,
            Up | Char('k') => *focus = focus.saturating_sub(1),
            Down | Char('j') => *focus = focus.saturating_add(1),
            PageUp => *focus = focus.saturating_sub(rows.max(1)),
            PageDown => *focus = focus.saturating_add(rows.max(1)),
            Home | Char('g') => *focus = 0,
            End | Char('G') => *focus = usize::MAX,
            Char('f') => {
                self.selected = self.default_focus;
                self.top = 0;
                self.pan = 0;
            }
            Char('h') => self.pan = self.pan.saturating_sub(16),
            Char('l') => self.pan = self.pan.saturating_add(16),
            Char('[') | Char(']') => {
                self.selected = if key.code == Char('[') {
                    self.selected.saturating_sub(1)
                } else {
                    self.selected.saturating_add(1)
                };
                self.top = 0;
                self.pan = 0;
            }
            Char(c @ '1'..='6') => self.select_view(VIEWS[(c as u8 - b'1') as usize].0),
            Enter if self.view == View::Tree => self.select_view(View::Functions),
            Tab | Right | BackTab | Left => {
                let index = VIEWS.iter().position(|(v, _)| *v == self.view).unwrap_or(0);
                let step = if matches!(key.code, BackTab | Left) {
                    VIEWS.len() - 1
                } else {
                    1
                };
                self.select_view(VIEWS[(index + step) % VIEWS.len()].0);
            }
            _ => {}
        }
        self.selected = self.selected.min(last_frame);
        if self.selected != previous {
            self.sites.clear();
        }
        true
    }

    fn header(&self, profile: &Profile, frame: Option<&Invocation>, height: usize) -> Vec<String> {
        let status = if profile.outcome.error.is_some() {
            "FAILED"
        } else {
            "SUCCESS"
        };
        let mut header = vec![format!(
            "{status}   {} CU   {}",
            units(profile.transaction_cu),
            profile.name
        )];
        if height >= 14 {
            header.push(format!(
                "Slot {}   Fee {} lamports   {} invocations",
                profile.slot,
                units(profile.outcome.fee),
                self.frames.len()
            ));
            if let Some(error) = &profile.outcome.error {
                header.push(error.clone());
            }
        }
        header.push(
            VIEWS
                .iter()
                .map(|(view, label)| {
                    if *view == self.view {
                        format!("[{label}]")
                    } else {
                        (*label).to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("   "),
        );

        if let Some(f) = frame.filter(|_| self.view != View::Logs && height >= 6) {
            header.push(format!(
                "Frame [{}]  {}  ·  {} total CU ({})  ·  {} self CU",
                f.index,
                program_name(&f.program).unwrap_or("Program"),
                count(f.inclusive_cu),
                f.inclusive_cu.map_or_else(
                    || "—".into(),
                    |cu| format_percent(cu, profile.transaction_cu)
                ),
                count(f.exclusive_cu)
            ));
            if height >= 14 {
                header.push(f.program.clone());
                header.push(format!(
                    "Guest {} CU   Syscalls {} CU   Runtime {} CU",
                    units(f.guest_cu),
                    units(f.syscall_cu),
                    count(f.runtime_cu)
                ));
            }
            if height >= 10
                && let Some(failure) = &f.failure
            {
                let at = failure
                    .terminal_syscall
                    .and_then(|i| f.syscalls.get(i))
                    .map(|c| {
                        let pc = c
                            .charge
                            .pc
                            .map(|pc| format!(" (PC {pc})"))
                            .unwrap_or_default();
                        format!(" at {}{pc}", c.charge.name)
                    })
                    .unwrap_or_default();
                header.push(format!("Failed  {}{at}", failure.error));
            }
        }
        if self.filtering || !self.filter.is_empty() {
            let cursor = if self.filtering { "_" } else { "" };
            header.push(format!("Filter: /{}{} (Esc clears)", self.filter, cursor));
        }
        header
    }

    fn all_rows(
        &self,
        profile: &Profile,
        frame: Option<&Invocation>,
    ) -> (&'static str, Vec<String>, &'static str) {
        let (columns, rows, empty) = match self.view {
            View::Tree => (
                " Total CU   Share    Self CU   CPI tree",
                self.frames
                    .iter()
                    .map(|f| {
                        let name = program_name(&f.program).unwrap_or(&f.program);
                        let state = if f.succeeded == Some(false) {
                            " · failed"
                        } else {
                            ""
                        };
                        let depth = f.depth.saturating_sub(1);
                        let share = f.inclusive_cu.map_or_else(
                            || "—".into(),
                            |cu| format_percent(cu, profile.transaction_cu),
                        );
                        format!(
                            "{:>9}  {:>6}  {:>9}   {}[{}] {name}{state}",
                            count(f.inclusive_cu),
                            share,
                            count(f.exclusive_cu),
                            "  ".repeat(depth),
                            f.index
                        )
                    })
                    .collect(),
                "No invocations were recorded.",
            ),
            View::Functions => (
                "  Self CU   Total CU    Calls   Entry PC   Function",
                frame
                    .map(|f| {
                        f.functions
                            .iter()
                            .map(|fun| {
                                format!(
                                    "{:>9}  {:>9}  {:>7}  {:>9}   {}",
                                    units(fun.guest_cu + fun.syscall_cu),
                                    units(fun.inclusive_cu),
                                    units(fun.calls),
                                    fun.entry_pc,
                                    fun.name.as_deref().unwrap_or("Unnamed function")
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                "No guest functions recorded for this invocation.",
            ),
            View::Syscalls => (
                "  Self CU   Total CU        PC   Syscall",
                frame
                    .map(|f| {
                        f.syscalls
                            .iter()
                            .map(|call| {
                                let c = &call.charge;
                                let pc = c.pc.map_or_else(|| "—".to_owned(), |v| v.to_string());
                                let mut row = format!(
                                    "{:>9}  {:>9}  {pc:>8}   {}",
                                    count(c.exclusive_cu),
                                    units(c.inclusive_cu),
                                    c.name
                                );
                                if let Some(error) = &c.error {
                                    row.push_str(" · ");
                                    row.push_str(error);
                                }
                                row
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                "No syscalls recorded for this invocation.",
            ),
            View::Sites => (
                "  Self CU   Guest CU   Syscall CU   Source or PC",
                frame
                    .map(|f| {
                        self.sites
                            .iter()
                            .map(|s| {
                                format!(
                                    "{:>9}  {:>9}  {:>11}   {}",
                                    units(s.guest_cu + s.syscall_cu),
                                    units(s.guest_cu),
                                    units(s.syscall_cu),
                                    guest_site(f, s)
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                "No guest source or PC groups recorded for this invocation.",
            ),
            View::Phases => (
                "  Self CU   Guest CU   Syscall CU   Phase",
                frame
                    .map(|f| {
                        let mut rows: Vec<String> = f
                            .phases
                            .rows
                            .iter()
                            .map(|p| {
                                format!(
                                    "{:>9}  {:>9}  {:>11}   {}",
                                    units(p.guest_cu + p.syscall_cu),
                                    units(p.guest_cu),
                                    units(p.syscall_cu),
                                    p.name
                                )
                            })
                            .collect();
                        if let Some(rt) = f.phases.runtime_cu.filter(|&cu| cu > 0) {
                            rows.push(format!(
                                "{:>9}  {:>9}  {:>11}   Runtime / unresolved",
                                units(rt),
                                "—",
                                "—"
                            ));
                        }
                        rows
                    })
                    .unwrap_or_default(),
                "No framework phases recorded for this invocation.",
            ),
            View::Logs => (
                "Transaction logs",
                profile.logs.clone(),
                "No transaction logs were recorded.",
            ),
        };
        if self.filter.is_empty() || self.view == View::Tree {
            (columns, rows, empty)
        } else {
            let needle = self.filter.to_ascii_lowercase();
            let filtered = rows
                .into_iter()
                .filter(|row| row.to_ascii_lowercase().contains(&needle))
                .collect();
            (columns, filtered, "No rows match the current filter.")
        }
    }

    fn draw(&mut self, profile: &Profile, width: usize, height: usize) -> io::Result<usize> {
        let frame = self.frames.get(self.selected).copied();
        if self.view == View::Sites
            && self.sites.is_empty()
            && let Some(f) = frame
        {
            self.sites.extend(&f.sites);
            self.sites
                .sort_by_key(|s| std::cmp::Reverse(s.guest_cu + s.syscall_cu));
        }
        let header = self.header(profile, frame, height);
        let (columns, all, empty) = self.all_rows(profile, frame);
        let len = all.len();
        let body_height = height.saturating_sub(header.len() + 3);
        if self.view == View::Tree {
            self.top = self
                .top
                .min(self.selected)
                .max((self.selected + 1).saturating_sub(body_height));
        }
        self.top = self.top.min(len.saturating_sub(body_height.max(1)));
        let end = (self.top + body_height).min(len);
        let body = &all[self.top..end];
        let available = width.saturating_sub(1);
        let widest = body
            .iter()
            .chain(&header)
            .map(|line| safe_line(line).width())
            .max()
            .unwrap_or(0);
        self.pan = self.pan.min(widest.saturating_sub(available));
        let mut screen = Vec::new();
        queue!(screen, MoveTo(0, 0), Clear(ClearType::All))?;
        let mut line = |row: usize, text: &str, pan, attr| -> io::Result<()> {
            if row < height {
                queue!(screen, MoveTo(0, row as u16), SetAttribute(attr))?;
                if self.color && row == 0 {
                    let color = if profile.outcome.error.is_some() {
                        Color::Red
                    } else {
                        Color::Green
                    };
                    queue!(screen, SetForegroundColor(color))?;
                } else if self.color && attr == Attribute::Reverse {
                    queue!(screen, SetForegroundColor(Color::Cyan))?;
                }
                queue!(
                    screen,
                    Print(window(&safe_line(text), pan, available)),
                    SetAttribute(Attribute::Reset)
                )?;
            }
            Ok(())
        };
        for (row, text) in header.iter().enumerate() {
            let attr = if row == 0 {
                Attribute::Bold
            } else {
                Attribute::Reset
            };
            line(row, text, self.pan, attr)?;
        }
        line(header.len(), columns, self.pan, Attribute::Bold)?;
        if len == 0 && body_height > 0 {
            line(header.len() + 1, empty, 0, Attribute::Dim)?;
        }
        for (i, text) in body.iter().enumerate() {
            let selected = self.view == View::Tree && i + self.top == self.selected;
            line(
                header.len() + 1 + i,
                text,
                self.pan,
                if selected {
                    Attribute::Reverse
                } else {
                    Attribute::Reset
                },
            )?;
        }
        if height >= 2 && body_height > 0 && len > body_height {
            line(
                height - 2,
                &format!("{}–{end} of {len}", self.top + 1),
                0,
                Attribute::Dim,
            )?;
        }
        if height > 0 {
            let keys = if self.filtering {
                "Type to filter   Enter apply   Esc clear"
            } else if body_height == 0 {
                "q quit   Enlarge terminal to see rows"
            } else if width < 68 {
                "q quit  ↑↓ move  Tab view  / filter  [] frame  h/l pan"
            } else {
                "q quit   ↑↓/gG move   Tab/1-6 view   / filter   f focus   [ ] frame   h/l pan"
            };
            line(height - 1, keys, 0, Attribute::Dim)?;
        }
        let mut stdout = io::stdout().lock();
        stdout.write_all(&screen)?;
        stdout.flush()?;
        Ok(body_height)
    }
}

fn count(value: Option<u64>) -> String {
    value.map_or_else(|| "—".into(), units)
}

fn prefix_by_width(text: &str, width: usize) -> usize {
    if text.is_ascii() {
        return width.min(text.len());
    }
    if text.width() <= width {
        return text.len();
    }
    let mut lo = 0;
    let mut hi = text.len();
    while lo < hi {
        let mid = text.ceil_char_boundary(lo + (hi - lo).div_ceil(2));
        if text[..mid].width() <= width {
            lo = mid;
        } else {
            hi = text.floor_char_boundary(mid - 1);
        }
    }
    lo
}

fn window(line: &str, offset: usize, width: usize) -> &str {
    let mut start = if offset == 0 {
        0
    } else {
        prefix_by_width(line, offset)
    };
    if start < line.len() && line[..start].width() < offset {
        start = line.ceil_char_boundary(start + 1);
    }
    let rest = &line[start..];
    &rest[..prefix_by_width(rest, width)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panning_reveals_columns_after_wide_characters_and_emoji() {
        assert_eq!(window("中AB", 1, 3), "AB");
        assert_eq!(window("✈️X", 0, 2), "✈️");
        assert_eq!(window("✈️X", 2, 1), "X");
        assert!(window("中", 0, 1).is_empty());
    }
}
