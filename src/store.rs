//! History and bookmarks, stored as plain files under %APPDATA%\WRisp.
//!
//! Memory design: bookmarks are a small Vec held by the app. History is NEVER
//! held in memory: it is an append-only `history.jsonl` that is scanned on
//! demand (only the last ~2 MB), so a large history costs no resident RAM.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Only the newest part of the log is scanned for suggestions / the history page.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;
/// When the log grows past this it is compacted (one line per URL).
const COMPACT_OVER: u64 = 8 * 1024 * 1024;
const KEEP_URLS: usize = 20_000;

pub fn dir() -> Option<PathBuf> {
    // WRISP_DATA_DIR lets tests use a throw-away folder.
    if let Some(d) = std::env::var_os("WRISP_DATA_DIR") {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("WRisp"))
}

fn history_path() -> Option<PathBuf> {
    dir().map(|d| d.join("history.jsonl"))
}

fn bookmarks_path() -> Option<PathBuf> {
    dir().map(|d| d.join("bookmarks.json"))
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn one() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub added: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Visit {
    pub u: String,
    #[serde(default)]
    pub t: String,
    pub ts: u64,
    #[serde(default = "one")]
    pub c: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct Suggestion {
    pub title: String,
    pub url: String,
    pub kind: &'static str,
}

// ---------------- bookmarks ----------------

pub fn load_bookmarks() -> Vec<Bookmark> {
    bookmarks_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_bookmarks(list: &[Bookmark]) {
    if let Some(p) = bookmarks_path() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(json) = serde_json::to_string_pretty(list) {
            let _ = std::fs::write(p, json);
        }
    }
}

/// Bookmarks found in a Chrome profile's `Bookmarks` file.
pub fn read_chrome_bookmarks() -> Vec<Bookmark> {
    let path = std::env::var_os("WRISP_CHROME_BOOKMARKS").map(PathBuf::from).or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .map(|l| PathBuf::from(l).join("Google").join("Chrome").join("User Data").join("Default").join("Bookmarks"))
    });
    let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) else { return Vec::new() };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let mut out = Vec::new();
    fn walk(node: &serde_json::Value, out: &mut Vec<Bookmark>) {
        match node.get("type").and_then(|t| t.as_str()) {
            Some("url") => {
                let url = node.get("url").and_then(|u| u.as_str()).unwrap_or("");
                if url.starts_with("http://") || url.starts_with("https://") {
                    let title = node.get("name").and_then(|n| n.as_str()).unwrap_or(url);
                    out.push(Bookmark { title: title.to_string(), url: url.to_string(), added: now() });
                }
            }
            _ => {
                if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
                    for c in children {
                        walk(c, out);
                    }
                }
            }
        }
    }
    if let Some(roots) = root.get("roots").and_then(|r| r.as_object()) {
        for node in roots.values() {
            walk(node, &mut out);
        }
    }
    out
}

// ---------------- history ----------------

pub fn record_visit(url: &str, title: &str) {
    let Some(p) = history_path() else { return };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let visit = Visit { u: url.to_string(), t: title.to_string(), ts: now(), c: 1 };
    if let (Ok(line), Ok(mut f)) = (serde_json::to_string(&visit), std::fs::OpenOptions::new().create(true).append(true).open(p)) {
        let _ = writeln!(f, "{line}");
    }
}

/// The newest ~2 MB of the log as text (starts on a line boundary).
fn read_tail() -> String {
    let Some(p) = history_path() else { return String::new() };
    let Ok(mut f) = std::fs::File::open(p) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_BYTES);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    if f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        // Drop the (probably partial) first line.
        text.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or_default()
    } else {
        text
    }
}

fn tokens(q: &str) -> Vec<String> {
    q.to_lowercase().split_whitespace().map(str::to_string).collect()
}

