//! Antigravity (`agy` and `agy acp`) session and transcript reader (1.9 plan, task A-1).
//!
//! Reads per-conversation transcripts from
//! `<store>/brain/<conv-id>/.system_generated/logs/transcript.jsonl`, titles
//! from `<store>/annotations/<conv-id>.pbtxt`, subagent links from
//! `<store>/brain/<conv-id>/.system_generated/messages/*.json` metadata, and
//! live working directories from open file holders. Only numbers, timestamps,
//! paths, model names, tool names, titles, and conversation ids leave this
//! module; prompt text, response content, and thinking text are never stored,
//! logged, or placed in warnings.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;

use crate::harness::ProcSource;
use crate::paths::AgyPaths;
use crate::project;
use crate::transcripts::Tokens;

/// Maximum bytes read from an `<id>.pbtxt` annotation file (64 KiB).
const MAX_ANNOTATION_BYTES: usize = 64 * 1024;
/// The UTF-8 byte order mark some writers emit at byte 0.
const BYTE_ORDER_MARK: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// One `PLANNER_RESPONSE` step: its timestamp, model slug, and per-step tokens.
pub type AgyTokenPoint = (DateTime<Utc>, String, Tokens);

/// The current turn state of an Antigravity conversation, from its last valid
/// transcript line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyTurnState {
    Busy,
    Idle,
    Waiting,
}

/// One Antigravity conversation, as its transcript, annotation, and metadata
/// give it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgySession {
    pub id: String,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub started: DateTime<Utc>,
    pub last: DateTime<Utc>,
    pub tokens: Tokens,
    pub steps: Vec<AgyTokenPoint>,
    pub last_hour: Option<Tokens>,
    pub turn: AgyTurnState,
    pub title: Option<String>,
    pub parent: Option<String>,
    pub agent_kind: Option<String>,
    pub holds_open: bool,
    pub(crate) transcript_file: PathBuf,
    pub(crate) recorded_file: PathBuf,
}

/// What one read of Antigravity stores found, and what could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgyRead {
    pub sessions: Vec<AgySession>,
    pub warnings: Vec<String>,
}

/// Hints used to determine whether an older conversation is still open and to
/// resolve each conversation's working directory.
#[derive(Debug, Clone, Copy)]
pub struct AgyCwdHints<'a> {
    pub holder_cwds: &'a BTreeMap<PathBuf, String>,
    pub recorded_cwds: &'a BTreeMap<String, String>,
    pub statusline_cwds: &'a BTreeMap<String, String>,
    pub open_files: &'a BTreeSet<PathBuf>,
}

/// Map each open file path held by a running process to that process's
/// canonical working directory.
///
/// Processes are walked in ascending PID order so ties are deterministic.
/// Processes without a readable `cwd` or open-file list are skipped.
pub fn holder_cwds_from_procs(procs: &dyn ProcSource) -> BTreeMap<PathBuf, String> {
    let mut map = BTreeMap::new();
    let Ok(mut pids) = procs.pids() else {
        return map;
    };
    pids.sort_unstable();
    for pid in pids {
        let Some(cwd) = procs.cwd(pid) else {
            continue;
        };
        let Some(cwd_str) = cwd.to_str() else {
            continue;
        };
        if cwd_str.trim().is_empty() {
            continue;
        }
        let canonical = project::canonical_cwd(cwd_str);
        let Ok(files) = procs.open_files(pid) else {
            continue;
        };
        for file in files {
            if !file.as_os_str().is_empty() {
                map.entry(file).or_insert_with(|| canonical.clone());
            }
        }
    }
    map
}

/// Read Antigravity conversations across `stores` whose transcripts were
/// modified at or after `since` or whose database/transcript files are open in
/// `hints.open_files`.
pub fn sessions(
    stores: &[AgyPaths],
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    hints: &AgyCwdHints,
) -> AgyRead {
    let mut read = AgyRead::default();
    let mut brain_ids: BTreeSet<String> = BTreeSet::new();
    let mut by_id: BTreeMap<String, AgySession> = BTreeMap::new();
    let mut message_dirs: BTreeSet<(String, PathBuf)> = BTreeSet::new();

    for store in stores {
        let brain_dir = store.brain_dir();
        let entries = match fs::read_dir(&brain_dir) {
            Ok(entries) => entries,
            Err(source) if source.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => {
                read.warnings
                    .push(format!("{}: {source}", brain_dir.display()));
                continue;
            }
        };
        let mut dirs: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(source) => {
                    read.warnings
                        .push(format!("{}: {source}", brain_dir.display()));
                    continue;
                }
            };
            if !is_dir_entry(&entry, &mut read.warnings) {
                continue;
            }
            let name = entry.file_name();
            let Some(conv_id) = name.to_str() else {
                continue;
            };
            if conv_id.is_empty() {
                continue;
            }
            brain_ids.insert(conv_id.to_string());
            dirs.push((conv_id.to_string(), entry.path()));
        }
        dirs.sort_by(|a, b| a.0.cmp(&b.0));

        for (conv_id, conv_dir) in dirs {
            let transcript_file = conv_dir
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            let metadata = match fs::metadata(&transcript_file) {
                Ok(metadata) => metadata,
                Err(source) if source.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => {
                    read.warnings
                        .push(format!("{}: {source}", transcript_file.display()));
                    continue;
                }
            };

            let candidates = conversation_file_candidates(store, &conv_id, &transcript_file);
            let holds_open = any_path_open(&candidates, hints.open_files);
            if !holds_open {
                match metadata.modified() {
                    Ok(modified) => {
                        let modified: DateTime<Utc> = modified.into();
                        if modified < since {
                            continue;
                        }
                    }
                    Err(source) => {
                        read.warnings.push(format!(
                            "{}: the last write cannot be read, so the file was not read: {source}",
                            transcript_file.display()
                        ));
                        continue;
                    }
                }
            }

            let Some(parsed) = read_transcript(&transcript_file, now, &mut read.warnings) else {
                continue;
            };

            let cwd = resolve_direct_cwd(&conv_id, &candidates, hints);
            let annotation_file = store.annotations_dir().join(format!("{conv_id}.pbtxt"));
            let title = read_annotation_title(&annotation_file, &mut read.warnings);
            let recorded_file = crate::transcripts::file_below(&brain_dir, &transcript_file);

            let session = AgySession {
                id: conv_id.clone(),
                cwd,
                model: parsed.model,
                started: parsed.started,
                last: parsed.last,
                tokens: parsed.tokens,
                steps: parsed.steps,
                last_hour: Some(parsed.last_hour),
                turn: parsed.turn,
                title,
                parent: None,
                agent_kind: None,
                holds_open,
                transcript_file,
                recorded_file,
            };

            let messages_dir = conv_dir.join(".system_generated").join("messages");
            message_dirs.insert((conv_id.clone(), messages_dir));

            match by_id.get_mut(&conv_id) {
                None => {
                    by_id.insert(conv_id, session);
                }
                Some(existing) => {
                    if session.last > existing.last {
                        let merged_open = existing.holds_open || session.holds_open;
                        let fallback_cwd = existing.cwd.clone();
                        let fallback_title = existing.title.clone();
                        *existing = session;
                        existing.holds_open = merged_open;
                        if existing.cwd.is_none() {
                            existing.cwd = fallback_cwd;
                        }
                        if existing.title.is_none() {
                            existing.title = fallback_title;
                        }
                    } else {
                        existing.holds_open |= session.holds_open;
                        if existing.cwd.is_none() {
                            existing.cwd = session.cwd;
                        }
                        if existing.title.is_none() {
                            existing.title = session.title;
                        }
                    }
                }
            }
        }
    }

    let links = collect_subagent_links(&message_dirs, &brain_ids, &by_id, &mut read.warnings);
    for (id, session) in &mut by_id {
        session.parent = links.parents.get(id).cloned();
        session.agent_kind = links.agent_kinds.get(id).cloned();
    }

    resolve_inherited_cwds(&mut by_id, hints);

    let mut sessions: Vec<AgySession> = by_id.into_values().collect();
    sessions.sort_by(|a, b| a.started.cmp(&b.started).then_with(|| a.id.cmp(&b.id)));
    read.sessions = sessions;
    read
}

