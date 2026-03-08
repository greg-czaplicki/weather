use anyhow::Context;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::fs::{create_dir_all, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct EventEnvelope<T>
where
    T: Serialize,
{
    pub ts: DateTime<Utc>,
    pub kind: String,
    pub payload: T,
}

#[derive(Debug)]
pub struct JsonlStore {
    root: PathBuf,
}

impl JsonlStore {
    pub fn new(root: impl AsRef<Path>) -> anyhow::Result<Self> {
        create_dir_all(root.as_ref())
            .with_context(|| format!("creating run dir {}", root.as_ref().display()))?;
        Ok(Self {
            root: root.as_ref().to_path_buf(),
        })
    }

    pub fn append<T: Serialize>(
        &self,
        filename: &str,
        kind: &str,
        payload: &T,
    ) -> anyhow::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(filename))
            .with_context(|| format!("opening {}", filename))?;
        let event = EventEnvelope {
            ts: Utc::now(),
            kind: kind.to_string(),
            payload,
        };
        writeln!(file, "{}", serde_json::to_string(&event)?).context("writing jsonl row")?;
        Ok(())
    }
}
