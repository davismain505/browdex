use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::codex;

/// A project has one Codex subprocess shared by all connected tabs. The final
/// tab dropping its sender closes the worker's input and releases the child.
pub struct Project {
    id: String,
    path: PathBuf,
    worker: Mutex<Option<mpsc::WeakSender<codex::Command>>>,
}

impl Project {
    fn worker(&self) -> mpsc::Sender<codex::Command> {
        let mut current = self.worker.lock().unwrap();
        if let Some(tx) = current.as_ref().and_then(mpsc::WeakSender::upgrade)
            && !tx.is_closed()
        {
            return tx;
        }
        let (tx, rx) = mpsc::channel(32);
        *current = Some(tx.downgrade());
        tokio::spawn(codex::run(self.path.clone(), rx));
        tx
    }

    pub async fn connect(&self, ws: &mut WebSocket) -> Result<()> {
        let worker = self.worker();
        let (out, mut events) = mpsc::channel(64);
        worker.send(codex::Command::Attach(out.clone())).await?;
        loop {
            tokio::select! {
                event = events.recv() => {
                    let Some(event) = event else { break };
                    send(ws, event).await?;
                }
                message = ws.recv() => match message {
                    Some(Ok(Message::Text(text))) => {
                        worker.send(codex::Command::Input(out.clone(), serde_json::from_str(&text)?)).await?;
                    }
                    None | Some(Err(_) | Ok(Message::Close(_))) => break,
                    _ => {}
                },
                _ = worker.closed() => {
                    while let Ok(event) = events.try_recv() {
                        send(ws, event).await?;
                    }
                    break;
                }
            }
        }
        Ok(())
    }
}

pub async fn send(ws: &mut WebSocket, event: Value) -> Result<()> {
    ws.send(Message::Text(event.to_string().into())).await?;
    Ok(())
}

#[derive(Clone)]
pub struct Registry(watch::Sender<Vec<Arc<Project>>>);

impl Registry {
    pub fn new() -> Self {
        Self(watch::Sender::new(Vec::new()))
    }

    pub fn register(&self, folders: &[PathBuf]) -> Result<()> {
        let folders = canonical_folders(folders)?;
        self.0.send_if_modified(|projects| {
            let before = projects.len();
            for path in folders {
                if !projects.iter().any(|project| project.path == path) {
                    projects.push(Arc::new(Project {
                        id: uuid::Uuid::new_v4().to_string(),
                        path,
                        worker: Mutex::default(),
                    }));
                }
            }
            projects.len() != before
        });
        Ok(())
    }

    pub fn find(&self, id: &str) -> Option<Arc<Project>> {
        self.0.borrow().iter().find(|p| p.id == id).cloned()
    }

    pub async fn subscribe(&self, ws: &mut WebSocket, port: u16) -> Result<()> {
        let mut changes = self.0.subscribe();
        loop {
            let projects: Vec<_> = changes
                .borrow_and_update()
                .iter()
                .map(|p| json!({"id":p.id,"path":p.path}))
                .collect();
            send(
                ws,
                json!({"type":"projects","projects":projects,"port":port}),
            )
            .await?;
            tokio::select! {
                changed = changes.changed() => changed?,
                _ = ws.recv() => return Ok(()),
            }
        }
    }
}

pub fn canonical_folders(folders: &[PathBuf]) -> Result<Vec<PathBuf>> {
    ensure!(!folders.is_empty(), "Choose at least one project");
    folders
        .iter()
        .map(|path| {
            let root = Path::canonicalize(path)
                .with_context(|| format!("Cannot open {}", path.display()))?;
            ensure!(root.is_dir(), "{} is not a directory", root.display());
            ensure!(root.to_str().is_some(), "Project path must be UTF-8");
            Ok(root)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_deduplicates_and_validates_before_publishing() {
        let registry = Registry::new();
        registry.register(&[".".into(), "src/..".into()]).unwrap();
        let first = registry.0.borrow()[0].clone();
        assert!(
            registry
                .register(&["src".into(), "Cargo.toml".into()])
                .is_err()
        );
        assert_eq!(registry.0.borrow().len(), 1);
        registry.register(&[".".into(), "src".into()]).unwrap();
        assert_eq!(registry.0.borrow().len(), 2);
        assert!(Arc::ptr_eq(&first, &registry.find(&first.id).unwrap()));
        assert!(registry.find("src").is_none());
    }
}
