use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, ErrorKind, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Storage, write_atomic};

pub(crate) const MAX_HISTORY: usize = 1_000;
const DEFAULT_HISTORY: usize = 200;
const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct HistoryEntry {
    pub id: Uuid,
    pub timestamp: String,
    pub profile: Uuid,
    pub connection: String,
    pub schema: String,
    pub sql: Option<String>,
    pub elapsed_ms: u64,
    pub rows: u64,
    pub outcome: Outcome,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Outcome {
    Success,
    Error(String),
    Canceled(String),
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Snippet {
    pub id: Uuid,
    pub name: String,
    pub folder: String,
    pub sql: String,
}

#[derive(Serialize, Deserialize)]
struct HistoryHeader {
    limit: usize,
}

pub(crate) struct HistoryStore {
    path: PathBuf,
    limit: usize,
    entries: Vec<(Arc<HistoryEntry>, usize)>,
}

pub(crate) struct HistorySnapshot {
    pub limit: usize,
    pub entries: Vec<Arc<HistoryEntry>>,
}

impl HistoryStore {
    pub fn snapshot(&self) -> HistorySnapshot {
        HistorySnapshot {
            limit: self.limit,
            entries: self
                .entries
                .iter()
                .rev()
                .map(|(entry, _)| entry.clone())
                .collect(),
        }
    }

    pub fn record(&mut self, mut entry: HistoryEntry) -> Result<()> {
        if entry
            .sql
            .as_ref()
            .is_some_and(|sql| sql.len() > MAX_HISTORY_BYTES)
        {
            entry.sql = None;
        }
        let mut bytes = serde_json::to_vec(&entry)?.len() + 1;
        if bytes > MAX_HISTORY_BYTES {
            entry.sql = None;
            bytes = serde_json::to_vec(&entry)?.len() + 1;
        }
        ensure!(
            bytes <= MAX_HISTORY_BYTES,
            "The query history entry exceeds 16 MiB"
        );
        let mut next = self.entries.clone();
        next.push((Arc::new(entry), bytes));
        self.commit(next, self.limit)
    }

    pub fn set_limit(&mut self, limit: usize) -> Result<()> {
        self.commit(self.entries.clone(), limit.clamp(1, MAX_HISTORY))
    }

    fn commit(&mut self, mut entries: Vec<(Arc<HistoryEntry>, usize)>, limit: usize) -> Result<()> {
        let start = entries.len()
            - entries
                .iter()
                .rev()
                .take(limit)
                .scan(0, |total, (_, bytes)| {
                    *total += bytes;
                    (*total <= MAX_HISTORY_BYTES).then_some(())
                })
                .count();
        entries.drain(..start);
        let parent = self.path.parent().context("History directory is missing")?;
        fs::create_dir_all(parent)?;
        write_atomic(&self.path, |file| {
            let mut out = BufWriter::new(file);
            serde_json::to_writer(&mut out, &HistoryHeader { limit })?;
            out.write_all(b"\n")?;
            for (entry, _) in &entries {
                serde_json::to_writer(&mut out, entry.as_ref())?;
                out.write_all(b"\n")?;
            }
            out.flush()?;
            Ok(())
        })
        .context("Could not save history.jsonl")?;
        self.limit = limit;
        self.entries = entries;
        Ok(())
    }
}

impl Storage {
    pub fn history(&self) -> Result<HistoryStore> {
        let path = self.editor_directory.join("history.jsonl");
        let mut history = HistoryStore {
            path,
            limit: DEFAULT_HISTORY,
            entries: Vec::new(),
        };
        let file = match File::open(&history.path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(history),
            Err(error) => return Err(error).context("Could not open history.jsonl"),
        };
        ensure!(
            file.metadata()?.len() <= MAX_HISTORY_BYTES as u64 + 64,
            "history.jsonl exceeds the history size limit"
        );
        let mut lines = BufReader::new(file).lines();
        let header = lines
            .next()
            .transpose()?
            .context("history.jsonl has no settings header")?;
        let header: HistoryHeader =
            serde_json::from_str(&header).context("Invalid query history settings")?;
        history.limit = header.limit.clamp(1, MAX_HISTORY);
        for line in lines {
            let line = line?;
            let entry = serde_json::from_str(&line).context("Invalid query history entry")?;
            history.entries.push((Arc::new(entry), line.len() + 1));
        }
        if history.entries.len() > history.limit {
            history
                .entries
                .drain(..history.entries.len() - history.limit);
        }
        Ok(history)
    }

    pub fn load_snippets(&self) -> Result<Vec<Snippet>> {
        match File::open(self.editor_directory.join("snippets.json")) {
            Ok(file) => serde_json::from_reader(file).context("Could not decode snippets.json"),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error).context("Could not open snippets.json"),
        }
    }

    pub fn save_snippets(&self, snippets: &[Snippet]) -> Result<()> {
        fs::create_dir_all(&self.editor_directory)?;
        write_atomic(&self.editor_directory.join("snippets.json"), |file| {
            serde_json::to_writer(file, snippets)?;
            Ok(())
        })
        .context("Could not save snippets.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn history_cap_and_snippets_survive_reopening() {
        let directory = tempfile::tempdir().unwrap();
        let storage = Storage::open_at(directory.path().to_owned()).unwrap();
        let mut history = storage.history().unwrap();
        history.set_limit(2).unwrap();
        let profile = Uuid::new_v4();
        for n in 1..=4 {
            history
                .record(HistoryEntry {
                    id: Uuid::new_v4(),
                    timestamp: "2026-01-02T03:04:05Z".into(),
                    profile,
                    connection: "Fixture".into(),
                    schema: "dolphin".into(),
                    sql: Some(format!("SELECT {n}, 'é🐬';\n")),
                    elapsed_ms: 12,
                    rows: 1,
                    outcome: Outcome::Success,
                })
                .unwrap();
        }
        let snippets = vec![Snippet {
            id: Uuid::new_v4(),
            name: "Counts".into(),
            folder: "Reports".into(),
            sql: "SELECT COUNT(*) FROM big_table;".into(),
        }];
        storage.save_snippets(&snippets).unwrap();
        assert_eq!(
            fs::metadata(directory.path().join("state/history.jsonl"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(storage);
        let storage = Storage::open_at(directory.path().to_owned()).unwrap();
        let mut history = storage.history().unwrap();
        let snapshot = history.snapshot();
        assert_eq!(snapshot.limit, 2);
        assert_eq!(snapshot.entries.len(), 2);
        assert!(
            snapshot.entries[0]
                .sql
                .as_ref()
                .unwrap()
                .starts_with("SELECT 4")
        );
        assert!(
            snapshot.entries[1]
                .sql
                .as_ref()
                .unwrap()
                .starts_with("SELECT 3")
        );
        history.set_limit(1).unwrap();
        assert_eq!(storage.history().unwrap().snapshot().entries.len(), 1);
        assert_eq!(storage.load_snippets().unwrap()[0].folder, "Reports");
        assert_eq!(storage.load_snippets().unwrap()[0].sql, snippets[0].sql);
    }
}
