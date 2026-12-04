//! A local record of what an agent sent during a chat, to study how a turn unfolds step by step:
//! its text, its thinking, every tool call and update, plans and permissions, each with the time
//! it arrived. Written only in development builds, or when `HILO_ACP_TRACE=1` is set, to
//! `<app data>/agent-traces/<started>-<agent id>.jsonl`, one JSON event per line. The output of a
//! sign-in terminal is never written: it can show one-time codes.

use judge_orchestrator::acp::AcpEvent;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// One chat's record stops growing past this size.
const MAX_TRACE_BYTES: u64 = 32 * 1024 * 1024;
/// Only the most recent records are kept.
const MAX_TRACES: usize = 40;

pub(super) struct AcpTrace {
    out: Mutex<Option<(BufWriter<File>, u64)>>,
    started: Instant,
}

impl AcpTrace {
    /// A record for agent `id`, or one that writes nothing when tracing is off or unavailable.
    pub(super) fn open(data_dir: &Path, id: u32) -> Self {
        let enabled = cfg!(debug_assertions)
            || std::env::var("HILO_ACP_TRACE").is_ok_and(|value| value == "1");
        let file = enabled.then(|| create(data_dir, id)).flatten();
        Self {
            out: Mutex::new(file.map(|file| (BufWriter::new(file), 0))),
            started: Instant::now(),
        }
    }

    pub(super) fn record(&self, event: &AcpEvent) {
        if matches!(event, AcpEvent::TerminalAuthOutput { .. }) {
            return;
        }
        let Ok(mut guard) = self.out.lock() else {
            return;
        };
        let Some((writer, written)) = guard.as_mut() else {
            return;
        };
        let line = serde_json::json!({
            "ms": u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "event": event,
        })
        .to_string();
        let size = line.len() as u64 + 1;
        if *written + size > MAX_TRACE_BYTES {
            let _ = writer.flush();
            *guard = None;
            return;
        }
        *written += size;
        // Flushed per event: the record must be complete even if the app is killed mid-turn.
        if writeln!(writer, "{line}")
            .and_then(|()| writer.flush())
            .is_err()
        {
            *guard = None;
        }
    }
}

fn create(data_dir: &Path, id: u32) -> Option<File> {
    let dir = data_dir.join("agent-traces");
    fs::create_dir_all(&dir).ok()?;
    prune(&dir);
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis());
    let path = dir.join(format!("{started}-{id}.jsonl"));
    match File::options().write(true).create_new(true).open(&path) {
        Ok(file) => {
            tracing::info!(path = %path.display(), "recording this agent chat's ACP events");
            Some(file)
        }
        Err(error) => {
            tracing::warn!(%error, "could not create the ACP trace");
            None
        }
    }
}

/// Keeps the newest records; names start with their creation time, so they sort by age.
fn prune(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut traces: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    traces.sort();
    let excess = (traces.len() + 1).saturating_sub(MAX_TRACES);
    for path in traces.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn records_each_event_with_its_time_but_never_sign_in_output() {
        let data = tempfile::tempdir().unwrap();
        let trace = AcpTrace {
            out: Mutex::new(create(data.path(), 7).map(|file| (BufWriter::new(file), 0))),
            started: Instant::now(),
        };
        trace.record(&AcpEvent::Update {
            update: json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"hm"}}),
        });
        trace.record(&AcpEvent::TerminalAuthOutput {
            data: "code 1234".into(),
        });
        let dir = data.path().join("agent-traces");
        let file = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        let text = fs::read_to_string(file).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0]["event"]["update"]["sessionUpdate"],
            "agent_thought_chunk"
        );
        assert!(lines[0]["ms"].is_u64());
        assert!(!text.contains("1234"));
    }

    #[test]
    fn keeps_only_the_newest_records() {
        let data = tempfile::tempdir().unwrap();
        let dir = data.path().join("agent-traces");
        fs::create_dir_all(&dir).unwrap();
        for n in 0..MAX_TRACES + 5 {
            fs::write(dir.join(format!("{n:05}-1.jsonl")), "").unwrap();
        }
        prune(&dir);
        let left = fs::read_dir(&dir).unwrap().count();
        assert_eq!(left, MAX_TRACES - 1);
        assert!(!dir.join("00000-1.jsonl").exists());
    }
}
