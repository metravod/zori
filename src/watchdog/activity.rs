//! Evidence local to one running attempt. Coddy saves tool turns even while
//! its print-mode stdout is quiet. Its small session header timestamps actual
//! transcript writes separately from lock, UI and stats updates. The same
//! store feeds [`Activity::poll`]: the node card's live line for a harness
//! whose pipes stay silent until the final answer.

use crate::state::SessionRef;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, ReadBuf};

mod devin;
pub(crate) use devin::{DevinLive, LOG_ENV as DEVIN_LOG_ENV};

pub(crate) const EXTENSION: Duration = Duration::from_secs(600);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Transcript {
    message_count: usize,
    messages_mod_time: u64, // Unix nanoseconds, from Coddy's session.json
}

fn transcript(path: &Path) -> Option<Transcript> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

#[derive(Default, Clone)]
pub(crate) struct OutputActivity(Arc<Mutex<Option<Instant>>>);

// Observe bytes before the line reader buffers them. An agent can be
// streaming a single paragraph when the deadline arrives.
pub(crate) struct ObservedOutput<R>(pub R, pub Option<OutputActivity>);

impl<R: AsyncRead + Unpin> AsyncRead for ObservedOutput<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if let Some(activity) = &self.1 {
            if buf.filled()[before..]
                .iter()
                .any(|b| !b.is_ascii_whitespace())
            {
                *activity.0.lock().unwrap() = Some(Instant::now());
            }
        }
        result
    }
}

/// A live view of a Coddy print-mode session, taken from its store while
/// the pipes are quiet: the card's activity line plus growing counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionLive {
    /// Newest tool call ("edit web/panels.js") or last assistant text line.
    pub line: String,
    /// `messageCount` from Coddy's session.json.
    pub messages: usize,
    /// `messages.json` size — grows while the agent works, drives the spark.
    pub bytes: u64,
}

pub(crate) struct Activity {
    pub stdout: OutputActivity,
    devin: Option<devin::DevinActivity>,
    header: Option<PathBuf>,
    previous_write: u64,
    // A resumed session can gain one user message just by starting.
    initial_messages: usize,
    // The last messageCount the live poll has seen. Starts from the
    // pre-spawn snapshot so only real progress reports.
    live_count: usize,
    // Whether `take_recent` may buy deadline extensions. Live polling is a
    // display concern and runs for Coddy regardless; extension is policy
    // (`watchdog.extend_on_progress`) and stays opt-in.
    extend: bool,
}

impl Activity {
    pub fn new(session: Option<&SessionRef>) -> Self {
        let header = match session {
            Some(SessionRef::Coddy {
                sessions_dir,
                session_id,
            }) => Some(sessions_dir.join(session_id).join("session.json")),
            _ => None,
        };
        let initial = header.as_deref().and_then(transcript);
        Self {
            stdout: OutputActivity::default(),
            devin: None,
            previous_write: initial.as_ref().map_or(0, |t| t.messages_mod_time),
            initial_messages: initial.as_ref().map_or(0, |t| t.message_count),
            live_count: initial.as_ref().map_or(0, |t| t.message_count),
            header,
            extend: true,
        }
    }

    pub fn capture_devin(&mut self, attempt_dir: &Path, env: &mut Vec<(String, String)>) -> bool {
        self.devin = devin::DevinActivity::capture(attempt_dir, env);
        self.devin.is_some()
    }

    pub fn poll_devin(&mut self) -> Option<DevinLive> {
        self.devin.as_mut()?.poll()
    }

    /// Opt out of deadline extensions while keeping live polling. The call
    /// site decides from `watchdog.extend_on_progress`.
    pub fn extend(mut self, enabled: bool) -> Self {
        self.extend = enabled;
        self
    }

    // Consume both signals so the same evidence cannot buy a second extension.
    pub fn take_recent(&mut self, now: Instant, wall: SystemTime) -> Option<&'static str> {
        if !self.extend {
            return None;
        }
        let output = self.stdout.0.lock().unwrap().take();
        let session = self
            .header
            .as_deref()
            .and_then(transcript)
            .is_some_and(|t| {
                let changed = t.messages_mod_time > self.previous_write;
                self.previous_write = self.previous_write.max(t.messages_mod_time);
                let only_prompt = t.message_count <= 1
                    || t.message_count == self.initial_messages.saturating_add(1);
                let written = UNIX_EPOCH + Duration::from_nanos(t.messages_mod_time);
                changed
                    && !only_prompt
                    && wall
                        .duration_since(written)
                        .is_ok_and(|age| age <= EXTENSION)
            });
        if session {
            Some("Coddy session advanced")
        } else if output.is_some_and(|t| now.saturating_duration_since(t) <= EXTENSION) {
            Some("agent produced output")
        } else {
            None
        }
    }

    /// The card's live view of a Coddy session. Cheap between events (one
    /// ~700 B header read); returns `Some` only when the transcript
    /// advanced, so the caller keeps the last view between polls.
    pub fn poll(&mut self) -> Option<SessionLive> {
        let header = self.header.as_deref()?;
        let current = transcript(header)?;
        if current.message_count == self.live_count {
            return None;
        }
        self.live_count = current.message_count;
        let folder = header.parent()?;
        let bytes = std::fs::metadata(folder.join("messages.json")).map_or(0, |m| m.len());
        // A tool call is the most informative line while the agent works;
        // its transcript text is the fallback before the first call.
        let line = newest_tool_call_line(folder)
            .or_else(|| last_assistant_line(&folder.join("messages.json")))
            .unwrap_or_else(|| "thinking…".to_owned());
        Some(SessionLive {
            line,
            messages: current.message_count,
            bytes,
        })
    }
}

