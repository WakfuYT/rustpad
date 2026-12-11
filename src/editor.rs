use crate::buffer::{byte_of, col_at, display_col, is_word, Buffer, EditKind, Pos, Sel, TAB};
use crate::search::{self, FindSpec};
use eframe::egui::{
    self, Align2, Color32, Event, EventFilter, FontId, Id, Key, Modifiers, Pos2, Rect, ScrollArea, Sense, Stroke, Vec2,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter, Theme};
use syntect::parsing::{ParseState, ScopeStack, SyntaxSet};

const MAX_HL_LINES: usize = 200_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Cmd {
    Insert(String),
    Paste(String),
    Newline,
    Backspace,
    Delete,
    DeleteWordLeft,
    DeleteWordRight,
    Left { sel: bool, word: bool },
    Right { sel: bool, word: bool },
    Up { sel: bool },
    Down { sel: bool },
    PageUp { sel: bool },
    PageDown { sel: bool },
    Home { sel: bool },
    End { sel: bool },
    DocStart { sel: bool },
    DocEnd { sel: bool },
    ColUp,
    ColDown,
    ColLeft,
    ColRight,
    Indent,
    Outdent,
    SelectAll,
    Copy,
    Cut,
    Undo,
    Redo,
    DuplicateLine,
    DeleteLine,
    Upper,
    Lower,
    TrimTrailing,
    Escape,
    FindNext { spec: FindSpec, back: bool },
    Replace { spec: FindSpec, with: String },
    ReplaceAll { spec: FindSpec, with: String },
}

#[derive(Clone, Copy)]
pub struct Opts {
    pub auto_close: bool,
    pub use_tabs: bool,
}

pub struct EdCtx<'a> {
    pub ss: &'a SyntaxSet,
    pub theme: &'a Theme,
    pub font_size: f32,
    pub opts: Opts,
    pub completion: bool,
    pub rec: Option<&'a mut Vec<Cmd>>,
}

pub struct EdOut {
    pub offset: Vec2,
    pub view_h: f32,
    pub focused: bool,
}

struct HlCache {
    key: (String, String),
    states: Vec<(ParseState, HighlightState)>,
    spans: Vec<Vec<(Color32, usize, usize)>>,
}

struct Completion {
    items: Vec<String>,
    idx: usize,
    prefix: String,
}

#[derive(Clone, Copy)]
enum Drag {
    Normal,
    Column { line: usize, dcol: usize },
}

struct Geo {
    origin: Pos2,
    row_h: f32,
    cw: f32,
}

pub struct Editor {
    pub buf: Buffer,
    pub syntax: String,
    pub want_focus: bool,
    pub row_h: f32,
    pub page_rows: usize,
    pub last_error: Option<String>,
    hl: Option<HlCache>,
    visible: Vec<usize>,
    fold_ends: Vec<usize>,
    vis_key: (u64, u64),
    ends_rev: u64,
    max_dcol: usize,
    max_rev: u64,
    rect: Option<(usize, usize, usize, usize)>,
    drag: Option<Drag>,
    scroll_to_cursor: bool,
    comp: Option<Completion>,
    words: Vec<String>,
    words_at: Option<Instant>,
}

fn c32(c: syntect::highlighting::Color) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)
}

fn indent_width(l: &str) -> Option<usize> {
    let mut d = 0;
    for c in l.chars() {
        match c {
            ' ' => d += 1,
            '\t' => d = (d / TAB + 1) * TAB,
            _ => return Some(d),
        }
    }
    None
}

/// For every line, the exclusive end of the block it opens (0 when it opens none).
/// A block is the run of following lines indented deeper than the header.
fn compute_fold_ends(lines: &[String]) -> Vec<usize> {
    let mut ends = vec![0; lines.len()];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut prev: Option<usize> = None;
    for (j, l) in lines.iter().enumerate() {
        let Some(ij) = indent_width(l) else { continue };
        while let Some(&(t, it)) = stack.last() {
            if it < ij {
                break;
            }
            stack.pop();
            if let Some(p) = prev {
                if p > t {
                    ends[t] = p + 1;
                }
            }
        }
        stack.push((j, ij));
        prev = Some(j);
    }
    while let Some((t, _)) = stack.pop() {
        if let Some(p) = prev {
            if p > t {
                ends[t] = p + 1;
            }
        }
    }
    ends
}

fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if is_word(c) {
        1
    } else {
        2
    }
}