/// The four files that identify an active Antigravity conversation: its SQLite
/// database (`conversations/<id>.db`, `-wal`, `-shm`) and its `transcript.jsonl`.
fn conversation_file_candidates(
    store: &AgyPaths,
    conv_id: &str,
    transcript_file: &Path,
) -> [PathBuf; 4] {
    let convs = store.conversations_dir();
    [
        convs.join(format!("{conv_id}.db")),
        convs.join(format!("{conv_id}.db-wal")),
        convs.join(format!("{conv_id}.db-shm")),
        transcript_file.to_path_buf(),
    ]
}

/// Whether any candidate path (raw or canonicalized) appears in `open_files`.
fn any_path_open(candidates: &[PathBuf], open_files: &BTreeSet<PathBuf>) -> bool {
    if open_files.is_empty() {
        return false;
    }
    for path in candidates {
        if open_files.contains(path) {
            return true;
        }
        if let Ok(resolved) = fs::canonicalize(path) {
            if open_files.contains(&resolved) {
                return true;
            }
        }
    }
    false
}

/// Resolve a conversation's direct `cwd` from priorities (1)–(3):
/// (1) `holder_cwds` on any open candidate file (raw or canonicalized),
/// (2) `statusline_cwds`, (3) `recorded_cwds`.
fn resolve_direct_cwd(
    conv_id: &str,
    candidates: &[PathBuf],
    hints: &AgyCwdHints,
) -> Option<String> {
    for path in candidates {
        if let Some(cwd) = hints
            .holder_cwds
            .get(path)
            .and_then(|value| clean_cwd(value))
        {
            return Some(cwd);
        }
        if let Ok(resolved) = fs::canonicalize(path) {
            if let Some(cwd) = hints
                .holder_cwds
                .get(&resolved)
                .and_then(|value| clean_cwd(value))
            {
                return Some(cwd);
            }
        }
    }
    if let Some(cwd) = hints
        .statusline_cwds
        .get(conv_id)
        .and_then(|value| clean_cwd(value))
    {
        return Some(cwd);
    }
    hints
        .recorded_cwds
        .get(conv_id)
        .and_then(|value| clean_cwd(value))
}

fn clean_cwd(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(project::canonical_cwd(value))
    }
}

/// Fill priority (4) `cwd` by inheriting along each session's resolved `parent`
/// chain (with cycle protection).
fn resolve_inherited_cwds(by_id: &mut BTreeMap<String, AgySession>, hints: &AgyCwdHints) {
    let resolved: BTreeMap<String, Option<String>> = by_id
        .keys()
        .filter_map(|id| {
            if by_id.get(id)?.cwd.is_some() {
                return None;
            }
            let mut visited = BTreeSet::new();
            visited.insert(id.clone());
            let mut current = by_id.get(id)?.parent.clone();
            while let Some(parent_id) = current {
                if !visited.insert(parent_id.clone()) {
                    break;
                }
                if let Some(parent) = by_id.get(&parent_id) {
                    if let Some(cwd) = &parent.cwd {
                        return Some((id.clone(), Some(cwd.clone())));
                    }
                    current = parent.parent.clone();
                } else {
                    let from_hints = hints
                        .statusline_cwds
                        .get(&parent_id)
                        .and_then(|v| clean_cwd(v))
                        .or_else(|| {
                            hints
                                .recorded_cwds
                                .get(&parent_id)
                                .and_then(|v| clean_cwd(v))
                        });
                    return Some((id.clone(), from_hints));
                }
            }
            None
        })
        .collect();

    for (id, cwd) in resolved {
        if let (Some(session), Some(cwd)) = (by_id.get_mut(&id), cwd) {
            session.cwd = Some(cwd);
        }
    }
}

/// Whether `entry` is a folder, following symlinks cleanly.
fn is_dir_entry(entry: &fs::DirEntry, warnings: &mut Vec<String>) -> bool {
    let path = entry.path();
    let kind = match entry.file_type() {
        Ok(kind) => kind,
        Err(source) => {
            warnings.push(format!("{}: {source}", path.display()));
            return false;
        }
    };
    if !kind.is_symlink() {
        return kind.is_dir();
    }
    match fs::metadata(&path) {
        Ok(metadata) => metadata.is_dir(),
        Err(source) => {
            warnings.push(format!(
                "{}: the link cannot be followed: {source}",
                path.display()
            ));
            false
        }
    }
}

/// Only the non-secret metadata fields read from a `transcript.jsonl` line.
/// `content`, `thinking`, tool arguments, and prompts are never deserialized.
#[derive(Deserialize)]
struct TranscriptLine {
    step_index: Option<u64>,
    created_at: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    status: Option<String>,
    model: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Deserialize)]
struct ToolCall {
    name: Option<String>,
}

struct ParsedTranscript {
    started: DateTime<Utc>,
    last: DateTime<Utc>,
    model: Option<String>,
    tokens: Tokens,
    steps: Vec<AgyTokenPoint>,
    last_hour: Tokens,
    turn: AgyTurnState,
}

/// Parse all complete newline-terminated lines of one `transcript.jsonl`.
/// A torn trailing line without `\n` is ignored without warning; a malformed
/// whole line warns (`<path>:<line>: ...`) and scanning continues.
fn read_transcript(
    file: &Path,
    now: DateTime<Utc>,
    warnings: &mut Vec<String>,
) -> Option<ParsedTranscript> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(source) => {
            warnings.push(format!("{}: {source}", file.display()));
            return None;
        }
    };
    let bytes = bytes.strip_prefix(&BYTE_ORDER_MARK).unwrap_or(&bytes);
    let end = bytes.iter().rposition(|byte| *byte == b'\n')?;

    let mut started: Option<DateTime<Utc>> = None;
    let mut last: Option<DateTime<Utc>> = None;
    let mut model: Option<String> = None;
    let mut model_at: Option<DateTime<Utc>> = None;
    let mut tokens = Tokens::default();
    let mut steps: Vec<AgyTokenPoint> = Vec::new();
    let mut turn = AgyTurnState::Busy;

    for (index, raw) in bytes[..end].split(|byte| *byte == b'\n').enumerate() {
        let line_no = index + 1;
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if raw.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let text = match std::str::from_utf8(raw) {
            Ok(text) => text,
            Err(_) => {
                warnings.push(format!(
                    "{}:{line_no}: line is not valid UTF-8",
                    file.display()
                ));
                continue;
            }
        };
        let line: TranscriptLine = match serde_json::from_str(text) {
            Ok(line) => line,
            Err(error) => {
                // Report only line/column, never error.to_string(), so no
                // string value from the file can leak into a warning.
                warnings.push(format!(
                    "{}:{line_no}: malformed JSON (column {})",
                    file.display(),
                    error.column()
                ));
                continue;
            }
        };
        let Some(created_raw) = line.created_at.as_deref() else {
            warnings.push(format!("{}:{line_no}: missing created_at", file.display()));
            continue;
        };
        let at = match DateTime::parse_from_rfc3339(created_raw) {
            Ok(at) => at.with_timezone(&Utc),
            Err(_) => {
                warnings.push(format!(
                    "{}:{line_no}: invalid RFC 3339 created_at",
                    file.display()
                ));
                continue;
            }
        };
        let Some(kind) = line.kind.as_deref() else {
            warnings.push(format!("{}:{line_no}: missing type", file.display()));
            continue;
        };

        if started.is_none() {
            started = Some(at);
        }
        last = Some(last.map_or(at, |prev| prev.max(at)));
        turn = turn_state_of(kind, &line);

        if kind == "PLANNER_RESPONSE" {
            let step_model = line
                .model
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            if let Some(name) = &step_model {
                if model_at.is_none_or(|prev| at >= prev) {
                    model = Some(name.clone());
                    model_at = Some(at);
                }
            }
            match (
                step_model,
                line.input_tokens,
                line.output_tokens,
                line.cache_read_tokens,
            ) {
                (Some(step_model), Some(input), Some(output), Some(cache_read)) => {
                    let step_tokens = Tokens {
                        input,
                        out: output,
                        cw: 0,
                        cr: cache_read,
                    };
                    tokens += step_tokens;
                    steps.push((at, step_model, step_tokens));
                }
                (step_model, input, output, cache_read) => {
                    let mut missing = Vec::new();
                    if step_model.is_none() {
                        missing.push("model");
                    }
                    if input.is_none() {
                        missing.push("input_tokens");
                    }
                    if output.is_none() {
                        missing.push("output_tokens");
                    }
                    if cache_read.is_none() {
                        missing.push("cache_read_tokens");
                    }
                    let step_label = match line.step_index {
                        Some(step) => format!("step {step}"),
                        None => format!("line {line_no}"),
                    };
                    warnings.push(format!(
                        "{}:{line_no}: {step_label} PLANNER_RESPONSE is missing {}",
                        file.display(),
                        missing.join(", ")
                    ));
                }
            }
        }
    }

    let (Some(started), Some(last)) = (started, last) else {
        return None;
    };

    let cutoff = now - Duration::minutes(60);
    let mut last_hour = Tokens::default();
    for (at, _, step_tokens) in &steps {
        if *at > cutoff {
            last_hour += *step_tokens;
        }
    }

    Some(ParsedTranscript {
        started,
        last,
        model,
        tokens,
        steps,
        last_hour,
        turn,
    })
}