/// Newest-first visits whose URL/title contain every word of `q`.
pub fn recent_visits(q: &str, limit: usize) -> Vec<Visit> {
    let toks = tokens(q);
    let text = read_tail();
    let mut out = Vec::new();
    for line in text.lines().rev() {
        if !toks.is_empty() {
            let l = line.to_lowercase();
            if !toks.iter().all(|t| l.contains(t.as_str())) {
                continue;
            }
        }
        if let Ok(v) = serde_json::from_str::<Visit>(line) {
            out.push(v);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn host_of(url: &str) -> &str {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host)
}

/// Best matches for what is being typed: bookmarks first, then history ranked
/// by host match, visit count and recency. Everything is scanned on demand and
/// dropped again, nothing is cached.
pub fn suggest(q: &str, bookmarks: &[Bookmark], n: usize) -> Vec<Suggestion> {
    let toks = tokens(q);
    if toks.is_empty() {
        return Vec::new();
    }
    let hit = |hay: &str| {
        let l = hay.to_lowercase();
        toks.iter().all(|t| l.contains(t.as_str()))
    };
    let mut scored: Vec<(i64, Suggestion)> = Vec::new();
    for b in bookmarks {
        if hit(&b.url) || hit(&b.title) || hit(&format!("{} {}", b.title, b.url)) {
            let boost = if host_of(&b.url).to_lowercase().starts_with(&toks[0]) { 500 } else { 0 };
            scored.push((2000 + boost, Suggestion { title: b.title.clone(), url: b.url.clone(), kind: "bookmark" }));
        }
    }
    // Aggregate history by URL (count, newest timestamp, newest non-empty title).
    let text = read_tail();
    let mut agg: HashMap<String, (String, u32, u64)> = HashMap::new();
    for line in text.lines() {
        let l = line.to_lowercase();
        if !toks.iter().all(|t| l.contains(t.as_str())) {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Visit>(line) {
            let e = agg.entry(v.u).or_insert((String::new(), 0, 0));
            e.1 += v.c;
            if v.ts >= e.2 {
                e.2 = v.ts;
                if !v.t.is_empty() {
                    e.0 = v.t;
                }
            }
        }
    }
    let now = now();
    for (url, (title, count, last)) in agg {
        if scored.iter().any(|(_, s)| s.url == url) {
            continue;
        }
        let days = (now.saturating_sub(last) / 86_400) as i64;
        let mut score = 100 + (count.min(50) as i64) * 10 + (300 - days * 10).max(0);
        if host_of(&url).to_lowercase().starts_with(&toks[0]) {
            score += 500;
        }
        scored.push((score, Suggestion { title, url, kind: "history" }));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.into_iter().take(n).map(|(_, s)| s).collect()
}

fn rewrite_history(keep: impl Fn(&Visit) -> bool) {
    let Some(p) = history_path() else { return };
    let Ok(text) = std::fs::read_to_string(&p) else { return };
    let tmp = p.with_extension("tmp");
    if let Ok(mut f) = std::fs::File::create(&tmp) {
        for line in text.lines() {
            if let Ok(v) = serde_json::from_str::<Visit>(line) {
                if keep(&v) {
                    let _ = writeln!(f, "{line}");
                }
            }
        }
        drop(f);
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub fn delete_url(url: &str) {
    rewrite_history(|v| v.u != url);
}

/// range: "all" | "hour" | "day"
pub fn clear(range: &str) {
    match range {
        "hour" => {
            let cutoff = now().saturating_sub(3600);
            rewrite_history(|v| v.ts < cutoff);
        }
        "day" => {
            let cutoff = now().saturating_sub(86_400);
            rewrite_history(|v| v.ts < cutoff);
        }
        _ => {
            if let Some(p) = history_path() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// Shrink a huge log to one line per URL (newest KEEP_URLS). Run at startup.
pub fn compact_if_needed() {
    let Some(p) = history_path() else { return };
    let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
    if size <= COMPACT_OVER {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&p) else { return };
    let mut agg: HashMap<String, Visit> = HashMap::new();
    for line in text.lines() {
        if let Ok(v) = serde_json::from_str::<Visit>(line) {
            let e = agg.entry(v.u.clone()).or_insert(Visit { u: v.u.clone(), t: String::new(), ts: 0, c: 0 });
            e.c += v.c;
            if v.ts >= e.ts {
                e.ts = v.ts;
                if !v.t.is_empty() {
                    e.t = v.t;
                }
            }
        }
    }
    let mut all: Vec<Visit> = agg.into_values().collect();
    all.sort_by(|a, b| b.ts.cmp(&a.ts));
    all.truncate(KEEP_URLS);
    all.sort_by(|a, b| a.ts.cmp(&b.ts));
    let tmp = p.with_extension("tmp");
    if let Ok(mut f) = std::fs::File::create(&tmp) {
        for v in &all {
            if let Ok(line) = serde_json::to_string(v) {
                let _ = writeln!(f, "{line}");
            }
        }
        drop(f);
        let _ = std::fs::rename(&tmp, &p);
    }
}