fn pair_of(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

fn is_closer(c: char) -> bool {
    matches!(c, ')' | ']' | '}' | '"' | '\'' | '`')
}

fn char_at(b: &Buffer, p: Pos) -> Option<char> {
    b.lines[p.line].chars().nth(p.col)
}

fn char_before(b: &Buffer, p: Pos) -> Option<char> {
    if p.col == 0 {
        None
    } else {
        b.lines[p.line].chars().nth(p.col - 1)
    }
}

fn step(b: &Buffer, p: Pos, fwd: bool) -> Pos {
    if fwd {
        if p.col < b.line_len(p.line) {
            Pos::new(p.line, p.col + 1)
        } else if p.line + 1 < b.lines.len() {
            Pos::new(p.line + 1, 0)
        } else {
            p
        }
    } else if p.col > 0 {
        Pos::new(p.line, p.col - 1)
    } else if p.line > 0 {
        Pos::new(p.line - 1, b.line_len(p.line - 1))
    } else {
        p
    }
}

fn word_jump(b: &Buffer, p: Pos, fwd: bool) -> Pos {
    let line: Vec<char> = b.lines[p.line].chars().collect();
    if fwd {
        if p.col >= line.len() {
            return step(b, p, true);
        }
        let mut i = p.col;
        while i < line.len() && line[i].is_whitespace() {
            i += 1;
        }
        if i < line.len() {
            let k = class(line[i]);
            while i < line.len() && class(line[i]) == k {
                i += 1;
            }
        }
        Pos::new(p.line, i)
    } else {
        if p.col == 0 {
            return step(b, p, false);
        }
        let mut i = p.col.min(line.len());
        while i > 0 && line[i - 1].is_whitespace() {
            i -= 1;
        }
        if i > 0 {
            let k = class(line[i - 1]);
            while i > 0 && class(line[i - 1]) == k {
                i -= 1;
            }
        }
        Pos::new(p.line, i)
    }
}

pub fn word_range(line: &str, col: usize) -> (usize, usize) {
    let cs: Vec<char> = line.chars().collect();
    let col = col.min(cs.len());
    let at_word = (col < cs.len() && is_word(cs[col])) || (col > 0 && is_word(cs[col - 1]));
    if !at_word {
        return (col, (col + 1).min(cs.len()));
    }
    let mut a = col;
    while a > 0 && is_word(cs[a - 1]) {
        a -= 1;
    }
    let mut b = col;
    while b < cs.len() && is_word(cs[b]) {
        b += 1;
    }
    (a, b)
}

fn unit(o: &Opts, dcol: usize) -> String {
    if o.use_tabs {
        "\t".into()
    } else {
        " ".repeat(TAB - dcol % TAB)
    }
}

fn key_cmd(key: Key, m: Modifiers) -> Option<Cmd> {
    let sel = m.shift;
    let ctrl = m.ctrl || m.command;
    let col = m.alt && m.shift;
    Some(match key {
        Key::ArrowLeft if col => Cmd::ColLeft,
        Key::ArrowRight if col => Cmd::ColRight,
        Key::ArrowUp if col => Cmd::ColUp,
        Key::ArrowDown if col => Cmd::ColDown,
        Key::ArrowLeft => Cmd::Left { sel, word: ctrl },
        Key::ArrowRight => Cmd::Right { sel, word: ctrl },
        Key::ArrowUp => Cmd::Up { sel },
        Key::ArrowDown => Cmd::Down { sel },
        Key::Home if ctrl => Cmd::DocStart { sel },
        Key::End if ctrl => Cmd::DocEnd { sel },
        Key::Home => Cmd::Home { sel },
        Key::End => Cmd::End { sel },
        Key::PageUp => Cmd::PageUp { sel },
        Key::PageDown => Cmd::PageDown { sel },
        Key::Backspace if ctrl => Cmd::DeleteWordLeft,
        Key::Backspace => Cmd::Backspace,
        Key::Delete if ctrl => Cmd::DeleteWordRight,
        Key::Delete => Cmd::Delete,
        Key::Enter => Cmd::Newline,
        Key::Tab if m.shift => Cmd::Outdent,
        Key::Tab => Cmd::Indent,
        Key::Escape => Cmd::Escape,
        Key::A if ctrl => Cmd::SelectAll,
        Key::Z if ctrl && m.shift => Cmd::Redo,
        Key::Z if ctrl => Cmd::Undo,
        Key::Y if ctrl => Cmd::Redo,
        Key::D if ctrl => Cmd::DuplicateLine,
        Key::L if ctrl && m.shift => Cmd::DeleteLine,
        Key::U if ctrl && m.shift => Cmd::Upper,
        Key::U if ctrl => Cmd::Lower,
        _ => return None,
    })
}

impl Editor {
    pub fn new(text: &str, syntax: String) -> Self {
        Self {
            buf: Buffer::new(text),
            syntax,
            want_focus: false,
            row_h: 16.0,
            page_rows: 20,
            last_error: None,
            hl: None,
            visible: Vec::new(),
            fold_ends: Vec::new(),
            vis_key: (u64::MAX, u64::MAX),
            ends_rev: u64::MAX,
            max_dcol: 0,
            max_rev: u64::MAX,
            rect: None,
            drag: None,
            scroll_to_cursor: false,
            comp: None,
            words: Vec::new(),
            words_at: None,
        }
    }

    fn refresh(&mut self) {
        let rev = self.buf.revision;
        if self.ends_rev != rev || self.fold_ends.len() != self.buf.lines.len() {
            self.fold_ends = compute_fold_ends(&self.buf.lines);
            self.ends_rev = rev;
        }
        if self.vis_key != (rev, self.buf.fold_rev) || self.visible.is_empty() {
            let n = self.buf.lines.len();
            let mut v = Vec::with_capacity(n);
            let mut i = 0;
            let folds = !self.buf.folds.is_empty();
            while i < n {
                v.push(i);
                if folds && self.buf.folds.contains(&i) && self.fold_ends[i] > i + 1 {
                    i = self.fold_ends[i];
                } else {
                    i += 1;
                }
            }
            self.visible = v;
            self.vis_key = (rev, self.buf.fold_rev);
        }
        if self.max_rev != rev {
            self.max_dcol = self.buf.lines.iter().map(|l| l.len() + l.matches('\t').count() * (TAB - 1)).max().unwrap_or(0);
            self.max_rev = rev;
        }
    }

    pub fn visible(&mut self) -> &[usize] {
        self.refresh();
        &self.visible
    }

    fn row_of(&self, line: usize) -> usize {
        self.visible.binary_search(&line).unwrap_or_else(|i| i.saturating_sub(1))
    }

    pub fn primary(&self) -> Sel {
        *self.buf.sels.last().expect("at least one selection")
    }

    pub fn set_syntax(&mut self, name: String) {
        self.syntax = name;
        self.hl = None;
    }

    pub fn goto(&mut self, p: Pos) {
        let p = self.buf.clamp(p);
        self.reveal(p.line);
        self.buf.sels = vec![Sel::caret(p)];
        self.scroll_to_cursor = true;
        self.want_focus = true;
    }

    pub fn select(&mut self, a: Pos, b: Pos) {
        self.reveal(a.line);
        self.buf.sels = vec![Sel::range(a, b)];
        self.scroll_to_cursor = true;
    }

    fn reveal(&mut self, line: usize) {
        self.refresh();
        let rm: Vec<usize> = self
            .buf
            .folds
            .iter()
            .copied()
            .filter(|&f| f < line && self.fold_ends.get(f).is_some_and(|&e| line < e))
            .collect();
        if !rm.is_empty() {
            for f in rm {
                self.buf.folds.remove(&f);
            }
            self.buf.fold_rev += 1;
        }
    }

    pub fn toggle_fold(&mut self, line: usize) {
        self.refresh();
        let end = self.fold_ends.get(line).copied().unwrap_or(0);
        if end <= line + 1 {
            return;
        }
        if !self.buf.folds.remove(&line) {
            self.buf.folds.insert(line);
            let hp = Pos::new(line, self.buf.line_len(line));
            for s in &mut self.buf.sels {
                if (line + 1..end).contains(&s.head.line) || (line + 1..end).contains(&s.anchor.line) {
                    *s = Sel::caret(hp);
                }
            }
            self.buf.merge_sels();
        }
        self.buf.fold_rev += 1;
    }

    pub fn fold_all(&mut self, fold: bool) {
        self.refresh();
        self.buf.folds.clear();
        if fold {
            for (i, &e) in self.fold_ends.iter().enumerate() {
                if e > i + 1 {
                    self.buf.folds.insert(i);
                }
            }
        }
        self.buf.fold_rev += 1;
        self.refresh();
        let sels: Vec<Sel> = self
            .buf
            .sels
            .iter()
            .map(|s| {
                if self.visible.binary_search(&s.head.line).is_ok() {
                    *s
                } else {
                    let l = self.visible[self.row_of(s.head.line)];
                    Sel::caret(Pos::new(l, self.buf.line_len(l)))
                }
            })
            .collect();
        self.buf.sels = sels;
        self.buf.merge_sels();
    }

    // ---------------------------------------------------------------- commands

    pub fn apply(&mut self, cmd: &Cmd, o: &Opts) -> Option<String> {
        self.refresh();
        let mut clip = None;
        match cmd {
            Cmd::Insert(t) => self.insert(t, o),
            Cmd::Paste(t) => self.paste(t),
            Cmd::Newline => self.newline(o),
            Cmd::Backspace => self.delete(false, false),
            Cmd::Delete => self.delete(true, false),
            Cmd::DeleteWordLeft => self.delete(false, true),
            Cmd::DeleteWordRight => self.delete(true, true),
            Cmd::Left { sel, word } => self.hmove(false, *sel, *word),
            Cmd::Right { sel, word } => self.hmove(true, *sel, *word),
            Cmd::Up { sel } => self.vmove(-1, *sel),
            Cmd::Down { sel } => self.vmove(1, *sel),
            Cmd::PageUp { sel } => self.vmove(-(self.page_rows as isize), *sel),
            Cmd::PageDown { sel } => self.vmove(self.page_rows as isize, *sel),
            Cmd::Home { sel } => self.home_end(false, *sel),
            Cmd::End { sel } => self.home_end(true, *sel),
            Cmd::DocStart { sel } => self.doc_edge(false, *sel),
            Cmd::DocEnd { sel } => self.doc_edge(true, *sel),
            Cmd::ColUp => self.col_move(-1, 0),
            Cmd::ColDown => self.col_move(1, 0),
            Cmd::ColLeft => self.col_move(0, -1),
            Cmd::ColRight => self.col_move(0, 1),
            Cmd::Indent => self.indent(false, o),
            Cmd::Outdent => self.indent(true, o),
            Cmd::SelectAll => {
                let end = self.buf.last_pos();
                self.buf.sels = vec![Sel::range(Pos::default(), end)];
            }
            Cmd::Copy => clip = Some(self.selected_text()),
            Cmd::Cut => {
                clip = Some(self.selected_text());
                if self.buf.sels.iter().all(|s| s.is_empty()) {
                    self.delete_lines();
                } else {
                    self.buf.begin_edit(EditKind::Other);
                    self.buf.edit_sels(|_, _, s| (!s.is_empty()).then(|| (s.start(), s.end(), String::new(), 0)));
                }
            }
            Cmd::Undo => {
                self.buf.undo();
            }
            Cmd::Redo => {
                self.buf.redo();
            }
            Cmd::DuplicateLine => self.duplicate_lines(),
            Cmd::DeleteLine => self.delete_lines(),
            Cmd::Upper => self.map_case(true),
            Cmd::Lower => self.map_case(false),
            Cmd::TrimTrailing => self.trim_trailing(),
            Cmd::Escape => {
                let s = self.primary();
                self.buf.sels = vec![Sel::caret(s.head)];
                self.comp = None;
            }
            Cmd::FindNext { spec, back } => {
                if let Err(e) = self.find(spec, *back) {
                    self.last_error = Some(e);
                }
            }
            Cmd::Replace { spec, with } => {
                if let Err(e) = self.replace_one(spec, with) {
                    self.last_error = Some(e);
                }
            }
            Cmd::ReplaceAll { spec, with } => {
                if let Err(e) = self.replace_all(spec, with) {
                    self.last_error = Some(e);
                }
            }
        }
        if !matches!(cmd, Cmd::ColUp | Cmd::ColDown | Cmd::ColLeft | Cmd::ColRight) {
            self.rect = None;
        }
        if !matches!(
            cmd,
            Cmd::Insert(_) | Cmd::Backspace | Cmd::Delete | Cmd::DeleteWordLeft | Cmd::DeleteWordRight
        ) {
            self.buf.break_undo_group();
        }
        self.scroll_to_cursor = true;
        clip.map(|c| if cfg!(windows) { c.replace('\n', "\r\n") } else { c })
    }

    fn insert(&mut self, t: &str, o: &Opts) {
        let t = crate::buffer::normalize(t);
        self.buf.begin_edit(EditKind::Typing);
        let single = {
            let mut cs = t.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        };
        let auto = o.auto_close;
        self.buf.edit_sels(|b, _, s| {
            if let (true, Some(c)) = (auto, single) {
                let next = char_at(b, s.head);
                if s.is_empty() && is_closer(c) && next == Some(c) {
                    return Some((s.head, Pos::new(s.head.line, s.head.col + 1), t.clone(), 0));
                }
                if let Some(close) = pair_of(c) {
                    let quote = c == close;
                    if !s.is_empty() && s.start().line == s.end().line {
                        let inner = b.slice(s.start(), s.end());
                        return Some((s.start(), s.end(), format!("{c}{inner}{close}"), 0));
                    }
                    let next_ok = next.map_or(true, |n| n.is_whitespace() || (is_closer(n) && n != c));
                    let prev_ok = !quote || !char_before(b, s.head).is_some_and(is_word);
                    if s.is_empty() && next_ok && prev_ok {
                        return Some((s.head, s.head, format!("{c}{close}"), 1));
                    }
                }
            }
            Some((s.start(), s.end(), t.clone(), 0))
        });
    }

    fn paste(&mut self, t: &str) {
        let t = crate::buffer::normalize(t);
        self.buf.begin_edit(EditKind::Other);
        let n = self.buf.sels.len();
        let parts: Vec<String> = t.trim_end_matches('\n').split('\n').map(String::from).collect();
        let distribute = n > 1 && parts.len() == n;
        self.buf.edit_sels(|_, i, s| {
            let text = if distribute { parts[i].clone() } else { t.clone() };
            Some((s.start(), s.end(), text, 0))
        });
    }

    fn newline(&mut self, o: &Opts) {
        self.buf.begin_edit(EditKind::Other);
        let o = *o;
        self.buf.edit_sels(|b, _, s| {
            let st = s.start();
            let ind: String = b.lines[st.line]
                .chars()
                .take(st.col)
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            let mut text = format!("\n{ind}");
            if matches!(char_before(b, st), Some('{' | '[' | '(' | ':')) {
                text.push_str(&unit(&o, display_col(&ind, usize::MAX)));
            }
            Some((st, s.end(), text, 0))
        });
    }

    fn delete(&mut self, fwd: bool, word: bool) {
        self.buf.begin_edit(EditKind::Deleting);
        self.buf.edit_sels(|b, _, s| {
            if !s.is_empty() {
                return Some((s.start(), s.end(), String::new(), 0));
            }
            let p = s.head;
            let q = if word { word_jump(b, p, fwd) } else { step(b, p, fwd) };
            if q == p {
                return None;
            }
            if !fwd && !word {
                if let (Some(prev), Some(next)) = (char_before(b, p), char_at(b, p)) {
                    if pair_of(prev) == Some(next) {
                        return Some((q, Pos::new(p.line, p.col + 1), String::new(), 0));
                    }
                }
            }
            let (a, z) = if fwd { (p, q) } else { (q, p) };
            Some((a, z, String::new(), 0))
        });
    }

    fn hmove(&mut self, fwd: bool, sel: bool, word: bool) {
        let mut sels = self.buf.sels.clone();
        for s in &mut sels {
            if !sel && !s.is_empty() && !word {
                let p = if fwd { s.end() } else { s.start() };
                *s = Sel::caret(p);
                continue;
            }
            let p = if word { word_jump(&self.buf, s.head, fwd) } else { step(&self.buf, s.head, fwd) };
            if sel {
                s.head = p;
            } else {
                *s = Sel::caret(p);
            }
            s.want = None;
        }
        self.buf.sels = sels;
        self.buf.merge_sels();
    }

    fn vmove(&mut self, delta: isize, sel: bool) {
        self.refresh();
        let last_row = self.visible.len() as isize - 1;
        let mut sels = self.buf.sels.clone();
        for s in &mut sels {
            let want = s.want.unwrap_or_else(|| display_col(&self.buf.lines[s.head.line], s.head.col));
            let row = self.row_of(s.head.line) as isize;
            let line = self.visible[(row + delta).clamp(0, last_row) as usize];
            let np = Pos::new(line, col_at(&self.buf.lines[line], want as f32));
            if sel {
                s.head = np;
            } else {
                s.anchor = np;
                s.head = np;
            }
            s.want = Some(want);
        }
        self.buf.sels = sels;
        self.buf.merge_sels();
    }

    fn home_end(&mut self, end: bool, sel: bool) {
        let mut sels = self.buf.sels.clone();
        for s in &mut sels {
            let line = &self.buf.lines[s.head.line];
            let col = if end {
                line.chars().count()
            } else {
                let fi = line.chars().take_while(|c| c.is_whitespace()).count();
                if s.head.col == fi {
                    0
                } else {
                    fi
                }
            };
            let p = Pos::new(s.head.line, col);
            if sel {
                s.head = p;
            } else {
                *s = Sel::caret(p);
            }
            s.want = None;
        }
        self.buf.sels = sels;
        self.buf.merge_sels();
    }

    fn doc_edge(&mut self, end: bool, sel: bool) {
        let p = if end { self.buf.last_pos() } else { Pos::default() };
        let mut s = self.primary();
        if sel {
            s.head = p;
            s.want = None;
        } else {
            s = Sel::caret(p);
        }
        self.buf.sels = vec![s];
    }

    fn set_rect(&mut self, al: usize, ad: usize, hl: usize, hd: usize) {
        let (lo, hi) = (al.min(hl), al.max(hl));
        self.buf.sels = (lo..=hi)
            .map(|l| {
                let line = &self.buf.lines[l];
                Sel::range(Pos::new(l, col_at(line, ad as f32)), Pos::new(l, col_at(line, hd as f32)))
            })
            .collect();
        self.rect = Some((al, ad, hl, hd));
    }

    fn col_move(&mut self, dl: isize, dc: isize) {
        let (al, ad, hl, hd) = self.rect.unwrap_or_else(|| {
            let h = self.primary().head;
            let d = display_col(&self.buf.lines[h.line], h.col);
            (h.line, d, h.line, d)
        });
        let hl = (hl as isize + dl).clamp(0, self.buf.lines.len() as isize - 1) as usize;
        let hd = (hd as isize + dc).max(0) as usize;
        self.set_rect(al, ad, hl, hd);
    }

    fn sel_lines(&self) -> BTreeSet<usize> {
        let mut lines = BTreeSet::new();
        for s in &self.buf.sels {
            let (a, b) = (s.start(), s.end());
            let last = if b.col == 0 && b.line > a.line { b.line - 1 } else { b.line };
            lines.extend(a.line..=last);
        }
        lines
    }

    fn indent(&mut self, out: bool, o: &Opts) {
        let multi = self.buf.sels.iter().any(|s| s.start().line != s.end().line);
        if !out && !multi {
            self.buf.begin_edit(EditKind::Typing);
            let o = *o;
            self.buf.edit_sels(|b, _, s| {
                let d = display_col(&b.lines[s.start().line], s.start().col);
                Some((s.start(), s.end(), unit(&o, d), 0))
            });
            return;
        }
        self.buf.begin_edit(EditKind::Other);
        let full = if o.use_tabs { "\t".to_string() } else { " ".repeat(TAB) };
        for l in self.sel_lines() {
            let (n, empty) = {
                let line = &self.buf.lines[l];
                let n = if line.starts_with('\t') {
                    1
                } else {
                    line.chars().take(TAB).take_while(|c| *c == ' ').count()
                };
                (n, line.is_empty())
            };
            if out {
                if n > 0 {
                    self.buf.replace_adjust(Pos::new(l, 0), Pos::new(l, n), "");
                }
            } else if !empty {
                self.buf.replace_adjust(Pos::new(l, 0), Pos::new(l, 0), &full);
            }
        }
    }

    fn selected_text(&self) -> String {
        if self.buf.sels.iter().all(|s| s.is_empty()) {
            let mut lines: Vec<usize> = self.buf.sels.iter().map(|s| s.head.line).collect();
            lines.sort_unstable();
            lines.dedup();
            lines.iter().map(|&l| format!("{}\n", self.buf.lines[l])).collect()
        } else {
            self.buf
                .sels
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| self.buf.slice(s.start(), s.end()))
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    fn duplicate_lines(&mut self) {
        self.buf.begin_edit(EditKind::Other);
        for l in self.sel_lines().into_iter().rev() {
            let t = format!("\n{}", self.buf.lines[l]);
            let e = Pos::new(l, self.buf.line_len(l));
            self.buf.replace_adjust(e, e, &t);
        }
    }

    fn delete_lines(&mut self) {
        self.buf.begin_edit(EditKind::Other);
        for l in self.sel_lines().into_iter().rev() {
            let n = self.buf.lines.len();
            if l + 1 < n {
                self.buf.replace_adjust(Pos::new(l, 0), Pos::new(l + 1, 0), "");
            } else if l > 0 {
                let a = Pos::new(l - 1, self.buf.line_len(l - 1));
                let b = Pos::new(l, self.buf.line_len(l));
                self.buf.replace_adjust(a, b, "");
            } else {
                let b = Pos::new(0, self.buf.line_len(0));
                self.buf.replace_adjust(Pos::default(), b, "");
            }
        }
        let sels: Vec<Sel> = self.buf.sels.iter().map(|s| Sel::caret(self.buf.clamp(s.head))).collect();
        self.buf.sels = sels;
        self.buf.merge_sels();
    }

    fn map_case(&mut self, upper: bool) {
        let old = self.buf.sels.clone();
        self.buf.begin_edit(EditKind::Other);
        self.buf.edit_sels(|b, _, s| {
            if s.is_empty() {
                return None;
            }
            let t = b.slice(s.start(), s.end());
            let t = if upper { t.to_uppercase() } else { t.to_lowercase() };
            Some((s.start(), s.end(), t, 0))
        });
        let restored: Vec<Sel> = old
            .iter()
            .map(|s| Sel::range(self.buf.clamp(s.anchor), self.buf.clamp(s.head)))
            .collect();
        self.buf.sels = restored;
    }

    fn trim_trailing(&mut self) {
        self.buf.begin_edit(EditKind::Other);
        for l in 0..self.buf.lines.len() {
            let (len, keep) = {
                let line = &self.buf.lines[l];
                (line.chars().count(), line.trim_end().chars().count())
            };
            if keep < len {
                self.buf.replace_adjust(Pos::new(l, keep), Pos::new(l, len), "");
            }
        }
    }

    // ---------------------------------------------------------------- search

    pub fn find(&mut self, spec: &FindSpec, back: bool) -> Result<bool, String> {
        let re = search::build(spec)?;
        let text = self.buf.text();
        let s = self.primary();
        let from = self.buf.pos_to_offset(if back { s.start() } else { s.end() });
        let e = |e: fancy_regex::Error| e.to_string();
        let found = if !back {
            let mut m = re.find_from_pos(&text, from).map_err(e)?.map(|m| (m.start(), m.end()));
            if let Some((a, b)) = m {
                if a == b && a == from {
                    let nx = text[from..].chars().next().map_or(text.len() + 1, |c| from + c.len_utf8());
                    m = if nx <= text.len() {
                        re.find_from_pos(&text, nx).map_err(e)?.map(|m| (m.start(), m.end()))
                    } else {
                        None
                    };
                }
            }
            if m.is_none() && spec.wrap {
                m = re.find_from_pos(&text, 0).map_err(e)?.map(|m| (m.start(), m.end()));
            }
            m
        } else {
            let mut before = None;
            let mut last = None;
            for m in re.find_iter(&text) {
                let m = m.map_err(e)?;
                if m.start() < from {
                    before = Some((m.start(), m.end()));
                }
                last = Some((m.start(), m.end()));
            }
            before.or(if spec.wrap { last } else { None })
        };
        match found {
            Some((a, b)) => {
                let (pa, pb) = (self.buf.offset_to_pos(a), self.buf.offset_to_pos(b));
                self.select(pa, pb);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn replace_one(&mut self, spec: &FindSpec, with: &str) -> Result<bool, String> {
        let re = search::build(spec)?;
        let text = self.buf.text();
        let s = self.primary();
        let (a, b) = (self.buf.pos_to_offset(s.start()), self.buf.pos_to_offset(s.end()));
        if a != b {
            if let Some(c) = re.captures_from_pos(&text, a).map_err(|e| e.to_string())? {
                let m = c.get(0).expect("group 0");
                if m.start() == a && m.end() == b {
                    let rep = search::replacement(spec, with, &c);
                    self.buf.begin_edit(EditKind::Other);
                    self.buf.sels = vec![s];
                    let ne = self.buf.replace_adjust(s.start(), s.end(), &rep);
                    self.buf.sels = vec![Sel::caret(ne)];
                }
            }
        }
        self.find(spec, false)
    }

    pub fn replace_all(&mut self, spec: &FindSpec, with: &str) -> Result<usize, String> {
        let re = search::build(spec)?;
        let text = self.buf.text();
        let (new, n) = search::replace_all(&re, &text, spec, with)?;
        if n > 0 {
            self.buf.set_text(&new);
        }
        Ok(n)
    }

    pub fn count(&self, spec: &FindSpec) -> Result<usize, String> {
        let re = search::build(spec)?;
        search::count(&re, &self.buf.text())
    }

    // ---------------------------------------------------------------- completion

    fn rebuild_words(&mut self) {
        let mut set = BTreeSet::new();
        for l in self.buf.lines.iter().take(100_000) {
            let mut w = String::new();
            for c in l.chars().chain(std::iter::once(' ')) {
                if is_word(c) {
                    w.push(c);
                } else {
                    if w.chars().count() >= 3 && !w.starts_with(|c: char| c.is_ascii_digit()) {
                        set.insert(std::mem::take(&mut w));
                    }
                    w.clear();
                }
            }
        }
        self.words = set.into_iter().collect();
        self.words_at = Some(Instant::now());
    }

    fn update_completion(&mut self, force: bool) {
        let h = self.primary().head;
        let before: Vec<char> = self.buf.lines[h.line].chars().take(h.col).collect();
        let mut i = before.len();
        while i > 0 && is_word(before[i - 1]) {
            i -= 1;
        }
        let prefix: String = before[i..].iter().collect();
        if prefix.chars().count() < 2 && !force {
            self.comp = None;
            return;
        }
        if self.words_at.map_or(true, |t| t.elapsed() > Duration::from_secs(3)) {
            self.rebuild_words();
        }
        let pl = prefix.to_lowercase();
        let items: Vec<String> = self
            .words
            .iter()
            .filter(|w| w.len() > prefix.len() && w.to_lowercase().starts_with(&pl))
            .take(200)
            .cloned()
            .collect();
        self.comp = if items.is_empty() { None } else { Some(Completion { items, idx: 0, prefix }) };
    }

    fn accept_completion(&mut self) -> Vec<Cmd> {
        let Some(c) = self.comp.take() else { return Vec::new() };
        let mut cmds: Vec<Cmd> = (0..c.prefix.chars().count()).map(|_| Cmd::Backspace).collect();
        cmds.push(Cmd::Insert(c.items[c.idx].clone()));
        cmds
    }

    // ---------------------------------------------------------------- highlighting

    fn ensure_hl(&mut self, ss: &SyntaxSet, theme: &Theme, upto: usize) {
        let name = if self.buf.lines.len() > MAX_HL_LINES { "Plain Text".to_string() } else { self.syntax.clone() };
        let key = (name.clone(), theme.name.clone().unwrap_or_default());
        let syntax = ss.find_syntax_by_name(&name).unwrap_or_else(|| ss.find_syntax_plain_text());
        let hlr = Highlighter::new(theme);
        if self.hl.as_ref().map_or(true, |h| h.key != key) {
            self.hl = Some(HlCache {
                key,
                states: vec![(ParseState::new(syntax), HighlightState::new(&hlr, ScopeStack::new()))],
                spans: Vec::new(),
            });
            self.buf.dirty_from = usize::MAX;
        }
        let df = self.buf.dirty_from;
        self.buf.dirty_from = usize::MAX;
        let h = self.hl.as_mut().expect("cache");
        if df != usize::MAX {
            h.spans.truncate(df);
            h.states.truncate(df + 1);
        }
        let upto = upto.min(self.buf.lines.len().saturating_sub(1));
        while h.spans.len() <= upto {
            let i = h.spans.len();
            let (mut ps, mut hs) = h.states[i].clone();
            let text = format!("{}\n", self.buf.lines[i]);
            let ops = ps.parse_line(&text, ss).unwrap_or_default();
            let mut v = Vec::new();
            let mut off = 0;
            for (style, piece) in HighlightIterator::new(&mut hs, &ops, &text, &hlr) {
                v.push((c32(style.foreground), off, off + piece.len()));
                off += piece.len();
            }
            h.spans.push(v);
            h.states.push((ps, hs));
        }
    }

    fn paint_line(&self, p: &egui::Painter, l: usize, at: Pos2, font: &FontId, cw: f32, fg: Color32) {
        let line = &self.buf.lines[l];
        let mut d = 0usize;
        let draw = |text: &str, color: Color32, d: &mut usize| {
            let start = *d;
            let mut s = String::with_capacity(text.len());
            for c in text.chars() {
                if c == '\t' {
                    let nd = (*d / TAB + 1) * TAB;
                    s.extend(std::iter::repeat(' ').take(nd - *d));
                    *d = nd;
                } else {
                    s.push(c);
                    *d += 1;
                }
            }
            if !s.trim().is_empty() {
                p.text(Pos2::new(at.x + start as f32 * cw, at.y), Align2::LEFT_TOP, s, font.clone(), color);
            }
        };
        match self.hl.as_ref().and_then(|h| h.spans.get(l)) {
            Some(spans) => {
                for &(c, a, b) in spans {
                    if let Some(piece) = line.get(a..b.min(line.len())) {
                        draw(piece, c, &mut d);
                    }
                }
            }
            None => draw(line, fg, &mut d),
        }
    }

    // ---------------------------------------------------------------- input

    fn hit(&self, g: &Geo, p: Pos2) -> Pos {
        let row = ((p.y - g.origin.y) / g.row_h).floor().max(0.0) as usize;
        let row = row.min(self.visible.len().saturating_sub(1));
        let line = self.visible.get(row).copied().unwrap_or(0);
        Pos::new(line, col_at(&self.buf.lines[line], (p.x - g.origin.x) / g.cw))
    }

    fn handle_mouse(&mut self, ui: &egui::Ui, resp: &egui::Response, g: &Geo, gutter_right: f32) {
        let (pressed, down, mods, ptr) =
            ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.modifiers, i.pointer.interact_pos()));
        if !down {
            self.drag = None;
        }
        let Some(p) = ptr else { return };
        let dcol_at = |x: f32| ((x - g.origin.x) / g.cw).round().max(0.0) as usize;
        if pressed && resp.hovered() {
            ui.memory_mut(|m| m.request_focus(resp.id));
            let hp = self.hit(g, p);
            if p.x < gutter_right {
                self.toggle_fold(hp.line);
                return;
            }
            self.comp = None;
            self.rect = None;
            self.buf.break_undo_group();
            if mods.alt {
                let d = dcol_at(p.x);
                self.drag = Some(Drag::Column { line: hp.line, dcol: d });
                self.set_rect(hp.line, d, hp.line, d);
            } else if mods.ctrl || mods.command {
                self.buf.sels.push(Sel::caret(hp));
                self.drag = Some(Drag::Normal);
            } else if mods.shift {
                if let Some(s) = self.buf.sels.last_mut() {
                    s.head = hp;
                    s.want = None;
                }
                self.drag = Some(Drag::Normal);
            } else {
                self.buf.sels = vec![Sel::caret(hp)];
                self.drag = Some(Drag::Normal);
            }
        } else if down {
            if let Some(d) = self.drag {
                let hp = self.hit(g, p);
                match d {
                    Drag::Normal => {
                        if let Some(s) = self.buf.sels.last_mut() {
                            s.head = hp;
                            s.want = None;
                        }
                    }
                    Drag::Column { line, dcol } => self.set_rect(line, dcol, hp.line, dcol_at(p.x)),
                }
                ui.scroll_to_rect(Rect::from_center_size(p, Vec2::splat(4.0)), None);
            }
        } else if self.drag.is_none() && !self.buf.sels.is_empty() {
            // Mouse released: drop duplicates created by ctrl+click.
            if self.rect.is_none() {
                self.buf.merge_sels();
            }
        }
        if resp.double_clicked() && !mods.alt && p.x >= gutter_right {
            let hp = self.hit(g, p);
            let (a, b) = word_range(&self.buf.lines[hp.line], hp.col);
            if let Some(s) = self.buf.sels.last_mut() {
                *s = Sel::range(Pos::new(hp.line, a), Pos::new(hp.line, b));
            }
            self.drag = None;
        }
    }

    fn collect_keys(&mut self, ui: &egui::Ui) -> (Vec<Cmd>, bool, bool) {
        let events = ui.input(|i| i.events.clone());
        let mut cmds = Vec::new();
        let mut force = false;
        let mut accepted = false;
        for ev in events {
            match ev {
                Event::Text(t) => {
                    if !t.is_empty() && t != "\n" && t != "\r" {
                        cmds.push(Cmd::Insert(t));
                    }
                }
                Event::Copy => cmds.push(Cmd::Copy),
                Event::Cut => cmds.push(Cmd::Cut),
                Event::Paste(s) => cmds.push(Cmd::Paste(s)),
                Event::Key { key, pressed: true, modifiers: m, .. } => {
                    if let Some(c) = self.comp.as_mut() {
                        let n = c.items.len();
                        match key {
                            Key::ArrowUp => {
                                c.idx = (c.idx + n - 1) % n;
                                continue;
                            }
                            Key::ArrowDown => {
                                c.idx = (c.idx + 1) % n;
                                continue;
                            }
                            Key::Enter | Key::Tab => {
                                cmds.extend(self.accept_completion());
                                accepted = true;
                                continue;
                            }
                            Key::Escape => {
                                self.comp = None;
                                continue;
                            }
                            _ => {}
                        }
                    }
                    if key == Key::Space && (m.ctrl || m.command) {
                        force = true;
                        continue;
                    }
                    if let Some(c) = key_cmd(key, m) {
                        cmds.push(c);
                    }
                }
                _ => {}
            }
        }
        (cmds, force, accepted)
    }

    fn run(&mut self, ui: &egui::Ui, cx: &mut EdCtx, cmds: Vec<Cmd>) {
        for c in cmds {
            if let Some(r) = cx.rec.as_deref_mut() {
                r.push(c.clone());
            }
            if let Some(text) = self.apply(&c, &cx.opts) {
                ui.ctx().output_mut(|o| o.copied_text = text);
            }
        }
    }

    // ---------------------------------------------------------------- ui

    pub fn ui(&mut self, ui: &mut egui::Ui, id: Id, cx: &mut EdCtx, scroll_to: Option<Vec2>) -> EdOut {
        let font = FontId::monospace(cx.font_size);
        let (row_h, cw) = ui.fonts(|f| (f.row_height(&font), f.glyph_width(&font, 'M')));
        self.row_h = row_h;
        self.refresh();

        let ts = &cx.theme.settings;
        let bg = ts.background.map(c32).unwrap_or(Color32::from_gray(30));
        let fg = ts.foreground.map(c32).unwrap_or(Color32::from_gray(210));
        let sel_bg = ts.selection.map(c32).unwrap_or(Color32::from_rgba_unmultiplied(80, 120, 200, 110));
        let caret_c = ts.caret.map(c32).unwrap_or(fg);
        let gutter_bg = ts.gutter.map(c32).unwrap_or(bg);
        let gutter_fg = ts.gutter_foreground.map(c32).unwrap_or(fg.gamma_multiply(0.45));
        let line_hl = ts.line_highlight.map(c32);

        let digits = self.buf.lines.len().to_string().len().max(3);
        let gutter_w = (digits + 3) as f32 * cw;
        let tid = id.with("text");
        if self.want_focus {
            ui.memory_mut(|m| m.request_focus(tid));
            self.want_focus = false;
        }

        let mut sa = ScrollArea::both().id_salt(id).auto_shrink([false, false]);
        if let Some(o) = scroll_to {
            sa = sa.scroll_offset(o);
        }
        let out = sa.show_viewport(ui, |ui, vp| {
            let rows = self.visible.len().max(1);
            let content = Vec2::new(
                gutter_w + (self.max_dcol + 4) as f32 * cw,
                rows as f32 * row_h + vp.height() * 0.5,
            );
            let (rect, _) = ui.allocate_exact_size(content.max(ui.available_size()), Sense::hover());
            let resp = ui.interact(rect, tid, Sense::click_and_drag());
            let clip = ui.clip_rect();
            let g = Geo { origin: rect.min + Vec2::new(gutter_w, 0.0), row_h, cw };
            self.page_rows = ((vp.height() / row_h) as usize).saturating_sub(1).max(1);

            self.handle_mouse(ui, &resp, &g, clip.left() + gutter_w);
            let focused = ui.memory(|m| m.has_focus(tid));
            if focused {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        tid,
                        EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                    )
                });
                let (cmds, force, accepted) = self.collect_keys(ui);
                let typed_word = matches!(cmds.last(), Some(Cmd::Insert(t)) if t.chars().all(is_word));
                let any = !cmds.is_empty();
                self.run(ui, cx, cmds);
                if force || (cx.completion && typed_word && !accepted) {
                    self.update_completion(force);
                } else if any {
                    self.comp = None;
                }
            }
            self.refresh();

            // ---- paint text area
            let painter = ui.painter_at(clip);
            painter.rect_filled(clip, 0.0, bg);
            let first = ((vp.min.y / row_h).floor().max(0.0) as usize).min(self.visible.len());
            let last = ((vp.max.y / row_h).ceil() as usize + 1).min(self.visible.len());
            if last > 0 {
                self.ensure_hl(cx.ss, cx.theme, self.visible[last - 1]);
            }
            let primary = self.primary();
            for r in first..last {
                let l = self.visible[r];
                let y = rect.min.y + r as f32 * row_h;
                let line = &self.buf.lines[l];
                if let (Some(c), true) = (line_hl, self.buf.sels.len() == 1 && primary.head.line == l) {
                    painter.rect_filled(
                        Rect::from_min_size(Pos2::new(clip.left(), y), Vec2::new(clip.width(), row_h)),
                        0.0,
                        c,
                    );
                }
                for s in &self.buf.sels {
                    if s.is_empty() {
                        continue;
                    }
                    let (a, b) = (s.start(), s.end());
                    if l < a.line || l > b.line {
                        continue;
                    }
                    let x0 = if l == a.line { display_col(line, a.col) } else { 0 };
                    let x1 = if l == b.line { display_col(line, b.col) } else { display_col(line, usize::MAX) + 1 };
                    painter.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(g.origin.x + x0 as f32 * cw, y),
                            Pos2::new(g.origin.x + x1 as f32 * cw, y + row_h),
                        ),
                        0.0,
                        sel_bg,
                    );
                }
                self.paint_line(&painter, l, Pos2::new(g.origin.x, y), &font, cw, fg);
                if self.buf.folds.contains(&l) && self.fold_ends[l] > l + 1 {
                    let x = g.origin.x + (display_col(line, usize::MAX) + 1) as f32 * cw;
                    let r = Rect::from_min_size(Pos2::new(x, y + 2.0), Vec2::new(cw * 4.0, row_h - 4.0));
                    painter.rect_stroke(r, 2.0, Stroke::new(1.0_f32, gutter_fg));
                    painter.text(r.center(), Align2::CENTER_CENTER, "...", font.clone(), gutter_fg);
                }
                if focused {
                    for s in &self.buf.sels {
                        if s.head.line == l {
                            let x = g.origin.x + display_col(line, s.head.col) as f32 * cw;
                            painter.rect_filled(
                                Rect::from_min_size(Pos2::new(x - 1.0, y), Vec2::new(2.0, row_h)),
                                0.0,
                                caret_c,
                            );
                        }
                    }
                }
            }

            // ---- gutter (fixed on the left of the viewport)
            let gr = Rect::from_min_max(clip.left_top(), Pos2::new(clip.left() + gutter_w, clip.bottom()));
            painter.rect_filled(gr, 0.0, gutter_bg);
            for r in first..last {
                let l = self.visible[r];
                let y = rect.min.y + r as f32 * row_h;
                painter.text(
                    Pos2::new(gr.right() - cw * 2.0, y),
                    Align2::RIGHT_TOP,
                    (l + 1).to_string(),
                    font.clone(),
                    gutter_fg,
                );
                if self.fold_ends[l] > l + 1 {
                    let m = if self.buf.folds.contains(&l) { "+" } else { "-" };
                    painter.text(Pos2::new(gr.right() - cw, y), Align2::CENTER_TOP, m, font.clone(), gutter_fg);
                }
            }

            // ---- keep caret visible
            if self.scroll_to_cursor {
                self.scroll_to_cursor = false;
                let h = primary.head;
                let x = g.origin.x + display_col(&self.buf.lines[h.line], h.col) as f32 * cw;
                let y = rect.min.y + self.row_of(h.line) as f32 * row_h;
                let cr = Rect::from_min_size(Pos2::new(x, y), Vec2::new(cw, row_h));
                ui.scroll_to_rect(cr.expand2(Vec2::new(gutter_w + cw * 2.0, 0.0)), None);
            }

            // ---- completion popup
            let mut picked = None;
            if let (true, Some(c)) = (focused, self.comp.as_ref()) {
                let h = primary.head;
                let pos = Pos2::new(
                    g.origin.x + display_col(&self.buf.lines[h.line], h.col) as f32 * cw,
                    rect.min.y + (self.row_of(h.line) + 1) as f32 * row_h,
                );
                let start = c.idx.saturating_sub(9);
                egui::Area::new(id.with("completion"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            for (i, it) in c.items.iter().enumerate().skip(start).take(10) {
                                let label = egui::RichText::new(it).font(font.clone());
                                if ui.selectable_label(i == c.idx, label).clicked() {
                                    picked = Some(i);
                                }
                            }
                        });
                    });
            }
            if let Some(i) = picked {
                if let Some(c) = self.comp.as_mut() {
                    c.idx = i;
                }
                let cmds = self.accept_completion();
                self.run(ui, cx, cmds);
                self.want_focus = true;
            }
            focused
        });

        EdOut { offset: out.state.offset, view_h: out.inner_rect.height(), focused: out.inner }
    }

    pub fn selection_chars(&self) -> usize {
        self.buf
            .sels
            .iter()
            .map(|s| {
                let (a, b) = (s.start(), s.end());
                let l = &self.buf.lines[a.line];
                if a.line == b.line {
                    b.col - a.col
                } else {
                    l[byte_of(l, a.col)..].chars().count() + 1 + (a.line + 1..b.line).map(|i| self.buf.line_len(i) + 1).sum::<usize>() + b.col
                }
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::Mode;

    fn o() -> Opts {
        Opts { auto_close: true, use_tabs: false }
    }

    #[test]
    fn multi_cursor_and_column() {
        let mut e = Editor::new("abc\ndef\nghi", "Plain Text".into());
        e.buf.sels = vec![Sel::caret(Pos::new(0, 1)), Sel::caret(Pos::new(1, 1)), Sel::caret(Pos::new(2, 1))];
        e.apply(&Cmd::Insert("X".into()), &o());
        assert_eq!(e.buf.text(), "aXbc\ndXef\ngXhi");
        e.apply(&Cmd::Newline, &o());
        assert_eq!(e.buf.lines.len(), 6);
        e.apply(&Cmd::Undo, &o());
        e.apply(&Cmd::Undo, &o());
        assert_eq!(e.buf.text(), "abc\ndef\nghi");
        e.buf.sels = vec![Sel::caret(Pos::new(0, 0))];
        e.apply(&Cmd::ColDown, &o());
        e.apply(&Cmd::ColDown, &o());
        e.apply(&Cmd::ColRight, &o());
        e.apply(&Cmd::Insert("#".into()), &o());
        assert_eq!(e.buf.text(), "#bc\n#ef\n#hi");
        e.apply(&Cmd::Paste("1\n2\n3".into()), &o());
        assert_eq!(e.buf.text(), "#1bc\n#2ef\n#3hi");
    }

    #[test]
    fn autoclose_and_fold() {
        let mut e = Editor::new("fn x() {\n    a;\n    b;\n}", "Plain Text".into());
        e.buf.sels = vec![Sel::caret(Pos::new(1, 6))];
        e.apply(&Cmd::Insert("(".into()), &o());
        assert_eq!(e.buf.lines[1], "    a;()");
        e.apply(&Cmd::Insert(")".into()), &o());
        assert_eq!(e.buf.lines[1], "    a;()");
        e.refresh();
        assert_eq!(e.fold_ends[0], 3);
        e.toggle_fold(0);
        assert_eq!(e.visible(), &[0, 3]);
    }

    #[test]
    fn regex_replace() {
        let mut e = Editor::new("foo1 bar2\nfoo3", "Plain Text".into());
        let spec = FindSpec { query: r"foo(\d)".into(), mode: Mode::Regex, ..Default::default() };
        assert_eq!(e.replace_all(&spec, r"[\1]").unwrap(), 2);
        assert_eq!(e.buf.text(), "[1] bar2\n[3]");
        let spec = FindSpec { query: r"\n".into(), mode: Mode::Extended, ..Default::default() };
        assert_eq!(e.replace_all(&spec, ", ").unwrap(), 1);
        assert_eq!(e.buf.text(), "[1] bar2, [3]");
        assert!(e.find(&FindSpec { query: "BAR".into(), ..Default::default() }, false).unwrap());
        assert_eq!(e.primary().start(), Pos::new(0, 4));
    }

    #[test]
    fn encodings() {
        for enc in crate::buffer::TextEncoding::ALL {
            let b = crate::buffer::encode("héllo", enc);
            assert_eq!(crate::buffer::decode(&b), ("héllo".to_string(), enc));
        }
    }
}