fn turn_state_of(kind: &str, line: &TranscriptLine) -> AgyTurnState {
    if kind != "PLANNER_RESPONSE" {
        return AgyTurnState::Busy;
    }
    let calls = line.tool_calls.as_deref().unwrap_or(&[]);
    if calls
        .iter()
        .any(|call| call.name.as_deref() == Some("ask_question"))
    {
        return AgyTurnState::Waiting;
    }
    if calls.is_empty() && line.status.as_deref() == Some("DONE") {
        return AgyTurnState::Idle;
    }
    AgyTurnState::Busy
}

/// Read `<store>/annotations/<conv-id>.pbtxt` (up to 64 KiB) and extract its
/// top-level `title: "..."`, normalized via [`crate::transcripts::session_title`].
fn read_annotation_title(path: &Path, warnings: &mut Vec<String>) -> Option<String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return None,
        Err(source) => {
            warnings.push(format!("{}: {source}", path.display()));
            return None;
        }
    };
    let mut buf = Vec::new();
    if let Err(source) = file
        .take((MAX_ANNOTATION_BYTES + 1) as u64)
        .read_to_end(&mut buf)
    {
        warnings.push(format!("{}: {source}", path.display()));
        return None;
    }
    if buf.len() > MAX_ANNOTATION_BYTES {
        warnings.push(format!(
            "{}: annotation exceeds {MAX_ANNOTATION_BYTES} bytes",
            path.display()
        ));
        return None;
    }
    match parse_pbtxt_title(&buf) {
        Ok(Some(raw)) => crate::transcripts::session_title(raw),
        Ok(None) => None,
        Err(reason) => {
            warnings.push(format!("{}: {reason}", path.display()));
            None
        }
    }
}

/// Parse the top-level `title: "..."` string field from a protobuf text format
/// buffer, unescaping `\"`, `\\`, `\n`, `\t`, `\r`, `\'`, `\xHH`, and `\NNN`
/// octal UTF-8 byte escapes.
fn parse_pbtxt_title(bytes: &[u8]) -> Result<Option<String>, &'static str> {
    let mut pos = 0;
    let mut depth: usize = 0;
    let mut title: Option<String> = None;

    while pos < bytes.len() {
        let byte = bytes[pos];
        if byte.is_ascii_whitespace() {
            pos += 1;
            continue;
        }
        if byte == b'#' {
            skip_pbtxt_comment(bytes, &mut pos);
            continue;
        }
        if byte == b'{' || byte == b'<' {
            depth += 1;
            pos += 1;
            continue;
        }
        if byte == b'}' || byte == b'>' {
            depth = depth.saturating_sub(1);
            pos += 1;
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            skip_pbtxt_string(bytes, &mut pos, byte)?;
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = pos;
            while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                pos += 1;
            }
            let ident = &bytes[start..pos];
            if depth == 0 && ident == b"title" {
                skip_pbtxt_ws_and_comments(bytes, &mut pos);
                if bytes.get(pos) == Some(&b':') {
                    pos += 1;
                    skip_pbtxt_ws_and_comments(bytes, &mut pos);
                    if matches!(bytes.get(pos), Some(b'"' | b'\'')) {
                        let mut out = Vec::new();
                        while let Some(&quote @ (b'"' | b'\'')) = bytes.get(pos) {
                            parse_pbtxt_string(bytes, &mut pos, quote, &mut out)?;
                            skip_pbtxt_ws_and_comments(bytes, &mut pos);
                        }
                        let decoded = String::from_utf8(out)
                            .map_err(|_| "title contains invalid UTF-8 bytes")?;
                        title = Some(decoded);
                    }
                }
            }
            continue;
        }
        pos += 1;
    }

    Ok(title)
}

fn skip_pbtxt_comment(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos] != b'\n' {
        *pos += 1;
    }
}

fn skip_pbtxt_ws_and_comments(bytes: &[u8], pos: &mut usize) {
    loop {
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if bytes.get(*pos) == Some(&b'#') {
            skip_pbtxt_comment(bytes, pos);
        } else {
            break;
        }
    }
}

fn skip_pbtxt_string(bytes: &[u8], pos: &mut usize, quote: u8) -> Result<(), &'static str> {
    *pos += 1;
    while *pos < bytes.len() {
        let b = bytes[*pos];
        *pos += 1;
        if b == quote {
            return Ok(());
        }
        if b == b'\n' {
            return Err("unterminated string literal in annotation");
        }
        if b == b'\\' {
            if *pos >= bytes.len() {
                return Err("unterminated escape in annotation");
            }
            *pos += 1;
        }
    }
    Err("unterminated string literal in annotation")
}

