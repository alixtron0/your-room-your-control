// latest antigravity or claude code session on this machine

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

pub struct Session {
    pub provider: String,
    pub model: String,
    pub dir: String,
    pub last: String,
    pub reply: String,
    pub age_min: u64,
    pub turns: u32,
    pub tokens: u64,
}

pub fn latest() -> Option<Session> {
    let home = env::var("USERPROFILE").or_else(|_| env::var("HOME")).unwrap_or_default();
    if let Some(ag) = latest_antigravity(&home) {
        return Some(ag);
    }
    latest_claude(&home)
}

fn latest_antigravity(home: &str) -> Option<Session> {
    let root = Path::new(home).join(".gemini").join("antigravity").join("brain");
    let dirs = fs::read_dir(&root).ok()?;
    let mut best: Option<(PathBuf, SystemTime)> = None;
    for d in dirs.flatten() {
        let log = d.path().join(".system_generated").join("logs").join("transcript.jsonl");
        let Ok(meta) = fs::metadata(&log) else { continue };
        let Ok(modified) = meta.modified() else { continue };
        if best.as_ref().is_none_or(|(_, t)| modified > *t) {
            best = Some((log, modified));
        }
    }
    let (file, _) = best?;
    let text = fs::read_to_string(&file).ok()?;

    let mut model = String::new();
    let mut dir = String::new();
    let mut last = String::new();
    let mut reply = String::new();
    let mut turns: u32 = 0;
    let mut tokens: u64 = 0;

    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if kind == "USER_INPUT" {
            turns += 1;
            if let Some(c) = v.get("content").and_then(|x| x.as_str()) {
                if let Some(req) = extract_tag(c, "<USER_REQUEST>", "</USER_REQUEST>") {
                    let trimmed = req.trim();
                    if !trimmed.is_empty() {
                        last = clip(trimmed);
                    }
                }
                if let Some(doc) = extract_active_doc(c) {
                    dir = doc;
                }
            }
        } else if kind == "PLANNER_RESPONSE" {
            if let Some(m) = v.get("model").and_then(|x| x.as_str()) {
                model = pretty_model(m);
            }
            if let Some(c) = v.get("content").and_then(|x| x.as_str()) {
                let trimmed = c.trim();
                if !trimmed.is_empty() {
                    reply = clip_len(trimmed, 240);
                }
            }
            let inp = v.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
            let out = v.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
            tokens = tokens.max(inp) + out;
        }
    }

    if turns == 0 && model.is_empty() {
        return None;
    }
    Some(Session {
        provider: "Antigravity".to_string(),
        model: if model.is_empty() { "Antigravity".to_string() } else { model },
        dir: if dir.is_empty() { "workspace".to_string() } else { dir },
        last,
        reply,
        age_min: age_minutes(&file),
        turns,
        tokens,
    })
}

fn extract_tag<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = s.find(open)? + open.len();
    let rest = &s[start..];
    let end = rest.find(close)?;
    Some(&rest[..end])
}

fn extract_active_doc(s: &str) -> Option<String> {
    let idx = s.find("Active Document:")?;
    let line = s[idx + 16..].lines().next()?.trim();
    let path = line.split(" (").next()?.trim();
    let p = Path::new(path);
    // prefer project root folder over filename
    let comps: Vec<String> = p
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    if comps.len() >= 2 {
        for win in comps.windows(2) {
            if win[0].eq_ignore_ascii_case("desktop") || win[0].eq_ignore_ascii_case("projects") {
                return Some(win[1].clone());
            }
        }
        return Some(comps[comps.len() - 2].clone());
    }
    p.file_name().map(|f| f.to_string_lossy().to_string())
}

fn pretty_model(raw: &str) -> String {
    raw.split('-')
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                None => String::new(),
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn latest_claude(home: &str) -> Option<Session> {
    let root = Path::new(home).join(".claude").join("projects");
    let newest = newest_file(&root)?;
    let text = fs::read_to_string(&newest).ok()?;
    let mut model = String::new();
    let mut dir = String::new();
    let mut last = String::new();
    let mut turns: u32 = 0;
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if let Some(cwd) = v.get("cwd").and_then(|c| c.as_str()) {
            dir = cwd.to_string();
        }
        let Some(msg) = v.get("message") else { continue };
        let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if kind == "assistant" {
            if let Some(m) = msg.get("model").and_then(|m| m.as_str()) {
                model = m.to_string();
            }
        }
        if kind == "user" {
            turns += 1;
            let prompt = match msg.get("content") {
                None => String::new(),
                Some(c) => match c.as_str() {
                    Some(s) => s.to_string(),
                    None => join_blocks(c),
                },
            };
            if !prompt.is_empty() {
                last = clip(&prompt);
            }
        }
    }
    if model.is_empty() && dir.is_empty() {
        return None;
    }
    Some(Session {
        provider: "Claude".to_string(),
        model,
        dir,
        last,
        reply: String::new(),
        age_min: age_minutes(&newest),
        turns,
        tokens: 0,
    })
}

fn newest_file(root: &Path) -> Option<PathBuf> {
    let dirs = fs::read_dir(root).ok()?;
    let mut best: (Option<PathBuf>, SystemTime) = (None, SystemTime::UNIX_EPOCH);
    for d in dirs.flatten() {
        let Ok(files) = fs::read_dir(d.path()) else { continue };
        for f in files.flatten() {
            if !f.file_name().to_string_lossy().ends_with(".jsonl") {
                continue;
            }
            let Ok(m) = f.metadata().and_then(|s| s.modified()) else { continue };
            if best.0.is_none() || m > best.1 {
                best = (Some(f.path()), m);
            }
        }
    }
    best.0
}

fn join_blocks(content: &Value) -> String {
    let Some(parts) = content.as_array() else { return String::new() };
    let mut out = Vec::new();
    for b in parts {
        if b.get("type").and_then(|t| t.as_str()).unwrap_or("") == "text" {
            out.push(b.get("text").and_then(|t| t.as_str()).unwrap_or(""));
        }
    }
    out.join(" ")
}

fn clip(s: &str) -> String {
    clip_len(s, 84)
}

fn clip_len(s: &str, max_chars: usize) -> String {
    let flat = s
        .replace("**", "")
        .replace('`', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() <= max_chars {
        return flat;
    }
    chars[..max_chars].iter().collect::<String>() + "…"
}

fn age_minutes(p: &Path) -> u64 {
    let Ok(then) = p.metadata().and_then(|s| s.modified()) else { return 0 };
    match SystemTime::now().duration_since(then) {
        Err(_) => 0,
        Ok(d) => d.as_secs() / 60,
    }
}
