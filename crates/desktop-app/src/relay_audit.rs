//! What the remote assistants asked this PC to do: one JSON line per call. It says who, what and
//! how it ended, never the content of a message.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::private_file::create_private;

pub const AUDIT_FILE: &str = "mcp_audit.jsonl";
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub at_ms: u64,
    pub assistant: String,
    pub assistant_id: String,
    pub tool: String,
    /// Size of the text or of the file.
    pub bytes: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_id: Option<String>,
    /// Name of the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The assistant got a copy of the screenshot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview: bool,
}

pub struct AuditLog {
    path: PathBuf,
    writing: Mutex<()>,
}

impl AuditLog {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(AUDIT_FILE),
            writing: Mutex::new(()),
        }
    }

    fn open(&self) -> io::Result<fs::File> {
        match OpenOptions::new().append(true).open(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => create_private(&self.path),
            other => other,
        }
    }

    /// Whether a call can be noted. Without it nothing is done.
    pub fn check(&self) -> io::Result<()> {
        let _guard = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        self.open().map(|_| ())
    }

    pub fn add(&self, entry: &AuditEntry) -> io::Result<()> {
        let mut line = serde_json::to_string(entry)?;
        line.push('\n');
        let _guard = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        if fs::metadata(&self.path).is_ok_and(|m| m.len() + line.len() as u64 > MAX_BYTES) {
            // The rename keeps its permissions, and leaves only one from before.
            fs::rename(&self.path, self.path.with_extension("jsonl.1"))?;
        }
        self.open()?.write_all(line.as_bytes())
    }

    /// The last ones, newest first.
    pub fn recent(&self, count: usize) -> Vec<AuditEntry> {
        let _guard = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for path in [self.path.clone(), self.path.with_extension("jsonl.1")] {
            let text = fs::read_to_string(path).unwrap_or_default();
            // A line cut short by a power failure is skipped.
            out.extend(text.lines().rev().filter_map(|l| serde_json::from_str(l).ok()));
            if out.len() >= count {
                break;
            }
        }
        out.truncate(count);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: usize) -> AuditEntry {
        AuditEntry {
            at_ms: n as u64,
            assistant: "Claude".into(),
            assistant_id: "a".repeat(1000),
            tool: "enviar_mensaje".into(),
            bytes: n as u64,
            ok: true,
            error: None,
            msg_id: None,
            file: None,
            preview: false,
        }
    }

    #[test]
    fn keeps_the_latest_and_does_not_grow_forever() {
        let dir = tempfile::TempDir::new().unwrap();
        let log = AuditLog::new(dir.path());
        assert!(log.recent(5).is_empty());
        log.check().unwrap();
        for n in 0..2_500 {
            log.add(&entry(n)).unwrap();
        }
        let sizes: u64 = fs::read_dir(dir.path())
            .unwrap()
            .map(|f| f.unwrap().metadata().unwrap().len())
            .sum();
        assert!(sizes <= 2 * MAX_BYTES);
        let mut file = OpenOptions::new().append(true).open(dir.path().join(AUDIT_FILE)).unwrap();
        file.write_all(b"{\"at_ms\":1").unwrap();
        let recent: Vec<_> = log.recent(1_500).iter().map(|e| e.bytes).collect();
        assert_eq!(recent, (1_000..2_500u64).rev().collect::<Vec<_>>(), "also from the previous file");
    }
}
