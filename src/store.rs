// The serving generation is the only writer. A transaction publishes a new
// snapshot only after replacing the private file and syncing its directory.
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::response::Answer;

pub fn state_dir() -> Result<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".local/state")))
        .context("Cannot locate your home directory")?;
    let dir = state.join("browdex");
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
            "{} must be a private directory (mode 700)",
            dir.display()
        );
    }
    Ok(dir)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Activity {
    pub id: String,
    label: String,
    status: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Parent {
    turn: String,
    section: usize,
}

#[derive(Clone, Serialize, Deserialize)]
struct Turn {
    id: String,
    question: String,
    parent: Option<Parent>,
    #[serde(default)]
    guide: bool,
    #[serde(default)]
    status: String,
    model: Option<String>,
    #[serde(default)]
    activity: Vec<Activity>,
    sections: Option<Value>,
    error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Chat {
    id: String,
    title: String,
    turns: Vec<Turn>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub path: PathBuf,
    chats: Vec<Chat>,
    // Deleted IDs prevent late retries from executing a deleted command again.
    deleted: Vec<String>,
}

impl Record {
    fn pending(&self) -> Option<&Turn> {
        self.chats
            .iter()
            .flat_map(|c| &c.turns)
            .find(|t| t.status == "running")
    }

    fn turn(&self, id: &str) -> Option<&Turn> {
        self.chats
            .iter()
            .flat_map(|c| &c.turns)
            .find(|t| t.id == id)
    }

    fn edit(&mut self, msg: &Value) -> Result<()> {
        ensure!(self.pending().is_none(), "Finish the current turn first");
        let id = msg["chatId"].as_str();
        match msg["type"].as_str() {
            Some("rename") => {
                let title = msg["title"].as_str().unwrap_or("").trim();
                ensure!(!title.is_empty(), "Missing chat title");
                self.chats
                    .iter_mut()
                    .find(|c| Some(c.id.as_str()) == id)
                    .context("Unknown chat")?
                    .title = title.into();
            }
            Some("delete" | "clear") => {
                self.chats.retain(|chat| {
                    if msg["type"] == "clear" || Some(chat.id.as_str()) == id {
                        self.deleted
                            .extend(chat.turns.iter().filter(|t| !t.guide).map(|t| t.id.clone()));
                        false
                    } else {
                        true
                    }
                });
            }
            _ => bail!("Unknown operation"),
        }
        Ok(())
    }

    fn append(&mut self, msg: &Value) -> Result<()> {
        let id = msg["turnId"].as_str().context("Missing turn ID")?;
        let chat_id = msg["chatId"].as_str().context("Missing chat ID")?;
        ensure!(
            !id.is_empty() && id != "intro" && !chat_id.is_empty(),
            "Invalid ID"
        );
        ensure!(
            !self.deleted.iter().any(|key| key == id),
            "This turn was deleted"
        );
        let mut chat = match self.chats.iter().position(|c| c.id == chat_id) {
            Some(i) => self.chats.remove(i),
            None => Chat {
                id: chat_id.into(),
                title: msg["title"].as_str().unwrap_or("New chat").into(),
                turns: vec![],
            },
        };
        // Import only the old tab's chat being continued. Never overwrite a committed turn.
        for item in msg["import"].as_array().into_iter().flatten() {
            let mut turn: Turn = serde_json::from_value(item.clone())?;
            if chat.turns.iter().any(|t| t.id == turn.id) {
                continue;
            }
            ensure!(
                turn.id != id
                    && !turn.id.is_empty()
                    && self.turn(&turn.id).is_none()
                    && !self.deleted.contains(&turn.id),
                "Conflicting or deleted turn"
            );
            ensure!(
                !turn.guide || (chat.id == "guide" && turn.id == "intro"),
                "Invalid guide"
            );
            turn.status = if let Some(sections) = &turn.sections {
                Answer::parse(&json!({"sections":sections}).to_string())?;
                "completed"
            } else {
                ensure!(turn.error.is_some(), "Cannot import unfinished work");
                "failed"
            }
            .into();
            check_parent(&chat, &turn.parent)?;
            chat.turns.push(turn);
        }
        let parent = serde_json::from_value(msg["parent"].clone())?;
        check_parent(&chat, &parent)?;
        chat.turns.push(Turn {
            id: id.into(),
            parent,
            question: msg["question"].as_str().context("Missing question")?.into(),
            status: "running".into(),
            guide: false,
            model: None,
            activity: vec![],
            sections: None,
            error: None,
        });
        self.chats.insert(0, chat);
        Ok(())
    }
}

fn check_parent(chat: &Chat, parent: &Option<Parent>) -> Result<()> {
    if let Some(parent) = parent {
        ensure!(
            chat.turns
                .iter()
                .find(|t| t.id == parent.turn)
                .and_then(|t| t.sections.as_ref()?.get(parent.section))
                .is_some(),
            "Reply target unavailable"
        );
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct Archive {
    projects: Vec<Record>,
}

fn read(file: &Path) -> Result<Archive> {
    match fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Archive::default()),
        Err(e) => Err(e.into()),
    }
}

fn persist(file: &Path, archive: &Archive) -> Result<()> {
    let temp = file.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| -> Result<()> {
        let mut f = options.open(&temp)?;
        f.write_all(&serde_json::to_vec(archive)?)?;
        f.sync_all()?;
        fs::rename(&temp, file)?;
        #[cfg(unix)]
        File::open(file.parent().unwrap())?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result.context("Cannot commit Browdex history")
}

struct State {
    file: PathBuf,
    archive: Archive,
    accepting: bool,
}

#[derive(Clone)]
pub struct Store {
    state: Arc<Mutex<State>>,
    pub force: watch::Sender<bool>,
}

pub enum Admission {
    New,
    Duplicate,
}

impl Store {
    pub fn open(file: PathBuf) -> Result<Self> {
        let mut archive = read(&file)?;
        let mut changed = false;
        for project in &mut archive.projects {
            for t in project.chats.iter_mut().flat_map(|c| &mut c.turns) {
                if t.status == "running" {
                    t.status = "interrupted".into();
                    t.error = Some(
                        "Interrupted when the app exited. Check file changes before retrying."
                            .into(),
                    );
                    changed = true;
                }
            }
        }
        if changed {
            persist(&file, &archive)?;
        }
        Ok(Self {
            state: Arc::new(Mutex::new(State {
                file,
                archive,
                accepting: true,
            })),
            force: watch::channel(false).0,
        })
    }

    #[cfg(unix)]
    pub fn validate(file: &Path) -> Result<()> {
        read(file).map(|_| ())
    }

    pub fn register(&self, paths: Vec<PathBuf>) -> Result<Vec<Record>> {
        let mut state = self.state.lock().unwrap();
        let mut archive = state.archive.clone();
        for path in paths {
            if !archive.projects.iter().any(|p| p.path == path) {
                archive.projects.push(Record {
                    id: Uuid::new_v4().to_string(),
                    path,
                    chats: vec![],
                    deleted: vec![],
                });
            }
        }
        if archive.projects.len() != state.archive.projects.len() {
            persist(&state.file, &archive)?;
            state.archive = archive;
        }
        Ok(state.archive.projects.clone())
    }

    fn change<T>(
        &self,
        path: &Path,
        edit: impl FnOnce(&mut Record, bool) -> Result<T>,
    ) -> Result<T> {
        let mut state = self.state.lock().unwrap();
        let mut archive = state.archive.clone();
        let record = archive
            .projects
            .iter_mut()
            .find(|p| p.path == path)
            .context("Unknown project")?;
        let result = edit(record, state.accepting)?;
        persist(&state.file, &archive)?;
        state.archive = archive;
        Ok(result)
    }

    pub fn snapshot(&self, path: &Path) -> Value {
        let state = self.state.lock().unwrap();
        let record = state
            .archive
            .projects
            .iter()
            .find(|p| p.path == path)
            .unwrap();
        json!({"type":"snapshot","chats":record.chats,"pending":record.pending().map(|t|&t.id),
            "accepting":state.accepting})
    }

    pub fn admit(&self, path: &Path, msg: &Value) -> Result<Admission> {
        // One actor serializes submissions for this path. Duplicates must
        // remain read-only even if the old generation has already drained.
        if let Some(id) = msg["turnId"].as_str()
            && self
                .state
                .lock()
                .unwrap()
                .archive
                .projects
                .iter()
                .any(|record| record.path == path && record.turn(id).is_some())
        {
            return Ok(Admission::Duplicate);
        }
        self.change(path, |record, accepting| {
            ensure!(
                accepting,
                "Update pending. Try again after the app refreshes."
            );
            ensure!(
                record.pending().is_none(),
                "This project is busy in another tab."
            );
            record.append(msg)?;
            Ok(Admission::New)
        })
    }

    pub fn edit(&self, path: &Path, msg: &Value) -> Result<()> {
        self.change(path, |record, accepting| {
            ensure!(
                accepting,
                "Update pending. Try again after the app refreshes."
            );
            record.edit(msg)
        })
    }

    pub fn finish(
        &self,
        path: &Path,
        id: &str,
        model: Option<String>,
        activity: Vec<Activity>,
        event: &Value,
    ) -> Result<()> {
        self.change(path, |record, _| {
            let t = record
                .chats
                .iter_mut()
                .flat_map(|c| &mut c.turns)
                .find(|t| t.id == id && t.status == "running")
                .context("Missing running turn")?;
            t.status = match event["type"].as_str() {
                Some("done") => "completed",
                _ if event["interrupted"] == true || event["message"] == "Stopped" => "interrupted",
                _ => "failed",
            }
            .into();
            t.model = model;
            t.activity = activity;
            t.sections = event["answer"].get("sections").cloned();
            t.error = event["message"].as_str().map(str::to_owned);
            Ok(())
        })
    }

    pub fn accepting(&self) -> bool {
        self.state.lock().unwrap().accepting
    }
    pub fn drain(&self, force: bool) {
        self.state.lock().unwrap().accepting = false;
        self.force.send_replace(force);
    }
    pub fn resume(&self) {
        self.state.lock().unwrap().accepting = true;
        self.force.send_replace(false);
    }
    pub fn drained(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.accepting
            && (!*self.force.borrow() || self.force.receiver_count() == 0)
            && state.archive.projects.iter().all(|p| p.pending().is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_submission_recovery_and_deletion() {
        let file = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let path = Path::new("/project");
        let store = Store::open(file.clone()).unwrap();
        store.register(vec![path.into()]).unwrap();
        let mut msg = json!({"chatId":"chat","turnId":"answer","question":"new","parent":{"turn":"old","section":0},
            "import":[{"id":"old","question":"first","sections":[{"heading":"a","blocks":[{"paragraph":"test"}]}]}]});
        assert!(matches!(store.admit(path, &msg), Ok(Admission::New)));
        assert!(matches!(store.admit(path, &msg), Ok(Admission::Duplicate)));
        store
            .finish(
                path,
                "answer",
                None,
                vec![],
                &json!({"type":"done","answer":{"sections":[{"heading":"done"}]}}),
            )
            .unwrap();
        msg["turnId"] = json!("orphan");
        store.admit(path, &msg).unwrap();
        let recovered = Store::open(file.clone()).unwrap();
        let snapshot = recovered.snapshot(path);
        let turns = snapshot["chats"][0]["turns"].as_array().unwrap();
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[1]["sections"][0]["heading"], "done");
        assert_eq!(turns[2]["status"], "interrupted");
        assert!(matches!(
            recovered.admit(path, &msg),
            Ok(Admission::Duplicate)
        ));
        recovered
            .edit(path, &json!({"type":"delete","chatId":"chat"}))
            .unwrap();
        assert!(recovered.admit(path, &msg).is_err());
        assert_eq!(
            Store::open(file.clone()).unwrap().snapshot(path)["chats"],
            json!([])
        );
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn failed_save_blocks_drain_until_commit() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let file = dir.join("history");
        let path = Path::new("/project");
        let store = Store::open(file.clone()).unwrap();
        store.register(vec![path.into()]).unwrap();
        store
            .admit(
                path,
                &json!({"chatId":"chat","turnId":"first","question":"q"}),
            )
            .unwrap();
        store.drain(false);
        let moved = dir.with_extension("moved");
        fs::rename(&dir, &moved).unwrap();
        let finish = || {
            store.finish(
                path,
                "first",
                None,
                vec![],
                &json!({"type":"failed","message":"Stopped"}),
            )
        };
        assert!(finish().is_err());
        assert!(!store.drained());
        assert_eq!(store.snapshot(path)["pending"], "first");
        fs::rename(moved, &dir).unwrap();
        finish().unwrap();
        assert!(store.drained());
        assert!(
            store
                .admit(
                    path,
                    &json!({"chatId":"chat","turnId":"next","question":"q"})
                )
                .is_err()
        );
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