/// `"<tool> <target>"` from the newest `tool_calls/tc_*` directory: its
/// mtime marks the last write, `meta.json` carries the tool name and
/// `args.json` the target (path, command, query…).
/// On an mtime tie — the normal case on Linux, where coarse kernel clock
/// ticks give two fast tool calls the same timestamp — the lexicographically
/// larger name wins: `tc_*` names grow with the session, so the later call
/// sorts last. (The Linux release build caught the old `>`-only pick
/// resolving ties by `read_dir` order.)
fn newest_tool_call_line(folder: &Path) -> Option<String> {
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(folder.join("tool_calls")).ok()? {
        let Ok(entry) = entry else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_dir() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let path = entry.path();
        let newer = match newest.as_ref() {
            None => true,
            Some((t, p)) => modified > *t || (modified == *t && path > *p),
        };
        if newer {
            newest = Some((modified, path));
        }
    }
    let dir = newest?.1;
    #[derive(Deserialize)]
    struct Meta {
        name: String,
    }
    let name = serde_json::from_slice::<Meta>(&std::fs::read(dir.join("meta.json")).ok()?)
        .ok()?
        .name;
    match tool_target(&dir.join("args.json")) {
        Some(target) => Some(format!("{name} {target}")),
        None => Some(name),
    }
}

/// The first useful string argument of a tool call, clipped to one short
/// line for the card. Keys are tried in usefulness order; `oldString` and
/// friends (edit payloads) are deliberately ignored.
fn tool_target(args: &Path) -> Option<String> {
    let raw = std::fs::read(args).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    for key in ["path", "command", "query", "pattern", "url", "description"] {
        let Some(text) = value.get(key).and_then(|v| v.as_str()) else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        return Some(short_line(text, 80));
    }
    None
}

/// First line of the last assistant text message, clipped. Parsed only
/// when no tool call exists yet (before the agent's first action).
fn last_assistant_line(messages: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Message {
        role: String,
        content: Option<String>,
    }
    #[derive(Deserialize)]
    struct Transcript {
        messages: Vec<Message>,
    }
    let transcript: Transcript = serde_json::from_slice(&std::fs::read(messages).ok()?).ok()?;
    let text = transcript
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .and_then(|m| m.content.as_deref())
        .map(str::trim)
        .filter(|t| !t.is_empty())?;
    let first = text.lines().next().unwrap_or("");
    Some(short_line(first, 80))
}

