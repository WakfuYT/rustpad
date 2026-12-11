use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

pub const TAB: usize = 4;
const UNDO_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sel {
    pub anchor: Pos,
    pub head: Pos,
    pub want: Option<usize>,
}

impl Sel {
    pub fn caret(p: Pos) -> Self {
        Self { anchor: p, head: p, want: None }
    }
    pub fn range(anchor: Pos, head: Pos) -> Self {
        Self { anchor, head, want: None }
    }
    pub fn start(&self) -> Pos {
        self.anchor.min(self.head)
    }
    pub fn end(&self) -> Pos {
        self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Ansi,
}

impl TextEncoding {
    pub const ALL: [TextEncoding; 5] = [
        Self::Utf8,
        Self::Utf8Bom,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Ansi,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8-BOM",
            Self::Utf16Le => "UTF-16 LE BOM",
            Self::Utf16Be => "UTF-16 BE BOM",
            Self::Ansi => "ANSI",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Eol {
    CrLf,
    Lf,
    Cr,
}

impl Eol {
    pub const ALL: [Eol; 3] = [Self::CrLf, Self::Lf, Self::Cr];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CrLf => "\r\n",
            Self::Lf => "\n",
            Self::Cr => "\r",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::CrLf => "Windows (CR LF)",
            Self::Lf => "Unix (LF)",
            Self::Cr => "Macintosh (CR)",
        }
    }
}

pub fn decode(bytes: &[u8]) -> (String, TextEncoding) {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (String::from_utf8_lossy(&bytes[3..]).into_owned(), TextEncoding::Utf8Bom)
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        let (s, _) = encoding_rs::UTF_16LE.decode_without_bom_handling(&bytes[2..]);
        (s.into_owned(), TextEncoding::Utf16Le)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let (s, _) = encoding_rs::UTF_16BE.decode_without_bom_handling(&bytes[2..]);
        (s.into_owned(), TextEncoding::Utf16Be)
    } else {
        match std::str::from_utf8(bytes) {
            Ok(s) => (s.to_string(), TextEncoding::Utf8),
            Err(_) => {
                let (s, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
                (s.into_owned(), TextEncoding::Ansi)
            }
        }
    }
}

pub fn encode(text: &str, enc: TextEncoding) -> Vec<u8> {
    match enc {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut v = vec![0xEF, 0xBB, 0xBF];
            v.extend_from_slice(text.as_bytes());
            v
        }
        TextEncoding::Utf16Le => {
            let mut v = vec![0xFF, 0xFE];
            for u in text.encode_utf16() {
                v.extend_from_slice(&u.to_le_bytes());
            }
            v
        }
        TextEncoding::Utf16Be => {
            let mut v = vec![0xFE, 0xFF];
            for u in text.encode_utf16() {
                v.extend_from_slice(&u.to_be_bytes());
            }
            v
        }
        TextEncoding::Ansi => {
            let (b, _, _) = encoding_rs::WINDOWS_1252.encode(text);
            b.into_owned()
        }
    }
}

pub fn detect_eol(s: &str) -> Eol {
    match s.find(|c| c == '\r' || c == '\n') {
        Some(i) if s.as_bytes()[i] == b'\r' => {
            if s.as_bytes().get(i + 1) == Some(&b'\n') {
                Eol::CrLf
            } else {
                Eol::Cr
            }
        }
        Some(_) => Eol::Lf,
        None => Eol::CrLf,
    }
}

pub fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn split_lines(text: &str) -> Vec<String> {
    normalize(text).split('\n').map(str::to_string).collect()
}

/// Visual column of a char column (tabs expanded).
pub fn display_col(line: &str, col: usize) -> usize {
    let mut d = 0;
    for c in line.chars().take(col) {
        d = if c == '\t' { (d / TAB + 1) * TAB } else { d + 1 };
    }
    d
}

/// Char column closest to a visual x position (in columns).
pub fn col_at(line: &str, x: f32) -> usize {
    let mut d = 0usize;
    for (i, c) in line.chars().enumerate() {
        let nd = if c == '\t' { (d / TAB + 1) * TAB } else { d + 1 };
        if x < (d + nd) as f32 / 2.0 {
            return i;
        }
        d = nd;
    }
    line.chars().count()
}

