//! Paths the app's tests share. A test that uses the made-up home folder builds
//! it, and every path below it, here, so the same test spells its paths and its
//! expected `~` text the way the platform does.

use std::path::{Path, PathBuf};

/// The made-up home folder: `/home/sam` on Unix, `C:\Users\sam` on Windows.
const HOME: &str = if cfg!(windows) {
    r"C:\Users\sam"
} else {
    "/home/sam"
};

/// The made-up home folder the tests use.
pub(crate) fn home() -> &'static Path {
    Path::new(HOME)
}

/// `rest`, written with `/`, below `base`, joined by the platform's own rules.
pub(crate) fn under(base: &Path, rest: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    for part in rest.split('/').filter(|part| !part.is_empty()) {
        path.push(part);
    }
    path
}

/// `rest`, written with `/`, below [`home`].
pub(crate) fn at_home(rest: &str) -> PathBuf {
    under(home(), rest)
}

/// `rest`, written with `/`, as the `~` text the panel and status line show:
/// `~/projects/atlas` on Unix, `~\projects\atlas` on Windows.
pub(crate) fn tilde(rest: &str) -> String {
    if rest.is_empty() {
        "~".to_string()
    } else {
        format!(
            "~{}{}",
            std::path::MAIN_SEPARATOR,
            rest.replace('/', std::path::MAIN_SEPARATOR_STR)
        )
    }
}

/// `payload` (a JSON object) with a `transcript_path` naming a transcript file
/// written under `dir` whose last answer is at `answered`: a status line payload
/// whose numbers [`crate::statusline::dated_feed`] can date. A prompt follows
/// the answer and the file's own time is a day later, as Claude Code leaves an
/// idle session's transcript, so only the answer's time can date the numbers.
/// `dir` is the test's own temporary folder.
pub(crate) fn with_transcript(
    payload: &str,
    dir: &Path,
    answered: chrono::DateTime<chrono::Utc>,
) -> Vec<u8> {
    const SESSION: &str = "7c1e4b2a-9d3f-4e6a-b8c5-2f0a1d7e9b34";
    let at = answered.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let later = (answered + chrono::Duration::minutes(5))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let answer = serde_json::json!({
        "type": "assistant", "uuid": "0b6f4c1a-2d3e-4f50-8a9b-0c1d2e3f4a5b",
        "parentUuid": "91c2a7b3-4c5d-4e6f-8a90-1b2c3d4e5f60", "sessionId": SESSION,
        "timestamp": at, "cwd": "/home/sam/projects/atlas", "version": "2.1.322",
        "message": {"id": "msg_01XFDUDYJgAACzvnptvVoYEL", "type": "message", "role": "assistant",
            "model": "claude-opus-5-5", "content": [{"type": "text", "text": "Done."}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 4, "output_tokens": 453, "cache_creation_input_tokens": 1255,
                "cache_read_input_tokens": 362166}}
    });
    let prompt = serde_json::json!({
        "type": "user", "uuid": "5e1d2c3b-4a59-4687-9a0b-1c2d3e4f5a6b", "sessionId": SESSION,
        "timestamp": later, "cwd": "/home/sam/projects/atlas",
        "message": {"role": "user", "content": "and the tests?"}
    });
    let transcript = dir.join(format!("{SESSION}.jsonl"));
    std::fs::write(&transcript, format!("{answer}\n{prompt}\n")).expect("the transcript");
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .and_then(|file| file.set_modified((answered + chrono::Duration::days(1)).into()))
        .expect("the transcript's time");
    let mut value: serde_json::Value = serde_json::from_str(payload).expect("a JSON payload");
    value["transcript_path"] = serde_json::Value::String(transcript.display().to_string());
    value.to_string().into_bytes()
}