fn parse_pbtxt_string(
    bytes: &[u8],
    pos: &mut usize,
    quote: u8,
    out: &mut Vec<u8>,
) -> Result<(), &'static str> {
    *pos += 1; // opening quote
    while *pos < bytes.len() {
        let b = bytes[*pos];
        *pos += 1;
        if b == quote {
            return Ok(());
        }
        if b == b'\n' {
            return Err("unterminated title string");
        }
        if b == b'\\' {
            if *pos >= bytes.len() {
                return Err("unterminated escape in title");
            }
            let esc = bytes[*pos];
            *pos += 1;
            match esc {
                b'"' => out.push(b'"'),
                b'\'' => out.push(b'\''),
                b'\\' => out.push(b'\\'),
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0c),
                b'v' => out.push(0x0b),
                b'0'..=b'7' => {
                    let mut val = u16::from(esc - b'0');
                    for _ in 0..2 {
                        let Some(&next) = bytes.get(*pos) else {
                            break;
                        };
                        if matches!(next, b'0'..=b'7') {
                            val = val * 8 + u16::from(next - b'0');
                            *pos += 1;
                        } else {
                            break;
                        }
                    }
                    if val > 255 {
                        return Err("octal escape out of byte range in title");
                    }
                    out.push(val as u8);
                }
                b'x' | b'X' => {
                    let mut val = 0u8;
                    let mut digits = 0u8;
                    while digits < 2 {
                        let Some(&next) = bytes.get(*pos) else {
                            break;
                        };
                        let Some(digit) = hex_nibble(next) else {
                            break;
                        };
                        val = val * 16 + digit;
                        *pos += 1;
                        digits += 1;
                    }
                    if digits == 0 {
                        return Err("invalid hex escape in title");
                    }
                    out.push(val);
                }
                _ => return Err("unknown escape sequence in title"),
            }
        } else {
            out.push(b);
        }
    }
    Err("unterminated title string")
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Only the non-secret metadata fields of `.system_generated/messages/*.json`.
/// `content` and any prompt/response payload fields are never deserialized.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageMeta {
    sender: Option<String>,
    recipient: Option<String>,
    source_metadata: Option<SourceMetadata>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceMetadata {
    conversation_id: Option<String>,
    root_conversation_id: Option<String>,
    #[serde(alias = "Role")]
    role: Option<String>,
    #[serde(alias = "TypeName")]
    type_name: Option<String>,
    tool: Option<SourceTool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceTool {
    conversation_id: Option<String>,
    tool_call: Option<SourceToolCall>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceToolCall {
    name: Option<String>,
    #[serde(alias = "Role")]
    role: Option<String>,
    #[serde(alias = "TypeName")]
    type_name: Option<String>,
}

#[derive(Default)]
struct SubagentLinks {
    parents: BTreeMap<String, String>,
    agent_kinds: BTreeMap<String, String>,
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Read metadata-only fields from `.system_generated/messages/*.json` of all
/// read conversations, link subagents to their parent conversations, extract
/// non-secret `agent_kind` when present, and break any parent cycle.
fn collect_subagent_links(
    message_dirs: &BTreeSet<(String, PathBuf)>,
    brain_ids: &BTreeSet<String>,
    by_id: &BTreeMap<String, AgySession>,
    warnings: &mut Vec<String>,
) -> SubagentLinks {
    let mut invoke_links: BTreeMap<String, String> = BTreeMap::new();
    let mut root_links: BTreeMap<String, String> = BTreeMap::new();
    let mut known_roots: BTreeSet<String> = BTreeSet::new();
    let mut message_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut agent_kinds: BTreeMap<String, String> = BTreeMap::new();

    for (conv_id, dir) in message_dirs {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(source) if source.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => {
                warnings.push(format!("{}: {source}", dir.display()));
                continue;
            }
        };
        let mut files: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(source) => {
                    warnings.push(format!("{}: {source}", dir.display()));
                    continue;
                }
            };
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
                files.push(path);
            }
        }
        files.sort();

        for path in files {
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(source) if source.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => {
                    warnings.push(format!("{}: {source}", path.display()));
                    continue;
                }
            };
            let meta: MessageMeta = match serde_json::from_reader(BufReader::new(file)) {
                Ok(meta) => meta,
                Err(error) => {
                    warnings.push(format!(
                        "{}: malformed JSON at line {} column {}",
                        path.display(),
                        error.line(),
                        error.column()
                    ));
                    continue;
                }
            };

            let sender = non_empty(meta.sender.as_deref());
            let recipient = non_empty(meta.recipient.as_deref());
            let src = meta.source_metadata.as_ref();
            let src_conv = src.and_then(|s| non_empty(s.conversation_id.as_deref()));
            let root_conv = src.and_then(|s| non_empty(s.root_conversation_id.as_deref()));
            let tool = src.and_then(|s| s.tool.as_ref());
            let tool_conv = tool.and_then(|t| non_empty(t.conversation_id.as_deref()));
            let tool_call = tool.and_then(|t| t.tool_call.as_ref());
            let tool_name = tool_call.and_then(|tc| non_empty(tc.name.as_deref()));
            let kind = src
                .and_then(|s| non_empty(s.role.as_deref()))
                .or_else(|| tool_call.and_then(|tc| non_empty(tc.role.as_deref())))
                .or_else(|| src.and_then(|s| non_empty(s.type_name.as_deref())))
                .or_else(|| tool_call.and_then(|tc| non_empty(tc.type_name.as_deref())))
                .filter(|role| !is_generic_chat_role(role));

            if let Some(root) = root_conv {
                if root != conv_id {
                    known_roots.insert(root.to_string());
                    root_links
                        .entry(conv_id.clone())
                        .or_insert_with(|| root.to_string());
                }
            }

            if tool_name == Some("invoke_subagent") {
                let fields = InvokeFields {
                    conv_id,
                    sender,
                    recipient,
                    tool_conv,
                    src_conv,
                    root_conv,
                };
                if let Some((child, parent)) = invoke_subagent_pair(&fields, brain_ids) {
                    invoke_links
                        .entry(child.to_string())
                        .or_insert_with(|| parent.to_string());
                    if let Some(kind) = kind {
                        agent_kinds
                            .entry(child.to_string())
                            .or_insert_with(|| kind.to_string());
                    }
                }
            } else if let Some(kind) = kind {
                let target = match (sender, recipient) {
                    (Some(s), Some(r)) if r == conv_id && s != conv_id && brain_ids.contains(s) => {
                        s
                    }
                    _ => conv_id.as_str(),
                };
                agent_kinds
                    .entry(target.to_string())
                    .or_insert_with(|| kind.to_string());
            }

            if let (Some(sender), Some(recipient)) = (sender, recipient) {
                if sender != recipient
                    && brain_ids.contains(sender)
                    && brain_ids.contains(recipient)
                {
                    message_pairs.insert((sender.to_string(), recipient.to_string()));
                }
            }
        }
    }

    let mut parents: BTreeMap<String, String> = invoke_links;
    for (child, parent) in root_links {
        parents.entry(child).or_insert(parent);
    }

    // Apply plain sender -> recipient fallback only when it does not contradict
    // stronger links, known roots, or a bidirectional pair's chronological order.
    let mut ordered_pairs: Vec<(String, String)> = message_pairs.iter().cloned().collect();
    ordered_pairs.sort_by(|a, b| {
        let a_started = by_id.get(&a.0).map(|s| s.started);
        let b_started = by_id.get(&b.0).map(|s| s.started);
        b_started.cmp(&a_started).then_with(|| a.cmp(b))
    });
    for (sender, recipient) in ordered_pairs {
        if parents.contains_key(&sender) || known_roots.contains(&sender) {
            continue;
        }
        if is_ancestor(&parents, &sender, &recipient) {
            continue;
        }
        if message_pairs.contains(&(recipient.clone(), sender.clone())) {
            // Bidirectional messages without invoke_subagent or rootConversationId:
            // keep only the link from the newer conversation to the older one.
            let sender_older = match (by_id.get(&sender), by_id.get(&recipient)) {
                (Some(s), Some(r)) => (s.started, &sender) < (r.started, &recipient),
                _ => sender < recipient,
            };
            if sender_older {
                continue;
            }
        }
        parents.insert(sender, recipient);
    }

    break_parent_cycles(&mut parents, by_id);

    SubagentLinks {
        parents,
        agent_kinds,
    }
}

fn is_generic_chat_role(role: &str) -> bool {
    role.eq_ignore_ascii_case("user")
        || role.eq_ignore_ascii_case("assistant")
        || role.eq_ignore_ascii_case("system")
}

struct InvokeFields<'a> {
    conv_id: &'a str,
    sender: Option<&'a str>,
    recipient: Option<&'a str>,
    tool_conv: Option<&'a str>,
    src_conv: Option<&'a str>,
    root_conv: Option<&'a str>,
}

/// Extract `(child, parent)` from an `invoke_subagent` message found inside
/// `fields.conv_id`'s `messages/` folder.
fn invoke_subagent_pair<'a>(
    fields: &InvokeFields<'a>,
    brain_ids: &BTreeSet<String>,
) -> Option<(&'a str, &'a str)> {
    if let Some(parent) = fields.tool_conv {
        if let Some(child) = fields
            .recipient
            .filter(|c| *c != parent && brain_ids.contains(*c))
        {
            return Some((child, parent));
        }
        if fields.conv_id != parent {
            return Some((fields.conv_id, parent));
        }
        if let Some(child) = fields
            .sender
            .filter(|c| *c != parent && brain_ids.contains(*c))
        {
            return Some((child, parent));
        }
    }
    if let Some(parent) = fields.src_conv.filter(|p| *p != fields.conv_id) {
        if let Some(child) = fields
            .recipient
            .filter(|c| *c != parent && brain_ids.contains(*c))
        {
            return Some((child, parent));
        }
        return Some((fields.conv_id, parent));
    }
    if let (Some(sender), Some(recipient)) = (fields.sender, fields.recipient) {
        if sender != recipient && brain_ids.contains(sender) && brain_ids.contains(recipient) {
            return Some((recipient, sender));
        }
    }
    if let Some(root) = fields.root_conv {
        if root != fields.conv_id {
            return Some((fields.conv_id, root));
        }
    }
    None
}