pub fn byte_of(line: &str, col: usize) -> usize {
    line.char_indices().nth(col).map(|(i, _)| i).unwrap_or(line.len())
}

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Moves a position to account for replacing [start, old_end) with text ending at new_end.
pub fn adjust(p: Pos, start: Pos, old_end: Pos, new_end: Pos) -> Pos {
    if p <= start {
        return p;
    }
    if p < old_end {
        return new_end;
    }
    if p.line == old_end.line {
        Pos::new(new_end.line, new_end.col + (p.col - old_end.col))
    } else {
        Pos::new(p.line - old_end.line + new_end.line, p.col)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Typing,
    Deleting,
    Other,
}

struct Snapshot {
    lines: Vec<String>,
    sels: Vec<Sel>,
    size: usize,
}

pub struct Buffer {
    pub lines: Vec<String>,
    pub sels: Vec<Sel>,
    pub folds: BTreeSet<usize>,
    pub revision: u64,
    pub fold_rev: u64,
    /// Smallest line modified since the highlighter last synced (usize::MAX = none).
    pub dirty_from: usize,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    undo_size: usize,
    last_kind: EditKind,
    last_time: Instant,
}

impl Buffer {
    pub fn new(text: &str) -> Self {
        Self {
            lines: split_lines(text),
            sels: vec![Sel::caret(Pos::default())],
            folds: BTreeSet::new(),
            revision: 0,
            fold_rev: 0,
            dirty_from: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            undo_size: 0,
            last_kind: EditKind::Other,
            last_time: Instant::now(),
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn line_len(&self, l: usize) -> usize {
        self.lines[l].chars().count()
    }

    pub fn last_pos(&self) -> Pos {
        let l = self.lines.len() - 1;
        Pos::new(l, self.line_len(l))
    }

    pub fn clamp(&self, p: Pos) -> Pos {
        let line = p.line.min(self.lines.len() - 1);
        Pos::new(line, p.col.min(self.line_len(line)))
    }

    pub fn slice(&self, a: Pos, b: Pos) -> String {
        if a.line == b.line {
            let l = &self.lines[a.line];
            return l[byte_of(l, a.col)..byte_of(l, b.col)].to_string();
        }
        let first = &self.lines[a.line];
        let mut s = first[byte_of(first, a.col)..].to_string();
        for l in a.line + 1..b.line {
            s.push('\n');
            s.push_str(&self.lines[l]);
        }
        s.push('\n');
        let last = &self.lines[b.line];
        s.push_str(&last[..byte_of(last, b.col)]);
        s
    }

    pub fn pos_to_offset(&self, p: Pos) -> usize {
        let mut o = 0;
        for l in &self.lines[..p.line] {
            o += l.len() + 1;
        }
        o + byte_of(&self.lines[p.line], p.col)
    }

    pub fn offset_to_pos(&self, off: usize) -> Pos {
        let mut o = 0;
        for (i, l) in self.lines.iter().enumerate() {
            if off <= o + l.len() {
                let b = off - o;
                let col = l.get(..b).map(|s| s.chars().count()).unwrap_or(0);
                return Pos::new(i, col);
            }
            o += l.len() + 1;
        }
        self.last_pos()
    }

    fn snapshot(&self) -> Snapshot {
        let size = self.lines.iter().map(|l| l.len() + 24).sum();
        Snapshot { lines: self.lines.clone(), sels: self.sels.clone(), size }
    }

    /// Call before any edit. Consecutive typing/deleting is grouped into one undo step.
    pub fn begin_edit(&mut self, kind: EditKind) {
        let now = Instant::now();
        if kind == EditKind::Other
            || kind != self.last_kind
            || now.duration_since(self.last_time) > Duration::from_millis(1500)
        {
            let s = self.snapshot();
            self.undo_size += s.size;
            self.undo.push(s);
            while self.undo_size > UNDO_BYTES && self.undo.len() > 1 {
                let r = self.undo.remove(0);
                self.undo_size -= r.size;
            }
        }
        self.redo.clear();
        self.last_kind = kind;
        self.last_time = now;
    }

    pub fn break_undo_group(&mut self) {
        self.last_kind = EditKind::Other;
    }

    pub fn undo(&mut self) -> bool {
        match self.undo.pop() {
            Some(s) => {
                self.undo_size -= s.size;
                let cur = self.snapshot();
                self.redo.push(cur);
                self.restore(s);
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.redo.pop() {
            Some(s) => {
                let cur = self.snapshot();
                self.undo_size += cur.size;
                self.undo.push(cur);
                self.restore(s);
                true
            }
            None => false,
        }
    }

    fn restore(&mut self, s: Snapshot) {
        self.lines = s.lines;
        self.sels = s.sels;
        self.folds.clear();
        self.fold_rev += 1;
        self.touch(0);
        self.last_kind = EditKind::Other;
    }

    fn touch(&mut self, line: usize) {
        self.revision += 1;
        self.dirty_from = self.dirty_from.min(line);
    }

    /// Replaces the whole text as one undoable step.
    pub fn set_text(&mut self, text: &str) {
        self.begin_edit(EditKind::Other);
        self.lines = split_lines(text);
        let sels: Vec<Sel> = self.sels.iter().map(|s| Sel::caret(self.clamp(s.head))).collect();
        self.sels = sels;
        self.merge_sels();
        self.folds.clear();
        self.fold_rev += 1;
        self.touch(0);
    }

    /// Raw replace of [start, end) with text (no '\r'). Returns the new end position.
    pub fn replace_raw(&mut self, start: Pos, end: Pos, text: &str) -> Pos {
        let sb = byte_of(&self.lines[start.line], start.col);
        let eb = byte_of(&self.lines[end.line], end.col);
        let prefix = self.lines[start.line][..sb].to_string();
        let suffix = self.lines[end.line][eb..].to_string();
        let parts: Vec<&str> = text.split('\n').collect();
        let n = parts.len();
        let new_end = if n == 1 {
            Pos::new(start.line, start.col + parts[0].chars().count())
        } else {
            Pos::new(start.line + n - 1, parts[n - 1].chars().count())
        };
        let mut new_lines = Vec::with_capacity(n);
        for (i, p) in parts.iter().enumerate() {
            let mut s = String::new();
            if i == 0 {
                s.push_str(&prefix);
            }
            s.push_str(p);
            if i == n - 1 {
                s.push_str(&suffix);
            }
            new_lines.push(s);
        }
        self.lines.splice(start.line..=end.line, new_lines);

        let removed = end.line - start.line;
        let added = n - 1;
        if removed != added && !self.folds.is_empty() {
            self.folds = self
                .folds
                .iter()
                .filter_map(|&f| {
                    if f <= start.line {
                        Some(f)
                    } else if f <= end.line {
                        None
                    } else {
                        Some(f - removed + added)
                    }
                })
                .collect();
            self.fold_rev += 1;
        }
        self.touch(start.line);
        new_end
    }

    /// Replace and shift every selection accordingly.
    pub fn replace_adjust(&mut self, a: Pos, b: Pos, text: &str) -> Pos {
        let ne = self.replace_raw(a, b, text);
        for s in &mut self.sels {
            s.anchor = adjust(s.anchor, a, b, ne);
            s.head = adjust(s.head, a, b, ne);
        }
        ne
    }

    /// Runs an edit at every selection. The closure returns (start, end, text, caret_back)
    /// where caret_back moves the resulting caret left by that many chars.
    pub fn edit_sels(
        &mut self,
        mut f: impl FnMut(&Buffer, usize, Sel) -> Option<(Pos, Pos, String, usize)>,
    ) {
        self.merge_sels();
        let n = self.sels.len();
        for i in 0..n {
            let s = self.sels[i];
            if let Some((a, b, text, back)) = f(self, i, s) {
                let ne = self.replace_raw(a, b, &text);
                for j in 0..n {
                    if j != i {
                        let o = self.sels[j];
                        self.sels[j].anchor = adjust(o.anchor, a, b, ne);
                        self.sels[j].head = adjust(o.head, a, b, ne);
                    }
                }
                self.sels[i] = Sel::caret(Pos::new(ne.line, ne.col.saturating_sub(back)));
            }
        }
        self.merge_sels();
    }

    pub fn merge_sels(&mut self) {
        if self.sels.is_empty() {
            self.sels.push(Sel::caret(Pos::default()));
        }
        self.sels.sort_by_key(|s| s.start());
        let mut out: Vec<Sel> = Vec::with_capacity(self.sels.len());
        for s in self.sels.drain(..) {
            if let Some(last) = out.last_mut() {
                if s.start() < last.end() || s.start() == last.start() {
                    let st = last.start().min(s.start());
                    let en = last.end().max(s.end());
                    *last = if st == en { Sel::caret(st) } else { Sel::range(st, en) };
                    continue;
                }
            }
            out.push(s);
        }
        self.sels = out;
    }
}
