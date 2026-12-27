//! A record of the actions of an agent, for the user.
//!
//! Each session has a directory. `actions.jsonl` has one JSON value for each action, and most actions
//! have a picture of the screen from the moment before the action.

use std::fs::{DirBuilder, File, OpenOptions, read_dir, remove_dir_all};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use chrono::Local;
use serde_json::{Value, json};

/// After this time, a record goes away.
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub struct Record {
    dir: PathBuf,
    file: File,
    count: usize,
}

impl Record {
    /// `name` is the name of the workspace.
    pub fn new(state: &Path, name: &str) -> Result<Self> {
        let all = state.join("agents");
        remove_old(&all, KEEP);
        let time = Local::now().format("%Y-%m-%d_%H-%M-%S");
        let name = name.replace(['/', ' '], "_");
        let dir = all.join(format!("{time}_{name}_{}", std::process::id()));
        // The pictures can show private data.
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let path = dir.join("actions.jsonl");
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            dir,
            file,
            count: 0,
        })
    }

    /// `picture` is a PNG file as Base64.
    pub fn add(
        &mut self,
        tool: &str,
        input: &Value,
        result: &str,
        picture: Option<&str>,
    ) -> Result<()> {
        self.count += 1;
        let picture = match picture {
            Some(picture) => {
                let name = format!("{:04}.png", self.count);
                std::fs::write(self.dir.join(&name), BASE64_STANDARD.decode(picture)?)?;
                Some(name)
            }
            None => None,
        };
        let mut line = json!({
            "time": Local::now().to_rfc3339(),
            "tool": tool,
            "input": input,
            "result": result,
            "picture": picture,
        })
        .to_string();
        line.push('\n');
        self.file.write_all(line.as_bytes())?;
        Ok(())
    }
}

fn remove_old(all: &Path, keep: Duration) {
    for entry in read_dir(all).into_iter().flatten().flatten() {
        let changed = entry.metadata().and_then(|data| data.modified());
        let age = changed.ok().and_then(|time| time.elapsed().ok());
        if age.is_some_and(|age| age > keep) {
            let _ = remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn each_action_has_a_line_and_a_picture() {
        let state = tempfile::tempdir().unwrap();
        let mut record = Record::new(state.path(), "agent · a/b").unwrap();
        let input = json!({ "text": "hello" });
        record.add("type", &input, "Done", Some("aGk=")).unwrap();
        record.add("wait", &Value::Null, "Done", None).unwrap();
        let mode = record.dir.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert_eq!(std::fs::read(record.dir.join("0001.png")).unwrap(), b"hi");
        let text = std::fs::read_to_string(record.dir.join("actions.jsonl")).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["input"], input);
        assert_eq!(lines[0]["picture"], "0001.png");
        assert_eq!(lines[1]["picture"], Value::Null);

        remove_old(&state.path().join("agents"), KEEP);
        assert!(record.dir.exists());
        std::thread::sleep(Duration::from_millis(20));
        remove_old(&state.path().join("agents"), Duration::ZERO);
        assert!(!record.dir.exists());
    }
}