/// Whether `candidate_ancestor` appears in `node`'s current parent chain.
fn is_ancestor(parents: &BTreeMap<String, String>, candidate_ancestor: &str, node: &str) -> bool {
    let mut visited = BTreeSet::new();
    let mut current = Some(node);
    while let Some(id) = current {
        if !visited.insert(id) {
            break;
        }
        let Some(parent) = parents.get(id).map(String::as_str) else {
            break;
        };
        if parent == candidate_ancestor {
            return true;
        }
        current = Some(parent);
    }
    false
}

/// Remove one edge from every cycle in `parents`, choosing the oldest session
/// in the cycle (earliest `started`, then lexicographically smallest id) as the
/// root.
fn break_parent_cycles(
    parents: &mut BTreeMap<String, String>,
    by_id: &BTreeMap<String, AgySession>,
) {
    let keys: Vec<String> = parents.keys().cloned().collect();
    for start in keys {
        let mut path: Vec<String> = Vec::new();
        let mut index_of: BTreeMap<String, usize> = BTreeMap::new();
        let mut current = Some(start);
        while let Some(node) = current {
            if let Some(&cycle_start) = index_of.get(&node) {
                let cycle = &path[cycle_start..];
                if let Some(root) = cycle
                    .iter()
                    .min_by(|a, b| {
                        let a_key = (
                            by_id.get(*a).map(|s| s.started).is_none(),
                            by_id.get(*a).map(|s| s.started),
                            *a,
                        );
                        let b_key = (
                            by_id.get(*b).map(|s| s.started).is_none(),
                            by_id.get(*b).map(|s| s.started),
                            *b,
                        );
                        a_key.cmp(&b_key)
                    })
                    .cloned()
                {
                    parents.remove(&root);
                }
                break;
            }
            index_of.insert(node.clone(), path.len());
            path.push(node.clone());
            current = parents.get(&node).cloned();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::io;
    use std::path::Path;

    use filetime::FileTime;
    use tempfile::TempDir;

    const CONV_A: &str = "11111111-1111-4111-8111-111111111111";
    const CONV_B: &str = "22222222-2222-4222-8222-222222222222";
    const CONV_C: &str = "33333333-3333-4333-8333-333333333333";
    const CONV_D: &str = "44444444-4444-4444-8444-444444444444";
    const CONV_E: &str = "55555555-5555-4555-8555-555555555555";
    const CONV_F: &str = "66666666-6666-4666-8666-666666666666";

    fn at(rfc3339: &str) -> DateTime<Utc> {
        rfc3339.parse().expect("valid RFC3339 timestamp")
    }

    fn make_store() -> (TempDir, AgyPaths) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = AgyPaths::at(&tmp.path().join("antigravity-cli"));
        (tmp, store)
    }

    fn transcript_path(store: &AgyPaths, conv_id: &str) -> PathBuf {
        store
            .brain_dir()
            .join(conv_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl")
    }

    fn write_transcript(store: &AgyPaths, conv_id: &str, content: &str) -> PathBuf {
        let path = transcript_path(store, conv_id);
        fs::create_dir_all(path.parent().expect("parent")).expect("create transcript dir");
        fs::write(&path, content).expect("write transcript");
        path
    }

    fn write_annotation(store: &AgyPaths, conv_id: &str, content: &[u8]) -> PathBuf {
        let path = store.annotations_dir().join(format!("{conv_id}.pbtxt"));
        fs::create_dir_all(path.parent().expect("parent")).expect("create annotations dir");
        fs::write(&path, content).expect("write annotation");
        path
    }

    fn write_message(store: &AgyPaths, conv_id: &str, name: &str, content: &str) -> PathBuf {
        let path = store
            .brain_dir()
            .join(conv_id)
            .join(".system_generated")
            .join("messages")
            .join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("create messages dir");
        fs::write(&path, content).expect("write message");
        path
    }

    fn empty_hints<'a>(
        holder_cwds: &'a BTreeMap<PathBuf, String>,
        recorded_cwds: &'a BTreeMap<String, String>,
        statusline_cwds: &'a BTreeMap<String, String>,
        open_files: &'a BTreeSet<PathBuf>,
    ) -> AgyCwdHints<'a> {
        AgyCwdHints {
            holder_cwds,
            recorded_cwds,
            statusline_cwds,
            open_files,
        }
    }

    fn user_line(step: u64, created_at: &str) -> String {
        serde_json::json!({
            "step_index": step,
            "created_at": created_at,
            "type": "USER_INPUT",
            "status": "DONE",
            "content": "secret prompt text that must never be stored"
        })
        .to_string()
    }

    fn planner_line(
        step: u64,
        created_at: &str,
        status: &str,
        model: &str,
        tokens: (u64, u64, u64),
        tool_calls: serde_json::Value,
    ) -> String {
        let (input, output, cache_read) = tokens;
        serde_json::json!({
            "step_index": step,
            "created_at": created_at,
            "type": "PLANNER_RESPONSE",
            "status": status,
            "model": model,
            "input_tokens": input,
            "output_tokens": output,
            "cache_read_tokens": cache_read,
            "tool_calls": tool_calls,
            "content": "secret assistant response text",
            "thinking": "secret chain of thought text"
        })
        .to_string()
    }

    struct FakeProc {
        entries: BTreeMap<u32, (Option<PathBuf>, Vec<PathBuf>)>,
    }

    impl ProcSource for FakeProc {
        fn pids(&self) -> io::Result<Vec<u32>> {
            Ok(self.entries.keys().copied().collect())
        }

        fn open_files(&self, pid: u32) -> io::Result<Vec<PathBuf>> {
            Ok(self
                .entries
                .get(&pid)
                .map(|(_, files)| files.clone())
                .unwrap_or_default())
        }

        fn parent(&self, _pid: u32) -> Option<u32> {
            None
        }

        fn cwd(&self, pid: u32) -> Option<PathBuf> {
            self.entries.get(&pid).and_then(|(cwd, _)| cwd.clone())
        }
    }

    #[test]
    fn planner_responses_accumulate_per_step_tokens_without_subtracting_cache_reads() {
        let (_tmp, store) = make_store();
        let now = at("2026-11-14T12:00:00Z");
        let since = at("2026-11-14T00:00:00Z");

        // Step 1 is 90 minutes before `now` (outside last_hour), step 2 is exactly
        // 60 minutes before `now` (excluded because `created_at > now - 60 min`),
        // steps 3 and 4 are within the last hour. Step 3 has cache_read_tokens
        // larger than input_tokens to verify cache reads are never subtracted.
        let lines = [
            user_line(0, "2026-11-14T10:29:00Z"),
            planner_line(
                1,
                "2026-11-14T10:30:00Z",
                "DONE",
                "gemini-3-pro",
                (1_200, 300, 4_500),
                serde_json::json!([]),
            ),
            planner_line(
                2,
                "2026-11-14T11:00:00Z",
                "DONE",
                "gemini-3-pro",
                (500, 100, 2_000),
                serde_json::json!([]),
            ),
            planner_line(
                3,
                "2026-11-14T11:15:00Z",
                "DONE",
                "gemini-4-neon-high",
                (800, 250, 9_000),
                serde_json::json!([{"name": "read_file"}]),
            ),
            planner_line(
                4,
                "2026-11-14T11:55:00Z",
                "DONE",
                "claude-sonnet-4-6",
                (1_000, 450, 3_500),
                serde_json::json!([]),
            ),
            // Missing model & missing token integer should warn naming file and step
            serde_json::json!({
                "step_index": 5,
                "created_at": "2026-11-14T11:56:00Z",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "input_tokens": 100
            })
            .to_string(),
        ];
        let file = write_transcript(&store, CONV_A, &format!("{}\n", lines.join("\n")));

        let (holder, recorded, statusline, open) = (
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeSet::new(),
        );
        let hints = empty_hints(&holder, &recorded, &statusline, &open);
        let read = sessions(std::slice::from_ref(&store), since, now, &hints);

        assert_eq!(read.sessions.len(), 1);
        let session = &read.sessions[0];
        assert_eq!(session.id, CONV_A);
        assert_eq!(session.started, at("2026-11-14T10:29:00Z"));
        assert_eq!(session.last, at("2026-11-14T11:56:00Z"));
        assert_eq!(session.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(
            session.tokens,
            Tokens {
                input: 1_200 + 500 + 800 + 1_000,
                out: 300 + 100 + 250 + 450,
                cw: 0,
                cr: 4_500 + 2_000 + 9_000 + 3_500,
            }
        );
        assert_eq!(session.steps.len(), 4);
        assert_eq!(
            session.steps[2],
            (
                at("2026-11-14T11:15:00Z"),
                "gemini-4-neon-high".to_string(),
                Tokens {
                    input: 800,
                    out: 250,
                    cw: 0,
                    cr: 9_000,
                }
            )
        );
        assert_eq!(
            session.last_hour,
            Some(Tokens {
                input: 800 + 1_000,
                out: 250 + 450,
                cw: 0,
                cr: 9_000 + 3_500,
            })
        );
        assert_eq!(
            session.recorded_file,
            PathBuf::from(format!("{CONV_A}/.system_generated/logs/transcript.jsonl"))
        );
        assert_eq!(session.transcript_file, file);

        assert_eq!(read.warnings.len(), 1, "{:?}", read.warnings);
        assert!(
            read.warnings[0].contains(&file.display().to_string())
                && read.warnings[0].contains("step 5"),
            "warning must name file and step: {}",
            read.warnings[0]
        );
    }

    #[test]
    fn turn_state_tracks_busy_tool_calls_waiting_question_and_idle_completion() {
        let (_tmp, store) = make_store();
        let now = at("2026-11-14T12:00:00Z");
        let since = at("2026-11-14T00:00:00Z");

        // CONV_A: ends on USER_INPUT -> Busy
        write_transcript(
            &store,
            CONV_A,
            &format!("{}\n", user_line(0, "2026-11-14T11:50:00Z")),
        );

        // CONV_B: ends on PLANNER_RESPONSE with regular tool_calls -> Busy
        write_transcript(
            &store,
            CONV_B,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:51:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (500, 120, 200),
                    serde_json::json!([{"name": "run_command"}]),
                )
            ),
        );

        // CONV_C: ends on PLANNER_RESPONSE with ask_question -> Waiting
        write_transcript(
            &store,
            CONV_C,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:52:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (500, 120, 200),
                    serde_json::json!([{"name": "read_file"}, {"name": "ask_question"}]),
                )
            ),
        );

        // CONV_D: ends on PLANNER_RESPONSE with empty tool_calls and DONE -> Idle
        write_transcript(
            &store,
            CONV_D,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:53:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (500, 120, 200),
                    serde_json::json!([]),
                )
            ),
        );

        // CONV_E: ends on PLANNER_RESPONSE with null tool_calls and status RUNNING -> Busy
        write_transcript(
            &store,
            CONV_E,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:54:00Z",
                    "RUNNING",
                    "gemini-4-neon-high",
                    (500, 120, 200),
                    serde_json::Value::Null,
                )
            ),
        );

        // CONV_F: ends on GENERIC after Idle PLANNER_RESPONSE -> Busy
        write_transcript(
            &store,
            CONV_F,
            &format!(
                "{}\n{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:55:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (500, 120, 200),
                    serde_json::json!([]),
                ),
                serde_json::json!({
                    "step_index": 2,
                    "created_at": "2026-11-14T11:56:00Z",
                    "type": "GENERIC",
                    "status": "DONE"
                })
            ),
        );

        let (holder, recorded, statusline, open) = (
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeSet::new(),
        );
        let hints = empty_hints(&holder, &recorded, &statusline, &open);
        let read = sessions(&[store], since, now, &hints);
        assert!(read.warnings.is_empty(), "{:?}", read.warnings);

        let by_id: BTreeMap<&str, AgyTurnState> = read
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s.turn))
            .collect();
        assert_eq!(by_id.get(CONV_A), Some(&AgyTurnState::Busy));
        assert_eq!(by_id.get(CONV_B), Some(&AgyTurnState::Busy));
        assert_eq!(by_id.get(CONV_C), Some(&AgyTurnState::Waiting));
        assert_eq!(by_id.get(CONV_D), Some(&AgyTurnState::Idle));
        assert_eq!(by_id.get(CONV_E), Some(&AgyTurnState::Busy));
        assert_eq!(by_id.get(CONV_F), Some(&AgyTurnState::Busy));
    }

    #[test]
    fn annotations_pbtxt_gives_the_session_title_including_escaped_utf8() {
        let (_tmp, store) = make_store();
        let now = at("2026-11-14T12:00:00Z");
        let since = at("2026-11-14T00:00:00Z");

        let line = format!(
            "{}\n",
            planner_line(
                1,
                "2026-11-14T11:50:00Z",
                "DONE",
                "gemini-4-neon-high",
                (400, 100, 50),
                serde_json::json!([]),
            )
        );
        write_transcript(&store, CONV_A, &line);
        write_transcript(&store, CONV_B, &line);
        write_transcript(&store, CONV_C, &line);

        // CONV_A: escaped octal UTF-8 ("Café — \"atlas\" \\ notes\tline1\nline2"),
        // plus a nested block with a `title:` field that must not override the top-level title.
        let pbtxt_a = br#"# comment: title: "ignored"
title: "Caf\303\251 \342\200\224 \"atlas\" \\ notes\tline1\nline2"
nested_meta {
  title: "nested must be ignored"
}
"#;
        write_annotation(&store, CONV_A, pbtxt_a);

        // CONV_B: whitespace-only title normalizes to None via transcripts::session_title
        write_annotation(&store, CONV_B, b"title: \"   \\t\\n  \"\n");

        // CONV_C: no annotation file -> None, no warning

        let (holder, recorded, statusline, open) = (
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeSet::new(),
        );
        let hints = empty_hints(&holder, &recorded, &statusline, &open);
        let read = sessions(&[store], since, now, &hints);
        assert!(read.warnings.is_empty(), "{:?}", read.warnings);

        let by_id: BTreeMap<&str, Option<&str>> = read
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s.title.as_deref()))
            .collect();
        assert_eq!(
            by_id.get(CONV_A),
            Some(&Some("Café — \"atlas\" \\ notes\tline1\nline2"))
        );
        assert_eq!(by_id.get(CONV_B), Some(&None));
        assert_eq!(by_id.get(CONV_C), Some(&None));
    }

    #[test]
    fn subagent_conversations_link_to_their_parent_and_inherit_its_cwd() {
        let (_tmp, store) = make_store();
        let now = at("2026-11-14T12:00:00Z");
        let since = at("2026-11-14T00:00:00Z");

        // CONV_A (root), CONV_B (child via invoke_subagent), CONV_C (grandchild via invoke_subagent),
        // CONV_D (child via sender==child && recipient==parent without invoke_subagent),
        // CONV_E (child via rootConversationId only).
        write_transcript(
            &store,
            CONV_A,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:00:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (1000, 200, 500),
                    serde_json::json!([{"name": "invoke_subagent"}]),
                )
            ),
        );
        write_transcript(
            &store,
            CONV_B,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:01:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (600, 150, 200),
                    serde_json::json!([]),
                )
            ),
        );
        write_transcript(
            &store,
            CONV_C,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:02:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (300, 80, 100),
                    serde_json::json!([]),
                )
            ),
        );
        write_transcript(
            &store,
            CONV_D,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:03:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (400, 90, 100),
                    serde_json::json!([]),
                )
            ),
        );
        write_transcript(
            &store,
            CONV_E,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:04:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (250, 50, 50),
                    serde_json::json!([]),
                )
            ),
        );

        // Message in CONV_B spawned by CONV_A via invoke_subagent
        write_message(
            &store,
            CONV_B,
            "001.json",
            &serde_json::json!({
                "sender": CONV_A,
                "recipient": CONV_B,
                "content": "secret subagent task prompt that must never be stored",
                "sourceMetadata": {
                    "conversationId": CONV_A,
                    "rootConversationId": CONV_A,
                    "role": "Codebase Researcher",
                    "tool": {
                        "conversationId": CONV_A,
                        "toolCall": {
                            "name": "invoke_subagent"
                        }
                    }
                }
            })
            .to_string(),
        );
        // Follow-up message from parent CONV_A to child CONV_B must not reverse or cycle the link
        write_message(
            &store,
            CONV_B,
            "002.json",
            &serde_json::json!({
                "sender": CONV_A,
                "recipient": CONV_B,
                "content": "secret follow-up"
            })
            .to_string(),
        );

        // Message in CONV_C linked to CONV_B (with rootConversationId CONV_A)
        write_message(
            &store,
            CONV_C,
            "001.json",
            &serde_json::json!({
                "sender": CONV_B,
                "recipient": CONV_C,
                "content": "secret nested prompt",
                "sourceMetadata": {
                    "conversationId": CONV_B,
                    "rootConversationId": CONV_A,
                    "tool": {
                        "conversationId": CONV_B,
                        "toolCall": {
                            "name": "invoke_subagent"
                        }
                    }
                }
            })
            .to_string(),
        );

        // Reply message in CONV_A from CONV_D (sender == child && recipient == parent)
        write_message(
            &store,
            CONV_A,
            "003.json",
            &serde_json::json!({
                "sender": CONV_D,
                "recipient": CONV_A,
                "content": "secret subagent reply"
            })
            .to_string(),
        );

        // Message in CONV_E carrying only rootConversationId
        write_message(
            &store,
            CONV_E,
            "001.json",
            &serde_json::json!({
                "content": "secret root-linked prompt",
                "sourceMetadata": {
                    "rootConversationId": CONV_A
                }
            })
            .to_string(),
        );

        let mut statusline_cwds = BTreeMap::new();
        statusline_cwds.insert(CONV_A.to_string(), "/home/sam/projects/atlas".to_string());
        let (holder, recorded, open) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        let hints = empty_hints(&holder, &recorded, &statusline_cwds, &open);

        let read = sessions(&[store], since, now, &hints);
        assert!(read.warnings.is_empty(), "{:?}", read.warnings);

        let by_id: BTreeMap<&str, &AgySession> =
            read.sessions.iter().map(|s| (s.id.as_str(), s)).collect();
        assert_eq!(by_id[CONV_A].parent, None);
        assert_eq!(
            by_id[CONV_A].cwd.as_deref(),
            Some("/home/sam/projects/atlas")
        );

        assert_eq!(by_id[CONV_B].parent.as_deref(), Some(CONV_A));
        assert_eq!(
            by_id[CONV_B].cwd.as_deref(),
            Some("/home/sam/projects/atlas")
        );
        assert_eq!(
            by_id[CONV_B].agent_kind.as_deref(),
            Some("Codebase Researcher")
        );

        assert_eq!(by_id[CONV_C].parent.as_deref(), Some(CONV_B));
        assert_eq!(
            by_id[CONV_C].cwd.as_deref(),
            Some("/home/sam/projects/atlas")
        );

        assert_eq!(by_id[CONV_D].parent.as_deref(), Some(CONV_A));
        assert_eq!(
            by_id[CONV_D].cwd.as_deref(),
            Some("/home/sam/projects/atlas")
        );
        assert_eq!(by_id[CONV_D].agent_kind, None);

        assert_eq!(by_id[CONV_E].parent.as_deref(), Some(CONV_A));
        assert_eq!(
            by_id[CONV_E].cwd.as_deref(),
            Some("/home/sam/projects/atlas")
        );
    }

    #[test]
    fn open_conversation_db_keeps_an_older_agy_session_read_and_resolves_its_cwd() {
        let (_tmp, store) = make_store();
        let now = at("2026-11-14T12:00:00Z");
        let since = at("2026-11-14T10:00:00Z");

        let old_line = format!(
            "{}\n",
            planner_line(
                1,
                "2026-11-13T08:00:00Z",
                "DONE",
                "gemini-4-neon-high",
                (900, 300, 100),
                serde_json::json!([]),
            )
        );
        let file_a = write_transcript(&store, CONV_A, &old_line);
        let file_b = write_transcript(&store, CONV_B, &old_line);

        // Backdate both transcripts before `since`
        let old_mtime = FileTime::from_unix_time(at("2026-11-13T08:00:00Z").timestamp(), 0);
        filetime::set_file_mtime(&file_a, old_mtime).expect("set old mtime A");
        filetime::set_file_mtime(&file_b, old_mtime).expect("set old mtime B");

        // Create CONV_A's sqlite db file held open by a live process
        let db_a = store.conversations_dir().join(format!("{CONV_A}.db"));
        fs::create_dir_all(db_a.parent().expect("conversations dir")).expect("create dir");
        fs::write(&db_a, b"sqlite").expect("write db");

        let procs = FakeProc {
            entries: BTreeMap::from([(
                4242,
                (
                    Some(PathBuf::from("/home/sam/projects/ledger")),
                    vec![db_a.clone()],
                ),
            )]),
        };
        let holder_cwds = holder_cwds_from_procs(&procs);
        assert_eq!(
            holder_cwds.get(&db_a).map(String::as_str),
            Some("/home/sam/projects/ledger")
        );

        let mut open_files = BTreeSet::new();
        open_files.insert(db_a);
        let mut statusline_cwds = BTreeMap::new();
        statusline_cwds.insert(CONV_A.to_string(), "/home/sam/projects/notes".to_string());
        let mut recorded_cwds = BTreeMap::new();
        recorded_cwds.insert(CONV_A.to_string(), "/home/sam/projects/acme-kb".to_string());

        let hints = AgyCwdHints {
            holder_cwds: &holder_cwds,
            recorded_cwds: &recorded_cwds,
            statusline_cwds: &statusline_cwds,
            open_files: &open_files,
        };
        let read = sessions(&[store], since, now, &hints);
        assert!(read.warnings.is_empty(), "{:?}", read.warnings);

        // CONV_A is kept because its .db is open, while older CONV_B is skipped.
        assert_eq!(read.sessions.len(), 1);
        let session = &read.sessions[0];
        assert_eq!(session.id, CONV_A);
        assert!(session.holds_open);
        // Priority: holder_cwds wins over statusline_cwds and recorded_cwds
        assert_eq!(session.cwd.as_deref(), Some("/home/sam/projects/ledger"));
    }

    #[test]
    fn torn_last_line_is_ignored_and_broken_line_warns_without_dropping_session() {
        let (_tmp, store) = make_store();
        let now = at("2026-11-14T12:00:00Z");
        let since = at("2026-11-14T00:00:00Z");

        let body = format!(
            "{}\n\
             {{\"step_index\": 1, \"broken_json\": \"TOP_SECRET_PROMPT_LEAK\"\n\
             {}\n\
             {{\"step_index\": 3, \"created_at\": \"2026-11-14T11:59:00Z\", \"type\": \"USER_INPUT\", \"content\": \"partial torn line without newline",
            user_line(0, "2026-11-14T11:40:00Z"),
            planner_line(
                2,
                "2026-11-14T11:45:00Z",
                "DONE",
                "gemini-4-neon-high",
                (700, 210, 330),
                serde_json::json!([]),
            ),
        );
        let file = write_transcript(&store, CONV_A, &body);

        let (holder, recorded, statusline, open) = (
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeSet::new(),
        );
        let hints = empty_hints(&holder, &recorded, &statusline, &open);
        let read = sessions(&[store], since, now, &hints);

        assert_eq!(read.sessions.len(), 1, "session must not be dropped");
        let session = &read.sessions[0];
        assert_eq!(session.id, CONV_A);
        assert_eq!(session.turn, AgyTurnState::Idle);
        assert_eq!(
            session.tokens,
            Tokens {
                input: 700,
                out: 210,
                cw: 0,
                cr: 330,
            }
        );
        assert_eq!(session.steps.len(), 1);

        // Exactly one warning (for broken line 2; none for the torn trailing line)
        assert_eq!(read.warnings.len(), 1, "{:?}", read.warnings);
        let expected_prefix = format!("{}:2:", Path::new(&file).display());
        assert!(
            read.warnings[0].starts_with(&expected_prefix),
            "expected warning starting with {expected_prefix}, got {}",
            read.warnings[0]
        );
        assert!(
            !read.warnings[0].contains("TOP_SECRET_PROMPT_LEAK"),
            "warning must never echo file content: {}",
            read.warnings[0]
        );
    }

    #[test]
    fn duplicate_stores_keep_newer_last_and_break_parent_cycles() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store_a = AgyPaths::at(&tmp.path().join("store-a"));
        let store_b = AgyPaths::at(&tmp.path().join("store-b"));
        let now = at("2026-11-14T12:00:00Z");
        let since = at("2026-11-14T00:00:00Z");

        // Older copy of CONV_A in store_a, newer copy in store_b
        write_transcript(
            &store_a,
            CONV_A,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:00:00Z",
                    "DONE",
                    "gemini-3-pro",
                    (100, 50, 0),
                    serde_json::json!([]),
                )
            ),
        );
        write_transcript(
            &store_b,
            CONV_A,
            &format!(
                "{}\n{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:00:00Z",
                    "DONE",
                    "gemini-3-pro",
                    (100, 50, 0),
                    serde_json::json!([]),
                ),
                planner_line(
                    2,
                    "2026-11-14T11:10:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (200, 70, 30),
                    serde_json::json!([]),
                )
            ),
        );

        // Bidirectional messages creating a potential cycle between CONV_A (11:00) and CONV_B (11:05)
        write_transcript(
            &store_b,
            CONV_B,
            &format!(
                "{}\n",
                planner_line(
                    1,
                    "2026-11-14T11:05:00Z",
                    "DONE",
                    "gemini-4-neon-high",
                    (300, 90, 10),
                    serde_json::json!([]),
                )
            ),
        );
        write_message(
            &store_b,
            CONV_A,
            "001.json",
            &serde_json::json!({"sender": CONV_B, "recipient": CONV_A}).to_string(),
        );
        write_message(
            &store_b,
            CONV_B,
            "001.json",
            &serde_json::json!({"sender": CONV_A, "recipient": CONV_B}).to_string(),
        );

        // Oversized annotation (> 64 KiB) emits a warning and leaves title None
        let oversized = format!("title: \"{}\"\n", "a".repeat(MAX_ANNOTATION_BYTES + 16));
        write_annotation(&store_b, CONV_B, oversized.as_bytes());

        let (holder, mut recorded, statusline, open) = (
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeSet::new(),
        );
        recorded.insert(CONV_A.to_string(), "/home/sam/projects/acme-kb".to_string());
        let hints = empty_hints(&holder, &recorded, &statusline, &open);

        let read = sessions(&[store_a, store_b], since, now, &hints);
        assert_eq!(read.sessions.len(), 2);
        let by_id: BTreeMap<&str, &AgySession> =
            read.sessions.iter().map(|s| (s.id.as_str(), s)).collect();

        // Newer copy of CONV_A won
        assert_eq!(by_id[CONV_A].last, at("2026-11-14T11:10:00Z"));
        assert_eq!(by_id[CONV_A].model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(by_id[CONV_A].steps.len(), 2);
        assert_eq!(by_id[CONV_A].parent, None);
        assert_eq!(
            by_id[CONV_A].cwd.as_deref(),
            Some("/home/sam/projects/acme-kb")
        );

        // Older CONV_A is parent of newer CONV_B (no cycle), CONV_B inherits recorded cwd
        assert_eq!(by_id[CONV_B].parent.as_deref(), Some(CONV_A));
        assert_eq!(
            by_id[CONV_B].cwd.as_deref(),
            Some("/home/sam/projects/acme-kb")
        );
        assert_eq!(by_id[CONV_B].title, None);
        assert_eq!(read.warnings.len(), 1, "{:?}", read.warnings);
        assert!(read.warnings[0].contains("exceeds"));
    }

    #[test]
    fn subagent_link_edge_cases_do_not_invert_or_mislink_middle_conversations() {
        let (_tmp, store) = make_store();
        let now = at("2026-11-14T12:00:00Z");
        let since = at("2026-11-14T00:00:00Z");

        for (id, ts) in [
            (CONV_A, "2026-11-14T11:00:00Z"),
            (CONV_B, "2026-11-14T11:01:00Z"),
            (CONV_C, "2026-11-14T11:02:00Z"),
            (CONV_D, "2026-11-14T11:03:00Z"),
            (CONV_E, "2026-11-14T11:04:00Z"),
        ] {
            write_transcript(
                &store,
                id,
                &format!(
                    "{}\n",
                    planner_line(
                        1,
                        ts,
                        "DONE",
                        "gemini-4-neon-high",
                        (200, 50, 20),
                        serde_json::json!([]),
                    )
                ),
            );
        }

        // 1. Reply from grandchild CONV_C inside middle subagent CONV_B's messages/
        // carrying conversationId: CONV_C and rootConversationId: CONV_A (no invoke_subagent
        // in CONV_B): must link CONV_B -> CONV_A (root), never CONV_B -> CONV_C.
        write_message(
            &store,
            CONV_B,
            "001.json",
            &serde_json::json!({
                "sender": CONV_C,
                "recipient": CONV_B,
                "sourceMetadata": {
                    "conversationId": CONV_C,
                    "rootConversationId": CONV_A
                }
            })
            .to_string(),
        );
        // 2. invoke_subagent in CONV_D with tool.conversationId absent and
        // sourceMetadata.conversationId == CONV_D (self): must link CONV_D -> CONV_A,
        // never inverting CONV_A -> CONV_D.
        write_message(
            &store,
            CONV_D,
            "001.json",
            &serde_json::json!({
                "sender": CONV_A,
                "recipient": CONV_D,
                "sourceMetadata": {
                    "conversationId": CONV_D,
                    "tool": {
                        "toolCall": {
                            "name": "invoke_subagent"
                        }
                    }
                }
            })
            .to_string(),
        );
        // 3. invoke_subagent in CONV_E where recipient is a non-ID label ("subagent")
        // while tool.conversationId is CONV_A: must fall back to CONV_E -> CONV_A.
        write_message(
            &store,
            CONV_E,
            "001.json",
            &serde_json::json!({
                "sender": CONV_A,
                "recipient": "subagent",
                "sourceMetadata": {
                    "tool": {
                        "conversationId": CONV_A,
                        "toolCall": {
                            "name": "invoke_subagent"
                        }
                    }
                }
            })
            .to_string(),
        );
        // 4. Generic chat message with sender "user" and role "user" must not set parent or agent_kind.
        write_message(
            &store,
            CONV_A,
            "001.json",
            &serde_json::json!({
                "sender": "user",
                "recipient": CONV_A,
                "sourceMetadata": {
                    "role": "user"
                }
            })
            .to_string(),
        );
        // 5. Single-quoted title in .pbtxt is also decoded.
        write_annotation(&store, CONV_A, b"title: 'Single \\'quoted\\' title'\n");

        let (holder, recorded, statusline, open) = (
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeSet::new(),
        );
        let hints = empty_hints(&holder, &recorded, &statusline, &open);
        let read = sessions(&[store], since, now, &hints);
        assert!(read.warnings.is_empty(), "{:?}", read.warnings);

        let by_id: BTreeMap<&str, &AgySession> =
            read.sessions.iter().map(|s| (s.id.as_str(), s)).collect();
        assert_eq!(by_id[CONV_A].parent, None);
        assert_eq!(by_id[CONV_A].agent_kind, None);
        assert_eq!(
            by_id[CONV_A].title.as_deref(),
            Some("Single 'quoted' title")
        );
        assert_eq!(by_id[CONV_B].parent.as_deref(), Some(CONV_A));
        assert_eq!(by_id[CONV_C].parent.as_deref(), Some(CONV_B));
        assert_eq!(by_id[CONV_D].parent.as_deref(), Some(CONV_A));
        assert_eq!(by_id[CONV_E].parent.as_deref(), Some(CONV_A));
    }
}