fn short_line(text: &str, limit: usize) -> String {
    // chars, not bytes: a multibyte UTF-8 boundary must not split.
    let mut short: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn partial_output_earns_each_extension_once_and_expires() {
        let mut a = Activity::new(None);
        let wall = SystemTime::now();
        for bytes in [b"first".as_slice(), b" more tokens"] {
            ObservedOutput(bytes, Some(a.stdout.clone()))
                .read_to_end(&mut Vec::new())
                .await
                .unwrap();
            assert_eq!(
                a.take_recent(Instant::now(), wall),
                Some("agent produced output")
            );
            assert_eq!(a.take_recent(Instant::now(), wall), None);
        }
        ObservedOutput(b" \n".as_slice(), Some(a.stdout.clone()))
            .read_to_end(&mut Vec::new())
            .await
            .unwrap();
        assert_eq!(a.take_recent(Instant::now(), wall), None);
        *a.stdout.0.lock().unwrap() = Some(Instant::now());
        assert_eq!(
            a.take_recent(Instant::now() + EXTENSION + Duration::from_secs(1), wall),
            None
        );
    }

    #[test]
    fn resumed_coddy_requires_fresh_progress_after_its_prompt() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("coddy-activity"));
        let session = SessionRef::Coddy {
            sessions_dir: dir.clone(),
            session_id: "sess_test".into(),
        };
        let folder = dir.join("sess_test");
        std::fs::create_dir_all(&folder).unwrap();
        let stamp = |count: usize, secs: u64| {
            let json =
                serde_json::json!({"messageCount": count, "messagesModTime": secs * 1_000_000_000});
            std::fs::write(folder.join("session.json"), json.to_string()).unwrap();
        };
        let now = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(2000);
        stamp(12, 1850);
        let mut a = Activity::new(Some(&session));
        assert_eq!(a.take_recent(now, wall), None); // earlier attempt
        stamp(13, 1890);
        assert_eq!(a.take_recent(now, wall), None); // resume prompt alone
        stamp(15, 1900);
        assert!(a.take_recent(now, wall).is_some());
        assert_eq!(a.take_recent(now, wall + EXTENSION), None);
        stamp(17, 1950);
        assert_eq!(a.take_recent(now, wall + EXTENSION), None); // too old
        stamp(19, 2590);
        assert!(a.take_recent(now, wall + EXTENSION).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn poll_reports_the_newest_tool_call_and_counters() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("coddy-poll"));
        let session = SessionRef::Coddy {
            sessions_dir: dir.clone(),
            session_id: "sess_test".into(),
        };
        let folder = dir.join("sess_test");
        std::fs::create_dir_all(&folder).unwrap();
        let stamp = |count: usize, secs: u64| {
            let json =
                serde_json::json!({"messageCount": count, "messagesModTime": secs * 1_000_000_000});
            std::fs::write(folder.join("session.json"), json.to_string()).unwrap();
        };
        stamp(3, 1850); // pre-spawn snapshot
        let mut a = Activity::new(Some(&session));
        assert_eq!(a.poll(), None, "no progress since the snapshot");

        stamp(5, 1860);
        std::fs::write(folder.join("messages.json"), "0123456789").unwrap();
        let calls = folder.join("tool_calls").join("tc_a");
        std::fs::create_dir_all(&calls).unwrap();
        std::fs::write(
            calls.join("meta.json"),
            r#"{"version":1,"toolCallId":"functions.edit:1","name":"edit","kind":"edit","status":"completed"}"#,
        )
        .unwrap();
        std::fs::write(
            calls.join("args.json"),
            r#"{"path":"web/panels.js","oldString":"a","newString":"b"}"#,
        )
        .unwrap();
        let live = a.poll().expect("advanced session reports");
        assert_eq!(live.line, "edit web/panels.js");
        assert_eq!(live.messages, 5);
        assert_eq!(live.bytes, 10);
        assert_eq!(a.poll(), None, "same count is not new progress");

        // A newer call with a long path is clipped to one short line.
        stamp(6, 1870);
        let calls2 = folder.join("tool_calls").join("tc_b");
        std::fs::create_dir_all(&calls2).unwrap();
        std::fs::write(
            calls2.join("meta.json"),
            r#"{"version":1,"toolCallId":"functions.read:2","name":"read","kind":"read","status":"completed"}"#,
        )
        .unwrap();
        std::fs::write(
            calls2.join("args.json"),
            r#"{"path":"web/a/very/long/path/that/keeps/going/and/going/and/going/on/forever/and/ever/and/ever/panels.js"}"#,
        )
        .unwrap();
        let live = a.poll().expect("second event reports");
        assert!(
            live.line.starts_with("read web/a/very/long/path/"),
            "line: {}",
            live.line
        );
        assert!(live.line.ends_with('…'), "clipped, got: {}", live.line);
        assert_eq!(live.messages, 6);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn poll_falls_back_to_the_last_assistant_text() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("coddy-poll-text"));
        let session = SessionRef::Coddy {
            sessions_dir: dir.clone(),
            session_id: "sess_test".into(),
        };
        let folder = dir.join("sess_test");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("session.json"),
            r#"{"messageCount":0,"messagesModTime":1000000000}"#,
        )
        .unwrap();
        let mut a = Activity::new(Some(&session));
        std::fs::write(
            folder.join("session.json"),
            r#"{"messageCount":2,"messagesModTime":2000000000}"#,
        )
        .unwrap();
        std::fs::write(
            folder.join("messages.json"),
            r#"{"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"Изучаю структуру веб-панели\nи деталей"}]}"#,
        )
        .unwrap();
        let live = a.poll().expect("event without tool calls still reports");
        assert_eq!(live.line, "Изучаю структуру веб-панели");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn extension_off_still_polls_but_never_extends() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("coddy-no-extend"));
        let session = SessionRef::Coddy {
            sessions_dir: dir.clone(),
            session_id: "sess_test".into(),
        };
        let folder = dir.join("sess_test");
        std::fs::create_dir_all(&folder).unwrap();
        let stamp = |count: usize, secs: u64| {
            let json =
                serde_json::json!({"messageCount": count, "messagesModTime": secs * 1_000_000_000});
            std::fs::write(folder.join("session.json"), json.to_string()).unwrap();
        };
        stamp(12, 1850);
        let now = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(2000);
        let mut a = Activity::new(Some(&session)).extend(false);
        stamp(15, 1900);
        assert_eq!(a.take_recent(now, wall), None, "policy off: no extension");
        assert!(a.poll().is_some(), "display still live");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
