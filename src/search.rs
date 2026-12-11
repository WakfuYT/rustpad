use crate::buffer;
use fancy_regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Normal,
    Extended,
    Regex,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FindSpec {
    pub query: String,
    pub mode: Mode,
    pub match_case: bool,
    pub whole_word: bool,
    pub wrap: bool,
}

impl Default for FindSpec {
    fn default() -> Self {
        Self {
            query: String::new(),
            mode: Mode::Normal,
            match_case: false,
            whole_word: false,
            wrap: true,
        }
    }
}

pub struct Hit {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
    pub text: String,
}

pub struct Summary {
    pub hits: Vec<Hit>,
    pub files: usize,
    pub replaced: usize,
    pub changed: Vec<PathBuf>,
    pub errors: Vec<String>,
}

fn err(e: fancy_regex::Error) -> String {
    e.to_string()
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Extended-mode escapes: \n \r \t \0 \\ \xHH \uHHHH
pub fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some(k @ ('x' | 'u')) => {
                let n = if k == 'x' { 2 } else { 4 };
                let h: String = it.by_ref().take(n).collect();
                match u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                    Some(ch) => out.push(ch),
                    None => {
                        out.push('\\');
                        out.push(k);
                        out.push_str(&h);
                    }
                }
            }
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

pub fn build(spec: &FindSpec) -> Result<Regex, String> {
    if spec.query.is_empty() {
        return Err("Nothing to search for".into());
    }
    // The editor stores text with "\n" line breaks, so \r\n in a query means \n.
    let core = match spec.mode {
        Mode::Normal => escape(&spec.query),
        Mode::Extended => escape(&unescape(&spec.query).replace("\r\n", "\n")),
        Mode::Regex => spec.query.replace("\\r\\n", "\\n"),
    };
    let core = if spec.whole_word { format!("\\b(?:{core})\\b") } else { core };
    let flags = if spec.match_case { "(?m)" } else { "(?mi)" };
    Regex::new(&format!("{flags}{core}")).map_err(err)
}

fn expand(tpl: &str, caps: &Captures) -> String {
    let cs: Vec<char> = tpl.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if (c == '$' || c == '\\') && i + 1 < cs.len() {
            let n = cs[i + 1];
            if n.is_ascii_digit() {
                let mut j = i + 1;
                let mut num = 0usize;
                while j < cs.len() && cs[j].is_ascii_digit() && j < i + 3 {
                    num = num * 10 + cs[j].to_digit(10).unwrap_or(0) as usize;
                    j += 1;
                }
                if let Some(m) = caps.get(num) {
                    out.push_str(m.as_str());
                }
                i = j;
                continue;
            }
            if c == '$' && n == '{' {
                if let Some(rel) = cs[i + 2..].iter().position(|&x| x == '}') {
                    let name: String = cs[i + 2..i + 2 + rel].iter().collect();
                    let m = match name.parse::<usize>() {
                        Ok(k) => caps.get(k),
                        Err(_) => caps.name(&name),
                    };
                    if let Some(m) = m {
                        out.push_str(m.as_str());
                    }
                    i += 3 + rel;
                    continue;
                }
            }
            if c == '$' && n == '$' {
                out.push('$');
                i += 2;
                continue;
            }
            if c == '\\' {
                match n {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '\\' => out.push('\\'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                i += 2;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out.replace("\r\n", "\n")
}

pub fn replacement(spec: &FindSpec, with: &str, caps: &Captures) -> String {
    match spec.mode {
        Mode::Normal => with.to_string(),
        Mode::Extended => unescape(with).replace("\r\n", "\n"),
        Mode::Regex => expand(with, caps),
    }
}

pub fn replace_all(re: &Regex, text: &str, spec: &FindSpec, with: &str) -> Result<(String, usize), String> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut n = 0;
    for caps in re.captures_iter(text) {
        let caps = caps.map_err(err)?;
        let m = caps.get(0).expect("group 0");
        out.push_str(&text[last..m.start()]);
        out.push_str(&replacement(spec, with, &caps));
        last = m.end();
        n += 1;
    }
    out.push_str(&text[last..]);
    Ok((out, n))
}

pub fn count(re: &Regex, text: &str) -> Result<usize, String> {
    let mut n = 0;
    for m in re.find_iter(text) {
        m.map_err(err)?;
        n += 1;
    }
    Ok(n)
}

fn glob_match(pat: &[char], name: &[char]) -> bool {
    match (pat.first(), name.first()) {
        (None, None) => true,
        (Some('*'), _) => glob_match(&pat[1..], name) || (!name.is_empty() && glob_match(pat, &name[1..])),
        (Some('?'), Some(_)) => glob_match(&pat[1..], &name[1..]),
        (Some(p), Some(c)) if p == c => glob_match(&pat[1..], &name[1..]),
        _ => false,
    }
}

fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    bytes[..bytes.len().min(8000)].contains(&0)
}

pub fn search_files(
    dir: &Path,
    filters: &str,
    subdirs: bool,
    spec: &FindSpec,
    replace: Option<&str>,
) -> Result<Summary, String> {
    let re = build(spec)?;
    let pats: Vec<Vec<char>> = filters
        .split([';', ' ', ','])
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty() && s != "*.*" && s != "*")
        .map(|s| s.chars().collect())
        .collect();
    let mut walker = walkdir::WalkDir::new(dir);
    if !subdirs {
        walker = walker.max_depth(1);
    }
    let mut sum = Summary { hits: Vec::new(), files: 0, replaced: 0, changed: Vec::new(), errors: Vec::new() };
    let skip = |e: &walkdir::DirEntry| {
        e.depth() > 0 && e.file_type().is_dir() && matches!(e.file_name().to_str(), Some(".git" | ".svn" | ".hg"))
    };
    for entry in walker.into_iter().filter_entry(|e| !skip(e)).flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let name: Vec<char> = entry.file_name().to_string_lossy().to_lowercase().chars().collect();
        if !pats.is_empty() && !pats.iter().any(|p| glob_match(p, &name)) {
            continue;
        }
        let path = entry.path();
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                sum.errors.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        if bytes.len() > 64 * 1024 * 1024 || looks_binary(&bytes) {
            continue;
        }
        let (raw, enc) = buffer::decode(&bytes);
        let eol = buffer::detect_eol(&raw);
        let text = buffer::normalize(&raw);
        sum.files += 1;

        let mut starts = vec![0usize];
        starts.extend(text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1));
        for m in re.find_iter(&text) {
            let m = m.map_err(err)?;
            if sum.hits.len() >= 20_000 {
                break;
            }
            let ln = starts.partition_point(|&s| s <= m.start()) - 1;
            let ls = starts[ln];
            let le = text[ls..].find('\n').map(|i| ls + i).unwrap_or(text.len());
            sum.hits.push(Hit {
                path: path.to_path_buf(),
                line: ln,
                col: text[ls..m.start()].chars().count(),
                text: text[ls..le].trim().chars().take(300).collect(),
            });
        }

        if let Some(with) = replace {
            let (new, n) = replace_all(&re, &text, spec, with)?;
            if n > 0 {
                let out = new.replace('\n', eol.as_str());
                match std::fs::write(path, buffer::encode(&out, enc)) {
                    Ok(()) => {
                        sum.replaced += n;
                        sum.changed.push(path.to_path_buf());
                    }
                    Err(e) => sum.errors.push(format!("{}: {e}", path.display())),
                }
            }
        }
    }
    Ok(sum)
}
