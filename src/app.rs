use crate::buffer::{self, Eol, Pos, TextEncoding};
use crate::editor::{Cmd, EdCtx, Editor, Opts};
use crate::search::{self, FindSpec, Hit, Mode, Summary};
use crate::updater::{self, Release};
use eframe::egui::{self, Color32, Key, KeyboardShortcut, Modifiers, RichText, Vec2};
use serde::{Deserialize, Serialize};
use similar::ChangeTag;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;

fn data_dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "RustPad")
        .map(|p| p.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".rustpad"))
}

pub struct Doc {
    id: u64,
    untitled: usize,
    path: Option<PathBuf>,
    ed: Editor,
    enc: TextEncoding,
    eol: Eol,
    saved_rev: u64,
    backup_rev: u64,
}

impl Doc {
    fn name(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("new {}", self.untitled))
    }
    fn dirty(&self) -> bool {
        self.ed.buf.revision != self.saved_rev
    }
}

#[derive(Default)]
struct Pane {
    tabs: Vec<u64>,
    active: usize,
    offset: Vec2,
    prev: Vec2,
    view_h: f32,
    scroll_to: Option<Vec2>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Settings {
    theme: String,
    font_size: f32,
    dark_ui: bool,
    doc_list: bool,
    doc_map: bool,
    auto_close: bool,
    completion: bool,
    use_tabs: bool,
    backup_secs: u64,
    recent: Vec<PathBuf>,
    check_updates: bool,
    find_dir: String,
    find_filters: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "base16-ocean.dark".into(),
            font_size: 14.0,
            dark_ui: true,
            doc_list: false,
            doc_map: true,
            auto_close: true,
            completion: true,
            use_tabs: false,
            backup_secs: 7,
            recent: Vec::new(),
            find_dir: String::new(),
            find_filters: "*.*".into(),
            check_updates: true,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct SessionFile {
    docs: Vec<SessionDoc>,
    panes: [Vec<usize>; 2],
    active: [usize; 2],
    focus: usize,
    split: bool,
    split_side: bool,
}

#[derive(Serialize, Deserialize)]
struct SessionDoc {
    path: Option<PathBuf>,
    backup: Option<String>,
    enc: TextEncoding,
    eol: Eol,
    syntax: String,
    line: usize,
    col: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FindTab {
    Find,
    Replace,
    Files,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FAct {
    Next,
    Prev,
    Count,
    Replace,
    ReplaceAll,
    FindFiles,
    ReplaceFiles,
}

struct FindUi {
    open: bool,
    tab: FindTab,
    spec: FindSpec,
    with: String,
    subdirs: bool,
    status: String,
    focus_query: bool,
}

enum Upd {
    Idle,
    Checking,
    Latest,
    Available(Release),
    Installing,
    Ready(PathBuf),
    Error(String),
}

enum UpdMsg {
    Checked(Result<Option<Release>, String>),
    Installed(Result<PathBuf, String>),
}

struct Results {
    title: String,
    hits: Vec<Hit>,
}

pub struct App {
    ctx: egui::Context,
    ss: SyntaxSet,
    themes: ThemeSet,
    syntax_names: Vec<String>,
    docs: Vec<Doc>,
    next_id: u64,
    panes: [Pane; 2],
    focus: usize,
    split: bool,
    split_side: bool,
    sync_scroll: bool,
    settings: Settings,
    find: FindUi,
    results: Option<Results>,
    job: Option<Receiver<Result<Summary, String>>>,
    macro_rec: Option<Vec<Cmd>>,
    macro_last: Vec<Cmd>,
    macro_win: bool,
    macro_times: u32,
    macro_eof: bool,
    style_open: bool,
    goto_open: bool,
    goto_text: String,
    confirm_close: Option<u64>,
    confirm_files: bool,
    compare: Option<Vec<(ChangeTag, String)>>,
    status: String,
    last_backup: Instant,
    title: String,
    applied_dark: Option<bool>,
    upd: Upd,
    upd_rx: Option<Receiver<UpdMsg>>,
    upd_win: bool,
    about_open: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext) -> Self {
        let dir = data_dir();
        let _ = fs::create_dir_all(dir.join("themes"));
        let _ = fs::create_dir_all(dir.join("syntaxes"));
        let _ = fs::create_dir_all(dir.join("backup"));

        let mut builder = SyntaxSet::load_defaults_newlines().into_builder();
        let _ = builder.add_from_folder(dir.join("syntaxes"), true);
        let ss = builder.build();
        let mut themes = ThemeSet::load_defaults();
        let _ = themes.add_from_folder(dir.join("themes"));
        let mut syntax_names: Vec<String> =
            ss.syntaxes().iter().filter(|s| !s.hidden).map(|s| s.name.clone()).collect();
        syntax_names.sort_by_key(|s| s.to_lowercase());
        syntax_names.dedup();

        let settings: Settings = fs::read_to_string(dir.join("settings.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            ss,
            themes,
            syntax_names,
            docs: Vec::new(),
            next_id: 1,
            panes: [Pane::default(), Pane::default()],
            focus: 0,
            split: false,
            split_side: true,
            sync_scroll: false,
            find: FindUi {
                open: false,
                tab: FindTab::Find,
                spec: FindSpec::default(),
                with: String::new(),
                subdirs: true,
                status: String::new(),
                focus_query: false,
            },
            settings,
            results: None,
            job: None,
            macro_rec: None,
            macro_last: Vec::new(),
            macro_win: false,
            macro_times: 1,
            macro_eof: false,
            style_open: false,
            goto_open: false,
            goto_text: String::new(),
            confirm_close: None,
            confirm_files: false,
            compare: None,
            status: String::new(),
            last_backup: Instant::now(),
            title: String::new(),
            applied_dark: None,
            upd: Upd::Idle,
            upd_rx: None,
            upd_win: false,
            about_open: false,
        };
        updater::cleanup();
        if app.settings.check_updates {
            app.start_check(false);
        }
        app.restore_session();
        for a in std::env::args().skip(1) {
            app.open_path(PathBuf::from(a));
        }
        app
    }

    // ------------------------------------------------------------ helpers

    fn opts(&self) -> Opts {
        Opts { auto_close: self.settings.auto_close, use_tabs: self.settings.use_tabs }
    }

    fn active_id(&self, p: usize) -> Option<u64> {
        self.panes[p].tabs.get(self.panes[p].active).copied()
    }

    fn cur_id(&self) -> Option<u64> {
        self.active_id(self.focus).or_else(|| self.active_id(0))
    }

    fn doc_mut(&mut self, id: u64) -> Option<&mut Doc> {
        self.docs.iter_mut().find(|d| d.id == id)
    }

    fn cur(&mut self) -> Option<&mut Doc> {
        let id = self.cur_id()?;
        self.doc_mut(id)
    }

    fn syntax_for(&self, path: Option<&Path>, text: &str) -> String {
        let by_path = path.and_then(|p| {
            p.extension()
                .and_then(|e| self.ss.find_syntax_by_extension(&e.to_string_lossy()))
                .or_else(|| p.file_name().and_then(|n| self.ss.find_syntax_by_extension(&n.to_string_lossy())))
        });
        by_path
            .or_else(|| self.ss.find_syntax_by_first_line(text.lines().next().unwrap_or("")))
            .unwrap_or_else(|| self.ss.find_syntax_plain_text())
            .name
            .clone()
    }

    fn push_doc(&mut self, path: Option<PathBuf>, text: &str, enc: TextEncoding, eol: Eol) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let untitled = if path.is_none() { self.next_untitled() } else { 0 };
        let syntax = self.syntax_for(path.as_deref(), text);
        let mut ed = Editor::new(text, syntax);
        ed.want_focus = true;
        self.docs.push(Doc { id, untitled, path, ed, enc, eol, saved_rev: 0, backup_rev: u64::MAX });
        id
    }

    /// Lowest "new N" number not used by an open document.
    fn next_untitled(&self) -> usize {
        let used: HashSet<usize> = self.docs.iter().filter(|d| d.path.is_none()).map(|d| d.untitled).collect();
        (1..).find(|n| !used.contains(n)).unwrap_or(1)
    }

    fn add_to_pane(&mut self, id: u64, replace_blank: bool) {
        let p = self.focus;
        if replace_blank && self.panes[p].tabs.len() == 1 {
            let cid = self.panes[p].tabs[0];
            let blank = self.docs.iter().find(|d| d.id == cid).is_some_and(|d| {
                d.path.is_none() && !d.dirty() && d.ed.buf.lines.len() == 1 && d.ed.buf.lines[0].is_empty()
            });
            if blank {
                self.panes[p].tabs.clear();
                self.docs.retain(|d| d.id != cid);
            }
        }
        self.panes[p].tabs.push(id);
        self.panes[p].active = self.panes[p].tabs.len() - 1;
    }

    fn new_doc(&mut self) {
        let id = self.push_doc(None, "", TextEncoding::Utf8, Eol::CrLf);
        self.add_to_pane(id, false);
    }

    fn activate(&mut self, id: u64) {
        for p in 0..2 {
            if let Some(i) = self.panes[p].tabs.iter().position(|&t| t == id) {
                self.panes[p].active = i;
                self.focus = p;
                if let Some(d) = self.doc_mut(id) {
                    d.ed.want_focus = true;
                }
            }
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        let path = fs::canonicalize(&path).map(strip_unc).unwrap_or(path);
        if let Some(id) = self.docs.iter().find(|d| d.path.as_ref() == Some(&path)).map(|d| d.id) {
            self.activate(id);
            return;
        }
        match fs::read(&path) {
            Ok(bytes) => {
                let (raw, enc) = buffer::decode(&bytes);
                let eol = buffer::detect_eol(&raw);
                let id = self.push_doc(Some(path.clone()), &raw, enc, eol);
                self.add_to_pane(id, true);
                self.settings.recent.retain(|p| p != &path);
                self.settings.recent.insert(0, path);
                self.settings.recent.truncate(12);
            }
            Err(e) => {
                self.status = format!("Cannot open {}: {e}", path.display());
                self.settings.recent.retain(|p| p != &path);
            }
        }
    }

    fn open_dialog(&mut self) {
        if let Some(files) = rfd::FileDialog::new().pick_files() {
            for f in files {
                self.open_path(f);
            }
        }
    }

    fn save(&mut self, id: u64, save_as: bool) -> bool {
        let Some(doc) = self.docs.iter().find(|d| d.id == id) else { return false };
        let path = match (save_as, doc.path.clone()) {
            (false, Some(p)) => p,
            _ => {
                let mut dlg = rfd::FileDialog::new().set_file_name(doc.name());
                if let Some(dir) = doc.path.as_ref().and_then(|p| p.parent()) {
                    dlg = dlg.set_directory(dir);
                }
                match dlg.save_file() {
                    Some(p) => p,
                    None => return false,
                }
            }
        };
        let text = doc.ed.buf.lines.join(doc.eol.as_str());
        let bytes = buffer::encode(&text, doc.enc);
        let new_syntax = (doc.path.as_ref() != Some(&path)).then(|| self.syntax_for(Some(&path), &text));
        match fs::write(&path, bytes) {
            Ok(()) => {
                let doc = self.doc_mut(id).expect("doc exists");
                doc.saved_rev = doc.ed.buf.revision;
                doc.path = Some(path);
                if let Some(s) = new_syntax {
                    doc.ed.set_syntax(s);
                }
                true
            }
            Err(e) => {
                self.status = format!("Save failed: {e}");
                false
            }
        }
    }

    fn save_all(&mut self) {
        let ids: Vec<u64> = self.docs.iter().filter(|d| d.dirty()).map(|d| d.id).collect();
        for id in ids {
            self.save(id, false);
        }
    }

    fn close_tab(&mut self, id: u64, force: bool) {
        if !force && self.docs.iter().any(|d| d.id == id && d.dirty()) {
            self.activate(id);
            self.confirm_close = Some(id);
            return;
        }
        for p in &mut self.panes {
            if let Some(i) = p.tabs.iter().position(|&t| t == id) {
                p.tabs.remove(i);
                if p.active >= p.tabs.len() {
                    p.active = p.tabs.len().saturating_sub(1);
                }
            }
        }
        self.docs.retain(|d| d.id != id);
        if self.panes[0].tabs.is_empty() && !self.panes[1].tabs.is_empty() {
            self.panes.swap(0, 1);
        }
        if self.panes[1].tabs.is_empty() {
            self.split = false;
            self.focus = 0;
        }
        if self.panes[0].tabs.is_empty() {
            self.focus = 0;
        }
    }

    fn close_all(&mut self) {
        let ids: Vec<u64> = self.docs.iter().map(|d| d.id).collect();
        for id in ids {
            if self.docs.iter().any(|d| d.id == id && d.dirty()) {
                continue;
            }
            self.close_tab(id, true);
        }
        if self.docs.iter().any(|d| d.dirty()) {
            self.status = "Unsaved documents were left open".into();
        }
    }

    fn move_to_other(&mut self, id: u64) {
        let Some(p) = (0..2).find(|&p| self.panes[p].tabs.contains(&id)) else { return };
        if self.panes[p].tabs.len() == 1 && p == 0 && self.panes[1].tabs.is_empty() {
            self.status = "Open another document before splitting".into();
            return;
        }
        let o = 1 - p;
        let i = self.panes[p].tabs.iter().position(|&t| t == id).expect("tab");
        self.panes[p].tabs.remove(i);
        if self.panes[p].active >= self.panes[p].tabs.len() {
            self.panes[p].active = self.panes[p].tabs.len().saturating_sub(1);
        }
        self.panes[o].tabs.push(id);
        self.panes[o].active = self.panes[o].tabs.len() - 1;
        if self.panes[0].tabs.is_empty() {
            self.panes.swap(0, 1);
        }
        self.split = !self.panes[1].tabs.is_empty();
        self.activate(id);
    }

    fn set_split(&mut self, on: bool) {
        if on {
            if self.panes[1].tabs.is_empty() {
                if let Some(id) = self.active_id(0) {
                    self.move_to_other(id);
                }
            }
        } else {
            let tabs = std::mem::take(&mut self.panes[1].tabs);
            self.panes[0].tabs.extend(tabs);
            self.split = false;
            self.focus = 0;
        }
    }

    fn cycle_tab(&mut self, delta: isize) {
        let p = &mut self.panes[self.focus];
        if p.tabs.is_empty() {
            return;
        }
        let n = p.tabs.len() as isize;
        p.active = ((p.active as isize + delta).rem_euclid(n)) as usize;
        let id = p.tabs[p.active];
        if let Some(d) = self.doc_mut(id) {
            d.ed.want_focus = true;
        }
    }

    fn run_cmd(&mut self, cmd: Cmd) {
        if let Some(r) = &mut self.macro_rec {
            r.push(cmd.clone());
        }
        let opts = self.opts();
        let mut clip = None;
        if let Some(d) = self.cur() {
            clip = d.ed.apply(&cmd, &opts);
            d.ed.want_focus = true;
        }
        if let Some(c) = clip {
            self.ctx.output_mut(|o| o.copied_text = c);
        }
    }

    fn play_macro(&mut self, times: u32, until_eof: bool) {
        if self.macro_rec.is_some() || self.macro_last.is_empty() {
            return;
        }
        let cmds = self.macro_last.clone();
        let opts = self.opts();
        let Some(d) = self.cur() else { return };
        let runs = if until_eof { 1_000_000 } else { times.max(1) };
        for _ in 0..runs {
            let before = d.ed.primary().head;
            for c in &cmds {
                d.ed.apply(c, &opts);
            }
            let after = d.ed.primary().head;
            if until_eof && (after == before || after.line + 1 >= d.ed.buf.lines.len()) {
                break;
            }
        }
        d.ed.want_focus = true;
    }

    // ------------------------------------------------------------ session

    fn write_session(&mut self, path: &Path, backups: bool) {
        let bdir = data_dir().join("backup");
        let mut keep = HashSet::new();
        let mut docs = Vec::new();
        for d in &mut self.docs {
            let backup = if backups && d.dirty() {
                let name = format!("{}.txt", d.id);
                if d.backup_rev != d.ed.buf.revision {
                    let _ = fs::write(bdir.join(&name), d.ed.buf.text());
                    d.backup_rev = d.ed.buf.revision;
                }
                keep.insert(name.clone());
                Some(name)
            } else {
                None
            };
            if d.path.is_none() && backup.is_none() && !backups {
                continue;
            }
            let h = d.ed.primary().head;
            docs.push((d.id, SessionDoc {
                path: d.path.clone(),
                backup,
                enc: d.enc,
                eol: d.eol,
                syntax: d.ed.syntax.clone(),
                line: h.line,
                col: h.col,
            }));
        }
        let index = |id: &u64| docs.iter().position(|(i, _)| i == id);
        let panes = [
            self.panes[0].tabs.iter().filter_map(index).collect(),
            self.panes[1].tabs.iter().filter_map(index).collect(),
        ];
        let sf = SessionFile {
            panes,
            active: [self.panes[0].active, self.panes[1].active],
            focus: self.focus,
            split: self.split,
            split_side: self.split_side,
            docs: docs.into_iter().map(|(_, d)| d).collect(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&sf) {
            let _ = fs::write(path, json);
        }
        if backups {
            if let Ok(rd) = fs::read_dir(&bdir) {
                for e in rd.flatten() {
                    if !keep.contains(&e.file_name().to_string_lossy().into_owned()) {
                        let _ = fs::remove_file(e.path());
                    }
                }
            }
        }
    }

    fn save_state(&mut self) {
        let dir = data_dir();
        self.write_session(&dir.join("session.json"), true);
        if let Ok(json) = serde_json::to_string_pretty(&self.settings) {
            let _ = fs::write(dir.join("settings.json"), json);
        }
    }

    fn restore_session(&mut self) {
        let dir = data_dir();
        let Ok(s) = fs::read_to_string(dir.join("session.json")) else { return };
        let Ok(sf) = serde_json::from_str::<SessionFile>(&s) else { return };
        let mut ids = Vec::new();
        for sd in sf.docs {
            let from_backup = sd.backup.as_ref().and_then(|b| fs::read_to_string(dir.join("backup").join(b)).ok());
            let id = match from_backup {
                Some(text) => {
                    let id = self.push_doc(sd.path.clone(), &text, sd.enc, sd.eol);
                    if let Some(d) = self.doc_mut(id) {
                        d.saved_rev = u64::MAX;
                    }
                    Some(id)
                }
                None => sd.path.as_ref().and_then(|p| fs::read(p).ok()).map(|bytes| {
                    let (raw, enc) = buffer::decode(&bytes);
                    let eol = buffer::detect_eol(&raw);
                    self.push_doc(sd.path.clone(), &raw, enc, eol)
                }),
            };
            if let Some(id) = id {
                let has_syntax = self.ss.find_syntax_by_name(&sd.syntax).is_some();
                if let Some(d) = self.doc_mut(id) {
                    if has_syntax {
                        d.ed.set_syntax(sd.syntax.clone());
                    }
                    d.ed.goto(Pos::new(sd.line, sd.col));
                }
            }
            ids.push(id);
        }
        for p in 0..2 {
            self.panes[p].tabs = sf.panes[p].iter().filter_map(|&i| ids.get(i).copied().flatten()).collect();
            self.panes[p].active = sf.active[p].min(self.panes[p].tabs.len().saturating_sub(1));
        }
        let placed: HashSet<u64> = self.panes.iter().flat_map(|p| p.tabs.iter().copied()).collect();
        for d in &self.docs {
            if !placed.contains(&d.id) {
                self.panes[0].tabs.push(d.id);
            }
        }
        if self.panes[0].tabs.is_empty() {
            self.panes.swap(0, 1);
        }
        self.split = sf.split && !self.panes[1].tabs.is_empty();
        self.split_side = sf.split_side;
        self.focus = if self.split { sf.focus.min(1) } else { 0 };
    }

    fn load_session_dialog(&mut self) {
        let Some(p) = rfd::FileDialog::new().add_filter("Session", &["json"]).pick_file() else { return };
        let Ok(s) = fs::read_to_string(&p) else { return };
        match serde_json::from_str::<SessionFile>(&s) {
            Ok(sf) => {
                for d in sf.docs {
                    if let Some(path) = d.path {
                        self.open_path(path);
                    }
                }
            }
            Err(e) => self.status = format!("Invalid session file: {e}"),
        }
    }

    // ------------------------------------------------------------ find

    fn open_find(&mut self, tab: FindTab) {
        self.find.open = true;
        self.find.tab = tab;
        self.find.focus_query = true;
        if let Some(d) = self.cur() {
            let s = d.ed.primary();
            if !s.is_empty() && s.start().line == s.end().line {
                let t = d.ed.buf.slice(s.start(), s.end());
                self.find.spec.query = t;
            }
        }
    }

    fn do_find(&mut self, a: FAct) {
        let spec = self.find.spec.clone();
        let with = self.find.with.clone();
        let rec = |app: &mut Self, c: Cmd| {
            if let Some(r) = &mut app.macro_rec {
                r.push(c);
            }
        };
        let msg = match a {
            FAct::Next | FAct::Prev => {
                let back = a == FAct::Prev;
                rec(self, Cmd::FindNext { spec: spec.clone(), back });
                match self.cur().map(|d| d.ed.find(&spec, back)) {
                    Some(Ok(true)) => String::new(),
                    Some(Ok(false)) => format!("Cannot find \"{}\"", spec.query),
                    Some(Err(e)) => e,
                    None => String::new(),
                }
            }
            FAct::Count => match self.cur().map(|d| d.ed.count(&spec)) {
                Some(Ok(n)) => format!("Count: {n} matches"),
                Some(Err(e)) => e,
                None => String::new(),
            },
            FAct::Replace => {
                rec(self, Cmd::Replace { spec: spec.clone(), with: with.clone() });
                match self.cur().map(|d| d.ed.replace_one(&spec, &with)) {
                    Some(Ok(true)) => String::new(),
                    Some(Ok(false)) => "No more matches".into(),
                    Some(Err(e)) => e,
                    None => String::new(),
                }
            }
            FAct::ReplaceAll => {
                rec(self, Cmd::ReplaceAll { spec: spec.clone(), with: with.clone() });
                match self.cur().map(|d| d.ed.replace_all(&spec, &with)) {
                    Some(Ok(n)) => format!("Replaced {n} occurrences"),
                    Some(Err(e)) => e,
                    None => String::new(),
                }
            }
            FAct::FindFiles | FAct::ReplaceFiles => {
                if self.job.is_some() {
                    return;
                }
                let dir = PathBuf::from(self.settings.find_dir.trim());
                if !dir.is_dir() {
                    self.find.status = "Choose an existing directory".into();
                    return;
                }
                let filters = self.settings.find_filters.clone();
                let subdirs = self.find.subdirs;
                let rep = (a == FAct::ReplaceFiles).then_some(with);
                let (tx, rx) = channel();
                let ctx = self.ctx.clone();
                std::thread::spawn(move || {
                    let r = search::search_files(&dir, &filters, subdirs, &spec, rep.as_deref());
                    let _ = tx.send(r);
                    ctx.request_repaint();
                });
                self.job = Some(rx);
                "Searching...".into()
            }
        };
        self.find.status = msg;
    }

    fn poll_job(&mut self) {
        let Some(rx) = &self.job else { return };
        let Ok(r) = rx.try_recv() else { return };
        self.job = None;
        match r {
            Ok(sum) => {
                let mut title = format!("{} hits in {} files searched", sum.hits.len(), sum.files);
                if sum.replaced > 0 {
                    title.push_str(&format!(", {} replacements in {} files", sum.replaced, sum.changed.len()));
                }
                if !sum.errors.is_empty() {
                    title.push_str(&format!(", {} errors", sum.errors.len()));
                }
                self.find.status = title.clone();
                for path in &sum.changed {
                    let reload = self.docs.iter().find(|d| d.path.as_ref() == Some(path) && !d.dirty()).map(|d| d.id);
                    if let (Some(id), Ok(bytes)) = (reload, fs::read(path)) {
                        let (raw, _) = buffer::decode(&bytes);
                        if let Some(d) = self.doc_mut(id) {
                            d.ed.buf.set_text(&raw);
                            d.saved_rev = d.ed.buf.revision;
                        }
                    }
                }
                self.results = Some(Results { title, hits: sum.hits });
            }
            Err(e) => self.find.status = e,
        }
    }

    // ------------------------------------------------------------ tools

    fn start_check(&mut self, manual: bool) {
        if self.upd_rx.is_some() {
            return;
        }
        if manual {
            self.upd = Upd::Checking;
            self.upd_win = true;
        }
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(UpdMsg::Checked(updater::check()));
            ctx.request_repaint();
        });
        self.upd_rx = Some(rx);
    }

    fn start_install(&mut self) {
        let Upd::Available(rel) = &self.upd else { return };
        let rel = rel.clone();
        self.upd = Upd::Installing;
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(UpdMsg::Installed(updater::install(&rel)));
            ctx.request_repaint();
        });
        self.upd_rx = Some(rx);
    }

    fn poll_update(&mut self) {
        let Some(rx) = &self.upd_rx else { return };
        let Ok(msg) = rx.try_recv() else { return };
        self.upd_rx = None;
        let manual = self.upd_win;
        self.upd = match msg {
            UpdMsg::Checked(Ok(Some(rel))) => Upd::Available(rel),
            UpdMsg::Checked(Ok(None)) => Upd::Latest,
            UpdMsg::Checked(Err(e)) if manual => Upd::Error(e),
            UpdMsg::Checked(Err(_)) => Upd::Idle,
            UpdMsg::Installed(Ok(exe)) => Upd::Ready(exe),
            UpdMsg::Installed(Err(e)) => Upd::Error(e),
        };
    }

    fn restart_into(&mut self, exe: &Path) {
        self.save_state();
        match std::process::Command::new(exe).spawn() {
            Ok(_) => std::process::exit(0),
            Err(e) => self.upd = Upd::Error(format!("Updated, but could not restart: {e}. Start RustPad again manually.")),
        }
    }

    fn update_window(&mut self, ctx: &egui::Context) {
        if !self.upd_win {
            return;
        }
        let mut open = true;
        let mut install = false;
        let mut restart = None;
        let mut retry = false;
        egui::Window::new("Updates")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.label(format!("Installed version: {}", updater::VERSION));
                ui.add_space(6.0);
                match &self.upd {
                    Upd::Idle | Upd::Checking => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Checking for updates...");
                        });
                    }
                    Upd::Latest => {
                        ui.label("You have the latest version.");
                    }
                    Upd::Available(rel) => {
                        ui.label(RichText::new(format!("Version {} is available.", rel.version)).strong());
                        if !rel.notes.trim().is_empty() {
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                                ui.label(rel.notes.trim());
                            });
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui.button("Update now").clicked() {
                                install = true;
                            }
                            if ui.link("Release page").clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(&rel.page));
                            }
                        });
                    }
                    Upd::Installing => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Downloading and installing...");
                        });
                    }
                    Upd::Ready(exe) => {
                        ui.label("Update installed. Restart RustPad to use the new version.");
                        ui.label(RichText::new("Your open files and unsaved changes are kept.").weak());
                        if ui.button("Restart now").clicked() {
                            restart = Some(exe.clone());
                        }
                    }
                    Upd::Error(e) => {
                        ui.label(RichText::new(e).color(Color32::from_rgb(220, 90, 90)));
                        ui.horizontal(|ui| {
                            if ui.button("Try again").clicked() {
                                retry = true;
                            }
                            if ui.link("Download manually").clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(updater::releases_page()));
                            }
                        });
                    }
                }
                ui.separator();
                ui.checkbox(&mut self.settings.check_updates, "Check for updates when RustPad starts");
            });
        if !open && !matches!(self.upd, Upd::Installing) {
            self.upd_win = false;
        }
        if install {
            self.start_install();
        }
        if retry {
            self.start_check(true);
        }
        if let Some(exe) = restart {
            self.restart_into(&exe);
        }
    }

    fn json(&mut self, mode: u8) {
        let Some(d) = self.cur() else { return };
        let text = d.ed.buf.text();
        let msg = match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) => match mode {
                0 => {
                    d.ed.buf.set_text(&serde_json::to_string_pretty(&v).unwrap_or(text));
                    "JSON formatted".to_string()
                }
                1 => {
                    d.ed.buf.set_text(&serde_json::to_string(&v).unwrap_or(text));
                    "JSON minified".to_string()
                }
                _ => "JSON is valid".to_string(),
            },
            Err(e) => {
                d.ed.goto(Pos::new(e.line().saturating_sub(1), e.column().saturating_sub(1)));
                format!("Invalid JSON: {e}")
            }
        };
        self.status = msg;
    }

    fn compare_views(&mut self) {
        let (Some(a), Some(b)) = (self.active_id(0), self.active_id(1)) else {
            self.status = "Compare needs one document in each view (right-click a tab > Move to Other View)".into();
            return;
        };
        let ta = self.docs.iter().find(|d| d.id == a).map(|d| d.ed.buf.text()).unwrap_or_default();
        let tb = self.docs.iter().find(|d| d.id == b).map(|d| d.ed.buf.text()).unwrap_or_default();
        let diff = similar::TextDiff::from_lines(&ta, &tb);
        self.compare = Some(
            diff.iter_all_changes()
                .map(|c| (c.tag(), c.value().trim_end_matches(['\n', '\r']).to_string()))
                .collect(),
        );
    }

    // ------------------------------------------------------------ input

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let cs = Modifiers::COMMAND;
        let csh = Modifiers::COMMAND | Modifiers::SHIFT;
        let hit = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k)));

        if hit(csh, Key::S) {
            if let Some(id) = self.cur_id() {
                self.save(id, true);
            }
        } else if hit(cs, Key::S) {
            if let Some(id) = self.cur_id() {
                self.save(id, false);
            }
        }
        if hit(cs, Key::N) {
            self.new_doc();
        }
        if hit(cs, Key::O) {
            self.open_dialog();
        }
        if hit(cs, Key::W) {
            if let Some(id) = self.cur_id() {
                self.close_tab(id, false);
            }
        }
        if hit(csh, Key::F) {
            self.open_find(FindTab::Files);
        } else if hit(cs, Key::F) {
            self.open_find(FindTab::Find);
        }
        if hit(cs, Key::H) {
            self.open_find(FindTab::Replace);
        }
        if hit(Modifiers::SHIFT, Key::F3) {
            self.do_find(FAct::Prev);
        } else if hit(Modifiers::NONE, Key::F3) {
            self.do_find(FAct::Next);
        }
        if hit(cs, Key::G) {
            self.goto_open = true;
        }
        if hit(csh, Key::Tab) {
            self.cycle_tab(-1);
        } else if hit(cs, Key::Tab) {
            self.cycle_tab(1);
        }
        if hit(csh, Key::R) {
            self.toggle_record();
        }
        if hit(csh, Key::P) {
            self.play_macro(1, false);
        }
        if hit(cs, Key::Equals) || hit(cs, Key::Plus) {
            self.settings.font_size = (self.settings.font_size + 1.0).min(40.0);
        }
        if hit(cs, Key::Minus) {
            self.settings.font_size = (self.settings.font_size - 1.0).max(7.0);
        }
        if hit(cs, Key::Num0) {
            self.settings.font_size = 14.0;
        }
    }

    fn toggle_record(&mut self) {
        match self.macro_rec.take() {
            Some(r) => {
                self.status = format!("Macro recorded ({} steps)", r.len());
                self.macro_last = r;
            }
            None => {
                self.macro_rec = Some(Vec::new());
                self.status = "Recording macro...".into();
            }
        }
    }

    // ------------------------------------------------------------ ui

    fn menu(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("menu").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("New                 Ctrl+N").clicked() {
                        self.new_doc();
                        ui.close_menu();
                    }
                    if ui.button("Open...             Ctrl+O").clicked() {
                        ui.close_menu();
                        self.open_dialog();
                    }
                    ui.menu_button("Recent Files", |ui| {
                        let mut pick = None;
                        for p in &self.settings.recent {
                            if ui.button(p.display().to_string()).clicked() {
                                pick = Some(p.clone());
                            }
                        }
                        if self.settings.recent.is_empty() {
                            ui.label(RichText::new("No recent files").weak());
                        } else {
                            ui.separator();
                            if ui.button("Clear Recent Files").clicked() {
                                self.settings.recent.clear();
                                ui.close_menu();
                            }
                        }
                        if let Some(p) = pick {
                            ui.close_menu();
                            self.open_path(p);
                        }
                    });
                    ui.separator();
                    if ui.button("Save                Ctrl+S").clicked() {
                        ui.close_menu();
                        if let Some(id) = self.cur_id() {
                            self.save(id, false);
                        }
                    }
                    if ui.button("Save As...    Ctrl+Shift+S").clicked() {
                        ui.close_menu();
                        if let Some(id) = self.cur_id() {
                            self.save(id, true);
                        }
                    }
                    if ui.button("Save All").clicked() {
                        ui.close_menu();
                        self.save_all();
                    }
                    ui.separator();
                    if ui.button("Close               Ctrl+W").clicked() {
                        ui.close_menu();
                        if let Some(id) = self.cur_id() {
                            self.close_tab(id, false);
                        }
                    }
                    if ui.button("Close All").clicked() {
                        ui.close_menu();
                        self.close_all();
                    }
                    ui.separator();
                    if ui.button("Load Session...").clicked() {
                        ui.close_menu();
                        self.load_session_dialog();
                    }
                    if ui.button("Save Session...").clicked() {
                        ui.close_menu();
                        if let Some(p) = rfd::FileDialog::new().add_filter("Session", &["json"]).save_file() {
                            self.write_session(&p, false);
                        }
                    }
                    ui.separator();
                    if ui.button("Exit").clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });

                ui.menu_button("Edit", |ui| {
                    let items: [(&str, Cmd); 10] = [
                        ("Undo                Ctrl+Z", Cmd::Undo),
                        ("Redo                Ctrl+Y", Cmd::Redo),
                        ("Select All          Ctrl+A", Cmd::SelectAll),
                        ("Duplicate Line      Ctrl+D", Cmd::DuplicateLine),
                        ("Delete Line   Ctrl+Shift+L", Cmd::DeleteLine),
                        ("Indent                 Tab", Cmd::Indent),
                        ("Outdent          Shift+Tab", Cmd::Outdent),
                        ("UPPERCASE     Ctrl+Shift+U", Cmd::Upper),
                        ("lowercase           Ctrl+U", Cmd::Lower),
                        ("Trim Trailing Space", Cmd::TrimTrailing),
                    ];
                    for (label, cmd) in items {
                        if ui.button(label).clicked() {
                            ui.close_menu();
                            self.run_cmd(cmd);
                        }
                    }
                    ui.separator();
                    ui.menu_button("EOL Conversion", |ui| {
                        let cur = self.cur().map(|d| d.eol);
                        for e in Eol::ALL {
                            if ui.radio(cur == Some(e), e.label()).clicked() {
                                if let Some(d) = self.cur() {
                                    if d.eol != e {
                                        d.eol = e;
                                        d.saved_rev = u64::MAX;
                                    }
                                }
                                ui.close_menu();
                            }
                        }
                    });
                    if ui.button("Go To Line...       Ctrl+G").clicked() {
                        ui.close_menu();
                        self.goto_open = true;
                    }
                });

                ui.menu_button("Search", |ui| {
                    if ui.button("Find...              Ctrl+F").clicked() {
                        ui.close_menu();
                        self.open_find(FindTab::Find);
                    }
                    if ui.button("Replace...           Ctrl+H").clicked() {
                        ui.close_menu();
                        self.open_find(FindTab::Replace);
                    }
                    if ui.button("Find in Files... Ctrl+Shift+F").clicked() {
                        ui.close_menu();
                        self.open_find(FindTab::Files);
                    }
                    ui.separator();
                    if ui.button("Find Next                F3").clicked() {
                        ui.close_menu();
                        self.do_find(FAct::Next);
                    }
                    if ui.button("Find Previous      Shift+F3").clicked() {
                        ui.close_menu();
                        self.do_find(FAct::Prev);
                    }
                });

                ui.menu_button("View", |ui| {
                    ui.checkbox(&mut self.settings.doc_list, "Document List");
                    ui.checkbox(&mut self.settings.doc_map, "Document Map");
                    ui.separator();
                    let mut split = self.split;
                    if ui.checkbox(&mut split, "Split View").changed() {
                        self.set_split(split);
                    }
                    ui.radio_value(&mut self.split_side, true, "Side by Side");
                    ui.radio_value(&mut self.split_side, false, "Top and Bottom");
                    ui.checkbox(&mut self.sync_scroll, "Synchronize Scrolling");
                    ui.separator();
                    if ui.button("Fold All").clicked() {
                        ui.close_menu();
                        if let Some(d) = self.cur() {
                            d.ed.fold_all(true);
                        }
                    }
                    if ui.button("Unfold All").clicked() {
                        ui.close_menu();
                        if let Some(d) = self.cur() {
                            d.ed.fold_all(false);
                        }
                    }
                    ui.separator();
                    if ui.button("Zoom In            Ctrl+=").clicked() {
                        self.settings.font_size = (self.settings.font_size + 1.0).min(40.0);
                    }
                    if ui.button("Zoom Out           Ctrl+-").clicked() {
                        self.settings.font_size = (self.settings.font_size - 1.0).max(7.0);
                    }
                });

                ui.menu_button("Encoding", |ui| {
                    let cur = self.cur().map(|d| d.enc);
                    for e in TextEncoding::ALL {
                        if ui.radio(cur == Some(e), format!("Convert to {}", e.label())).clicked() {
                            if let Some(d) = self.cur() {
                                if d.enc != e {
                                    d.enc = e;
                                    d.saved_rev = u64::MAX;
                                }
                            }
                            ui.close_menu();
                        }
                    }
                });

                ui.menu_button("Language", |ui| {
                    let cur = self.cur().map(|d| d.ed.syntax.clone()).unwrap_or_default();
                    let mut pick = None;
                    egui::ScrollArea::vertical().max_height(480.0).show(ui, |ui| {
                        for name in &self.syntax_names {
                            if ui.radio(&cur == name, name).clicked() {
                                pick = Some(name.clone());
                            }
                        }
                    });
                    if let Some(n) = pick {
                        ui.close_menu();
                        if let Some(d) = self.cur() {
                            d.ed.set_syntax(n);
                        }
                    }
                });

                ui.menu_button("Settings", |ui| {
                    if ui.button("Style Configurator / Preferences...").clicked() {
                        ui.close_menu();
                        self.style_open = true;
                    }
                    if ui.button("Open Themes/Syntaxes Folder").clicked() {
                        ui.close_menu();
                        let _ = std::process::Command::new("explorer").arg(data_dir()).spawn();
                    }
                });

                ui.menu_button("Macro", |ui| {
                    let label = if self.macro_rec.is_some() {
                        "Stop Recording   Ctrl+Shift+R"
                    } else {
                        "Start Recording  Ctrl+Shift+R"
                    };
                    if ui.button(label).clicked() {
                        ui.close_menu();
                        self.toggle_record();
                    }
                    if ui.button("Playback         Ctrl+Shift+P").clicked() {
                        ui.close_menu();
                        self.play_macro(1, false);
                    }
                    if ui.button("Run Multiple Times...").clicked() {
                        ui.close_menu();
                        self.macro_win = true;
                    }
                    ui.separator();
                    if ui.button("Save Recorded Macro...").clicked() {
                        ui.close_menu();
                        if let Some(p) = rfd::FileDialog::new().add_filter("Macro", &["json"]).save_file() {
                            if let Ok(j) = serde_json::to_string_pretty(&self.macro_last) {
                                let _ = fs::write(p, j);
                            }
                        }
                    }
                    if ui.button("Load Macro...").clicked() {
                        ui.close_menu();
                        if let Some(p) = rfd::FileDialog::new().add_filter("Macro", &["json"]).pick_file() {
                            match fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|s| {
                                serde_json::from_str::<Vec<Cmd>>(&s).map_err(|e| e.to_string())
                            }) {
                                Ok(m) => {
                                    self.status = format!("Macro loaded ({} steps)", m.len());
                                    self.macro_last = m;
                                }
                                Err(e) => self.status = format!("Invalid macro: {e}"),
                            }
                        }
                    }
                });

                ui.menu_button("Tools", |ui| {
                    if ui.button("JSON: Format").clicked() {
                        ui.close_menu();
                        self.json(0);
                    }
                    if ui.button("JSON: Minify").clicked() {
                        ui.close_menu();
                        self.json(1);
                    }
                    if ui.button("JSON: Validate").clicked() {
                        ui.close_menu();
                        self.json(2);
                    }
                    ui.separator();
                    if ui.button("Compare Views").clicked() {
                        ui.close_menu();
                        self.compare_views();
                    }
                });

                ui.menu_button("Help", |ui| {
                    if ui.button("Check for Updates...").clicked() {
                        ui.close_menu();
                        self.start_check(true);
                    }
                    if ui.button("Project Page").clicked() {
                        ui.close_menu();
                        ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://github.com/{}", updater::REPO)));
                    }
                    if ui.button("Report a Bug").clicked() {
                        ui.close_menu();
                        ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://github.com/{}/issues", updater::REPO)));
                    }
                    ui.separator();
                    if ui.button("About RustPad").clicked() {
                        ui.close_menu();
                        self.about_open = true;
                    }
                });
            });
        });
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        let recording = self.macro_rec.is_some();
        let status = self.status.clone();
        let update = match &self.upd {
            Upd::Available(r) => Some(format!("Update available: {}", r.version)),
            Upd::Ready(_) => Some("Restart to finish updating".to_string()),
            _ => None,
        };
        let info = self.cur().map(|d| {
            let h = d.ed.primary().head;
            (
                h,
                d.ed.buf.sels.len(),
                d.ed.selection_chars(),
                d.ed.buf.lines.len(),
                d.enc.label(),
                d.eol.label(),
                d.ed.syntax.clone(),
            )
        });
        let mut open_update = false;
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some((h, n, selc, lines, ..)) = &info {
                    ui.label(format!("Ln {}, Col {}", h.line + 1, h.col + 1));
                    if *n > 1 {
                        ui.label(format!("{n} cursors"));
                    }
                    if *selc > 0 {
                        ui.label(format!("Sel {selc}"));
                    }
                    ui.label(format!("{lines} lines"));
                }
                if !status.is_empty() {
                    ui.separator();
                    ui.label(status);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(u) = &update {
                        if ui.link(RichText::new(u).strong()).clicked() {
                            open_update = true;
                        }
                        ui.separator();
                    }
                    if let Some((.., enc, eol, syn)) = &info {
                        ui.label(*enc);
                        ui.separator();
                        ui.label(*eol);
                        ui.separator();
                        ui.label(syn);
                    }
                    if recording {
                        ui.separator();
                        ui.label(RichText::new("REC").color(Color32::from_rgb(220, 60, 60)));
                    }
                });
            });
        });
        if open_update {
            self.upd_win = true;
        }
    }

    fn results_panel(&mut self, ctx: &egui::Context) {
        let Some(res) = &self.results else { return };
        let mut open = None;
        let mut close = false;
        egui::TopBottomPanel::bottom("results").resizable(true).default_height(180.0).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&res.title);
                if ui.small_button("x").clicked() {
                    close = true;
                }
            });
            ui.separator();
            let rh = ui.spacing().interact_size.y;
            egui::ScrollArea::both().auto_shrink([false, false]).show_rows(ui, rh, res.hits.len(), |ui, range| {
                for i in range {
                    let h = &res.hits[i];
                    let text = format!("{}:{}  {}", h.path.display(), h.line + 1, h.text);
                    if ui.selectable_label(false, RichText::new(text).monospace()).clicked() {
                        open = Some((h.path.clone(), Pos::new(h.line, h.col)));
                    }
                }
            });
        });
        if close {
            self.results = None;
        }
        if let Some((path, pos)) = open {
            self.open_path(path);
            if let Some(d) = self.cur() {
                d.ed.goto(pos);
            }
        }
    }

    fn doc_list(&mut self, ctx: &egui::Context) {
        let cur = self.cur_id();
        let mut pick = None;
        egui::SidePanel::left("doclist").resizable(true).default_width(180.0).show(ctx, |ui| {
            ui.label("Documents");
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for d in &self.docs {
                    let name = if d.dirty() { format!("{}*", d.name()) } else { d.name() };
                    let r = ui.selectable_label(Some(d.id) == cur, name);
                    if r.clicked() {
                        pick = Some(d.id);
                    }
                    if let Some(p) = &d.path {
                        r.on_hover_text(p.display().to_string());
                    }
                }
            });
        });
        if let Some(id) = pick {
            self.activate(id);
        }
    }

    fn doc_map(&mut self, ctx: &egui::Context) {
        let p = self.focus;
        let Some(id) = self.active_id(p) else { return };
        let (offset, view_h) = (self.panes[p].offset, self.panes[p].view_h);
        let mut target = None;
        egui::SidePanel::right("docmap").resizable(false).exact_width(110.0).show(ctx, |ui| {
            let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return };
            let row_h = doc.ed.row_h.max(1.0);
            let vis: Vec<usize> = doc.ed.visible().to_vec();
            let lines: Vec<&str> = vis.iter().map(|&i| doc.ed.buf.lines[i].as_str()).collect();
            let (rect, resp) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            let rows = lines.len().max(1);
            let scale = (rect.height() / rows as f32).min(3.0);
            let ink = ui.visuals().text_color().gamma_multiply(0.45);
            let draw_row = |r: usize, y: f32, h: f32| {
                let line: &str = lines[r];
                let ind = line.chars().take_while(|c| c.is_whitespace()).count();
                let len = buffer::display_col(line, usize::MAX);
                if len > ind {
                    let x0 = rect.left() + 2.0 + ind as f32 * 0.8;
                    let x1 = (rect.left() + 2.0 + len as f32 * 0.8).min(rect.right() - 2.0);
                    if x1 > x0 {
                        painter.rect_filled(
                            egui::Rect::from_min_max(egui::pos2(x0, y), egui::pos2(x1, y + h)),
                            0.0,
                            ink,
                        );
                    }
                }
            };
            if scale >= 1.0 {
                for r in 0..lines.len() {
                    draw_row(r, rect.top() + r as f32 * scale, (scale - 0.5).max(1.0));
                }
            } else {
                for py in 0..rect.height() as usize {
                    let r = ((py as f32 / rect.height()) * rows as f32) as usize;
                    if r < lines.len() {
                        draw_row(r, rect.top() + py as f32, 1.0);
                    }
                }
            }
            let px_per_row = if scale >= 1.0 { scale } else { rect.height() / rows as f32 };
            let top = rect.top() + offset.y / row_h * px_per_row;
            let h = (view_h / row_h * px_per_row).max(4.0);
            painter.rect_filled(
                egui::Rect::from_min_size(egui::pos2(rect.left(), top), egui::vec2(rect.width(), h)),
                0.0,
                ui.visuals().selection.bg_fill.gamma_multiply(0.35),
            );
            if let Some(pp) = resp.interact_pointer_pos() {
                let r = (pp.y - rect.top()) / px_per_row;
                let y = ((r - view_h / row_h / 2.0) * row_h).max(0.0);
                target = Some(Vec2::new(offset.x, y));
            }
        });
        if let Some(t) = target {
            self.panes[p].scroll_to = Some(t);
        }
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        ui.painter().rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
        let mut action = None;
        let mut open = None;
        let mut clear = false;
        let recent = self.settings.recent.clone();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let w = 560.0_f32.min(ui.available_width() - 40.0).max(240.0);
            let left = ((ui.available_width() - w) / 2.0).max(0.0);
            ui.add_space(56.0);
            ui.horizontal(|ui| {
                ui.add_space(left);
                ui.vertical(|ui| {
                    ui.set_width(w);
                    ui.label(RichText::new("RustPad").size(30.0).strong());
                    ui.label(RichText::new("No documents open").weak());
                    ui.add_space(28.0);

                    ui.label(RichText::new("Start").size(17.0).strong());
                    ui.add_space(4.0);
                    if row(ui, w, "New file", "Ctrl+N").clicked() {
                        action = Some(0);
                    }
                    if row(ui, w, "Open file...", "Ctrl+O").clicked() {
                        action = Some(1);
                    }
                    if row(ui, w, "Find in files...", "Ctrl+Shift+F").clicked() {
                        action = Some(2);
                    }
                    if row(ui, w, "Load session...", "").clicked() {
                        action = Some(3);
                    }
                    ui.add_space(24.0);

                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Recent").size(17.0).strong());
                        if !recent.is_empty() {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.link("Clear").clicked() {
                                    clear = true;
                                }
                            });
                        }
                    });
                    ui.add_space(4.0);
                    if recent.is_empty() {
                        ui.label(RichText::new("Files you open will show up here.").weak());
                    }
                    for p in recent.iter().take(12) {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let dir = p.parent().map(|d| d.display().to_string()).unwrap_or_default();
                        let max = ((w - 60.0) / 7.5) as usize;
                        let room = max.saturating_sub(name.chars().count()).max(10);
                        let dir = shorten(&dir, room);
                        let r = row(ui, w, &name, &dir).on_hover_text(p.display().to_string());
                        if r.clicked() {
                            open = Some(p.clone());
                        }
                    }
                    ui.add_space(28.0);
                    ui.label(RichText::new("Tip: drag files onto this window to open them.").weak());
                });
            });
        });
        if clear {
            self.settings.recent.clear();
        }
        if let Some(p) = open {
            self.open_path(p);
        }
        match action {
            Some(0) => self.new_doc(),
            Some(1) => self.open_dialog(),
            Some(2) => self.open_find(FindTab::Files),
            Some(3) => self.load_session_dialog(),
            _ => {}
        }
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui, p: usize) {
        let mut act = None;
        let mut close = None;
        let mut mv = None;
        egui::ScrollArea::horizontal().id_salt(("tabs", p)).show(ui, |ui| {
            ui.horizontal(|ui| {
                for (i, &id) in self.panes[p].tabs.iter().enumerate() {
                    let Some(d) = self.docs.iter().find(|d| d.id == id) else { continue };
                    let label = if d.dirty() { format!("{}*", d.name()) } else { d.name() };
                    let r = ui.selectable_label(i == self.panes[p].active, label);
                    if r.clicked() {
                        act = Some(i);
                    }
                    if r.middle_clicked() {
                        close = Some(id);
                    }
                    let r = match &d.path {
                        Some(path) => r.on_hover_text(path.display().to_string()),
                        None => r,
                    };
                    r.context_menu(|ui| {
                        if ui.button("Close").clicked() {
                            close = Some(id);
                            ui.close_menu();
                        }
                        if ui.button("Move to Other View").clicked() {
                            mv = Some(id);
                            ui.close_menu();
                        }
                        if let Some(path) = &d.path {
                            if ui.button("Copy Full Path").clicked() {
                                ui.ctx().output_mut(|o| o.copied_text = path.display().to_string());
                                ui.close_menu();
                            }
                        }
                    });
                    if ui.small_button("x").clicked() {
                        close = Some(id);
                    }
                    ui.add_space(6.0);
                }
            });
        });
        if let Some(i) = act {
            self.panes[p].active = i;
            self.focus = p;
            let id = self.panes[p].tabs[i];
            if let Some(d) = self.doc_mut(id) {
                d.ed.want_focus = true;
            }
        }
        if let Some(id) = close {
            self.close_tab(id, false);
        }
        if let Some(id) = mv {
            self.move_to_other(id);
        }
    }

    fn pane_ui(&mut self, ui: &mut egui::Ui, p: usize) {
        self.tab_bar(ui, p);
        let Some(id) = self.active_id(p) else { return };
        let scroll_to = self.panes[p].scroll_to.take();
        let theme_name = self.settings.theme.clone();
        let App { docs, ss, themes, settings, macro_rec, panes, focus, status, .. } = self;
        let Some(doc) = docs.iter_mut().find(|d| d.id == id) else { return };
        let theme = themes
            .themes
            .get(&theme_name)
            .or_else(|| themes.themes.values().next())
            .expect("at least one theme");
        let mut cx = EdCtx {
            ss,
            theme,
            font_size: settings.font_size,
            opts: Opts { auto_close: settings.auto_close, use_tabs: settings.use_tabs },
            completion: settings.completion,
            rec: macro_rec.as_mut(),
        };
        let out = doc.ed.ui(ui, egui::Id::new(("editor", p, id)), &mut cx, scroll_to);
        if let Some(e) = doc.ed.last_error.take() {
            *status = e;
        }
        panes[p].offset = out.offset;
        panes[p].view_h = out.view_h;
        if out.focused {
            *focus = p;
        }
    }

    fn windows(&mut self, ctx: &egui::Context) {
        // Find / Replace / Find in Files
        if self.find.open {
            let mut open = true;
            let mut action = None;
            egui::Window::new("Find")
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.find.tab, FindTab::Find, "Find");
                        ui.selectable_value(&mut self.find.tab, FindTab::Replace, "Replace");
                        ui.selectable_value(&mut self.find.tab, FindTab::Files, "Find in Files");
                    });
                    ui.separator();
                    let tab = self.find.tab;
                    egui::Grid::new("find_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                        ui.label("Find what:");
                        let r = ui.add(egui::TextEdit::singleline(&mut self.find.spec.query).desired_width(340.0));
                        if self.find.focus_query {
                            r.request_focus();
                            self.find.focus_query = false;
                        }
                        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            action = Some(if tab == FindTab::Files { FAct::FindFiles } else { FAct::Next });
                        }
                        ui.end_row();
                        if tab != FindTab::Find {
                            ui.label("Replace with:");
                            ui.add(egui::TextEdit::singleline(&mut self.find.with).desired_width(340.0));
                            ui.end_row();
                        }
                        if tab == FindTab::Files {
                            ui.label("Filters:");
                            ui.add(egui::TextEdit::singleline(&mut self.settings.find_filters).desired_width(340.0));
                            ui.end_row();
                            ui.label("Directory:");
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut self.settings.find_dir).desired_width(300.0));
                                if ui.button("...").clicked() {
                                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                                        self.settings.find_dir = d.display().to_string();
                                    }
                                }
                            });
                            ui.end_row();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.find.spec.match_case, "Match case");
                        ui.checkbox(&mut self.find.spec.whole_word, "Whole word");
                        if tab == FindTab::Files {
                            ui.checkbox(&mut self.find.subdirs, "In all sub-folders");
                        } else {
                            ui.checkbox(&mut self.find.spec.wrap, "Wrap around");
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Search mode:");
                        ui.radio_value(&mut self.find.spec.mode, Mode::Normal, "Normal");
                        ui.radio_value(&mut self.find.spec.mode, Mode::Extended, "Extended (\\n, \\t, \\0, \\x..)");
                        ui.radio_value(&mut self.find.spec.mode, Mode::Regex, "Regular expression");
                    });
                    ui.separator();
                    ui.horizontal(|ui| match tab {
                        FindTab::Find => {
                            if ui.button("Find Next").clicked() {
                                action = Some(FAct::Next);
                            }
                            if ui.button("Find Previous").clicked() {
                                action = Some(FAct::Prev);
                            }
                            if ui.button("Count").clicked() {
                                action = Some(FAct::Count);
                            }
                        }
                        FindTab::Replace => {
                            if ui.button("Find Next").clicked() {
                                action = Some(FAct::Next);
                            }
                            if ui.button("Replace").clicked() {
                                action = Some(FAct::Replace);
                            }
                            if ui.button("Replace All").clicked() {
                                action = Some(FAct::ReplaceAll);
                            }
                        }
                        FindTab::Files => {
                            let busy = self.job.is_some();
                            if ui.add_enabled(!busy, egui::Button::new("Find All")).clicked() {
                                action = Some(FAct::FindFiles);
                            }
                            if ui.add_enabled(!busy, egui::Button::new("Replace in Files")).clicked() {
                                self.confirm_files = true;
                            }
                        }
                    });
                    if !self.find.status.is_empty() {
                        ui.label(&self.find.status);
                    }
                });
            self.find.open = open;
            if let Some(a) = action {
                self.do_find(a);
            }
        }

        if self.confirm_files {
            let mut go = None;
            egui::Window::new("Replace in Files")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Replace all matches in files under:\n{}\n\nThis writes to disk and cannot be undone.",
                        self.settings.find_dir
                    ));
                    ui.horizontal(|ui| {
                        if ui.button("Replace").clicked() {
                            go = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            go = Some(false);
                        }
                    });
                });
            if let Some(g) = go {
                self.confirm_files = false;
                if g {
                    self.do_find(FAct::ReplaceFiles);
                }
            }
        }

        // Unsaved changes on close
        if let Some(id) = self.confirm_close {
            let name = self.docs.iter().find(|d| d.id == id).map(|d| d.name()).unwrap_or_default();
            let mut choice = None;
            egui::Window::new("Save changes?")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(format!("Save changes to \"{name}\"?"));
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            choice = Some(0);
                        }
                        if ui.button("Don't Save").clicked() {
                            choice = Some(1);
                        }
                        if ui.button("Cancel").clicked() {
                            choice = Some(2);
                        }
                    });
                });
            match choice {
                Some(0) => {
                    self.confirm_close = None;
                    if self.save(id, false) {
                        self.close_tab(id, true);
                    }
                }
                Some(1) => {
                    self.confirm_close = None;
                    self.close_tab(id, true);
                }
                Some(_) => self.confirm_close = None,
                None => {}
            }
        }

        // Go to line
        if self.goto_open {
            let mut open = true;
            let mut go = false;
            egui::Window::new("Go To Line").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Line:");
                    let r = ui.add(egui::TextEdit::singleline(&mut self.goto_text).desired_width(100.0));
                    r.request_focus();
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        go = true;
                    }
                    if ui.button("Go").clicked() {
                        go = true;
                    }
                });
            });
            self.goto_open = open;
            if go {
                if let Ok(n) = self.goto_text.trim().parse::<usize>() {
                    if let Some(d) = self.cur() {
                        d.ed.goto(Pos::new(n.saturating_sub(1), 0));
                    }
                }
                self.goto_open = false;
            }
        }

        // Style configurator / preferences
        if self.style_open {
            let mut open = true;
            egui::Window::new("Style Configurator / Preferences").open(&mut open).resizable(false).show(ctx, |ui| {
                let mut names: Vec<&String> = self.themes.themes.keys().collect();
                names.sort();
                egui::Grid::new("style_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Editor theme");
                    egui::ComboBox::from_id_salt("theme")
                        .selected_text(self.settings.theme.clone())
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for n in names {
                                ui.selectable_value(&mut self.settings.theme, n.clone(), n.as_str());
                            }
                        });
                    ui.end_row();
                    ui.label("Font size");
                    ui.add(egui::Slider::new(&mut self.settings.font_size, 7.0..=40.0));
                    ui.end_row();
                    ui.label("Interface");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.settings.dark_ui, true, "Dark");
                        ui.radio_value(&mut self.settings.dark_ui, false, "Light");
                    });
                    ui.end_row();
                    ui.label("Backup interval (s)");
                    ui.add(egui::Slider::new(&mut self.settings.backup_secs, 3..=300));
                    ui.end_row();
                });
                ui.separator();
                ui.checkbox(&mut self.settings.auto_close, "Auto-close brackets and quotes");
                ui.checkbox(&mut self.settings.completion, "Word auto-completion (Ctrl+Space to force)");
                ui.checkbox(&mut self.settings.use_tabs, "Indent with tab characters");
                ui.separator();
                ui.label(
                    RichText::new(
                        "Add .tmTheme files to the themes folder and .sublime-syntax files to the syntaxes folder (Settings > Open Themes/Syntaxes Folder), then restart.",
                    )
                    .small(),
                );
            });
            self.style_open = open;
        }

        // Macro: run multiple times
        if self.macro_win {
            let mut open = true;
            let mut run = false;
            egui::Window::new("Run a Macro Multiple Times").open(&mut open).resizable(false).show(ctx, |ui| {
                ui.label(format!("Recorded macro: {} steps", self.macro_last.len()));
                ui.radio_value(&mut self.macro_eof, false, "Run");
                ui.horizontal(|ui| {
                    ui.add_space(20.0);
                    ui.add(egui::DragValue::new(&mut self.macro_times).range(1..=100_000));
                    ui.label("times");
                });
                ui.radio_value(&mut self.macro_eof, true, "Run until the end of file");
                if ui.button("Run").clicked() {
                    run = true;
                }
            });
            self.macro_win = open;
            if run {
                self.play_macro(self.macro_times, self.macro_eof);
            }
        }

        // About
        if self.about_open {
            let mut open = true;
            egui::Window::new("About RustPad").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label(RichText::new("RustPad").size(22.0).strong());
                ui.label(format!("Version {}", updater::VERSION));
                ui.add_space(6.0);
                ui.label("A fast text and code editor for Windows, written in Rust.");
                ui.hyperlink_to("github.com/".to_string() + updater::REPO, format!("https://github.com/{}", updater::REPO));
            });
            self.about_open = open;
        }

        self.update_window(ctx);

        // Compare
        if let Some(lines) = &self.compare {
            let mut open = true;
            let (adds, dels) = lines.iter().fold((0, 0), |(a, d), (t, _)| match t {
                ChangeTag::Insert => (a + 1, d),
                ChangeTag::Delete => (a, d + 1),
                ChangeTag::Equal => (a, d),
            });
            egui::Window::new("Compare Views").open(&mut open).default_size([760.0, 520.0]).show(ctx, |ui| {
                ui.label(format!("{adds} lines added, {dels} lines removed (left view to right view)"));
                ui.separator();
                let rh = ui.text_style_height(&egui::TextStyle::Monospace) + ui.spacing().item_spacing.y;
                egui::ScrollArea::both().auto_shrink([false, false]).show_rows(ui, rh, lines.len(), |ui, range| {
                    for (tag, text) in &lines[range] {
                        let (sign, color) = match tag {
                            ChangeTag::Insert => ("+ ", Color32::from_rgb(90, 190, 110)),
                            ChangeTag::Delete => ("- ", Color32::from_rgb(220, 90, 90)),
                            ChangeTag::Equal => ("  ", ui.visuals().weak_text_color()),
                        };
                        ui.label(RichText::new(format!("{sign}{text}")).monospace().color(color));
                    }
                });
            });
            if !open {
                self.compare = None;
            }
        }
    }
}

