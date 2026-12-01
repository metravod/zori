use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub(crate) const LOG_ENV: &str = "CHISEL_PURE_ACP_STDERR";

pub(crate) struct DevinLive {
    pub events: usize,
    pub line: String,
}

pub(super) struct DevinActivity {
    path: PathBuf,
    log: BufReader<File>,
    events: usize,
    last_tool: Option<String>,
}

impl DevinActivity {
    // Devin -p prints the answer at the end. Its local ACP child can mirror
    // its log to a per-attempt file while keeping both answer pipes intact.
    pub(super) fn capture(dir: &Path, env: &mut Vec<(String, String)>) -> Option<Self> {
        if env.iter().any(|(key, _)| key == LOG_ENV) || std::env::var_os(LOG_ENV).is_some() {
            return None;
        }
        let path = crate::artifacts::absolute(&dir.join(".devin-activity.log"));
        let value = path.to_str()?.to_owned();
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let log = BufReader::new(options.open(&path).ok()?);
        env.push((LOG_ENV.to_owned(), value));
        Some(Self {
            path,
            log,
            events: 0,
            last_tool: None,
        })
    }

    pub(super) fn poll(&mut self) -> Option<DevinLive> {
        let before = self.events;
        let mut raw = Vec::new();
        while let Ok(size) = self.log.read_until(b'\n', &mut raw) {
            if size == 0 {
                break;
            }
            if raw.last() != Some(&b'\n') {
                // The logger can be halfway through a line on this tick.
                let _ = self.log.seek(SeekFrom::Current(-(size as i64)));
                break;
            }
            if let Ok(line) = std::str::from_utf8(&raw) {
                if let Some(tool) = tool_name(line) {
                    self.events += 1;
                    self.last_tool = Some(format!("Last tool: {tool}"));
                } else if saved_messages(line) {
                    self.events += 1;
                }
            }
            raw.clear();
        }
        (self.events > before).then(|| DevinLive {
            events: self.events,
            line: self
                .last_tool
                .clone()
                .unwrap_or_else(|| "Devin session active".to_owned()),
        })
    }
}

impl Drop for DevinActivity {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn tool_name(line: &str) -> Option<&str> {
    let (_, tail) = line.split_once(" chisel_core::translator: Permission decision for tool ")?;
    let (tool, _) = tail.split_once(':')?;
    (!tool.is_empty()
        && tool.len() <= 64
        && tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then_some(tool)
}

fn saved_messages(line: &str) -> bool {
    line.split_once(" chisel_agent::session_db: Saved ")
        .and_then(|(_, tail)| tail.split_once(" message nodes for session "))
        .and_then(|(count, _)| count.parse::<usize>().ok())
        .is_some_and(|count| count > 0)
}