/// Full-width clickable row with a label on the left and a dim hint on the right.
fn row(ui: &mut egui::Ui, w: f32, label: &str, hint: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 30.0), egui::Sense::click());
    let v = ui.visuals();
    let (hover, strong, weak) = (v.widgets.hovered.weak_bg_fill, v.strong_text_color(), v.weak_text_color());
    let painter = ui.painter();
    if resp.hovered() {
        painter.rect_filled(rect, 4.0, hover);
    }
    painter.text(
        rect.left_center() + egui::vec2(10.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(15.0),
        strong,
    );
    if !hint.is_empty() {
        painter.text(
            rect.right_center() - egui::vec2(10.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            hint,
            egui::FontId::proportional(13.0),
            weak,
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Keeps the end of a long path: "...\projects\rustpad".
fn shorten(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let tail: String = s.chars().skip(n - max.saturating_sub(3)).collect();
    format!("...{tail}")
}

fn strip_unc(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.applied_dark != Some(self.settings.dark_ui) {
            ctx.set_visuals(if self.settings.dark_ui { egui::Visuals::dark() } else { egui::Visuals::light() });
            self.applied_dark = Some(self.settings.dark_ui);
        }

        self.shortcuts(ctx);
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        for p in dropped {
            self.open_path(p);
        }
        self.poll_job();
        self.poll_update();

        self.menu(ctx);
        self.status_bar(ctx);
        self.results_panel(ctx);
        if self.settings.doc_list {
            self.doc_list(ctx);
        }
        if self.settings.doc_map {
            self.doc_map(ctx);
        }

        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            if self.panes[0].tabs.is_empty() {
                self.welcome(ui);
            } else if self.split && !self.panes[1].tabs.is_empty() {
                let r = ui.available_rect_before_wrap();
                let (a, b) = if self.split_side {
                    r.split_left_right_at_fraction(0.5)
                } else {
                    r.split_top_bottom_at_fraction(0.5)
                };
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(a.shrink(1.0)), |ui| self.pane_ui(ui, 0));
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(b.shrink(1.0)), |ui| self.pane_ui(ui, 1));
                let line = if self.split_side {
                    [egui::pos2(a.right(), r.top()), egui::pos2(a.right(), r.bottom())]
                } else {
                    [egui::pos2(r.left(), a.bottom()), egui::pos2(r.right(), a.bottom())]
                };
                ui.painter().line_segment(line, ui.visuals().widgets.noninteractive.bg_stroke);
            } else {
                self.pane_ui(ui, 0);
            }
        });

        if self.sync_scroll && self.split {
            let (o0, o1) = (self.panes[0].offset, self.panes[1].offset);
            if o0.y != self.panes[0].prev.y {
                self.panes[1].scroll_to = Some(Vec2::new(o1.x, o0.y));
                ctx.request_repaint();
            } else if o1.y != self.panes[1].prev.y {
                self.panes[0].scroll_to = Some(Vec2::new(o0.x, o1.y));
                ctx.request_repaint();
            }
        }
        for p in &mut self.panes {
            p.prev = p.offset;
        }

        self.windows(ctx);

        let title = match self.cur() {
            Some(d) => {
                let path = d.path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| d.name());
                format!("{}{} - RustPad", if d.dirty() { "*" } else { "" }, path)
            }
            None => "RustPad".into(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        let every = Duration::from_secs(self.settings.backup_secs.max(3));
        if self.last_backup.elapsed() >= every {
            self.save_state();
            self.last_backup = Instant::now();
        }
        ctx.request_repaint_after(every);

        if ctx.input(|i| i.viewport().close_requested()) {
            self.save_state();
        }
    }
}
