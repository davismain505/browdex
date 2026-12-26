use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::{codex, store::Store};

/// Project actors serialize attachment, submissions, approvals and Codex events.
pub struct Project {
    id: String,
    path: PathBuf,
    store: Store,
    worker: Mutex<Option<mpsc::Sender<codex::Command>>>,
}

impl Project {
    fn worker(&self) -> mpsc::Sender<codex::Command> {
        let mut current = self.worker.lock().unwrap();
        if let Some(tx) = current.as_ref()
            && !tx.is_closed()
        {
            return tx.clone();
        }
        let (tx, rx) = mpsc::channel(32);
        *current = Some(tx.clone());
        tokio::spawn(codex::run(self.path.clone(), self.store.clone(), rx));
        tx
    }

    pub async fn connect(&self, ws: &mut WebSocket) -> Result<()> {
        let worker = self.worker();
        let (out, mut events) = mpsc::channel(64);
        let sender = out.downgrade();
        worker.send(codex::Command::Attach(out)).await?;
        loop {
            tokio::select! {
                event = events.recv() => {
                    let Some(event) = event else { break };
                    send(ws, event).await?;
                }
                message = ws.recv() => match message {
                    Some(Ok(Message::Text(text))) => {
                        let Some(out)=sender.upgrade() else {break};
                        worker.send(codex::Command::Input(out, serde_json::from_str(&text)?)).await?;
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
pub struct Registry(watch::Sender<Vec<Arc<Project>>>, pub Store);

impl Registry {
    pub fn new(store: Store) -> Result<Self> {
        let registry = Self(watch::Sender::new(Vec::new()), store);
        registry.publish(vec![])?;
        Ok(registry)
    }

    pub fn register(&self, folders: &[PathBuf]) -> Result<()> {
        self.publish(canonical_folders(folders)?)
    }

    fn publish(&self, paths: Vec<PathBuf>) -> Result<()> {
        let records = self.1.register(paths)?;
        self.0.send_if_modified(|projects| {
            let before = projects.len();
            for record in records {
                if !projects.iter().any(|p| p.id == record.id) {
                    projects.push(Arc::new(Project {
                        id: record.id,
                        path: record.path,
                        store: self.1.clone(),
                        worker: Mutex::default(),
                    }));
                }
            }
            before != projects.len()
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
        let file = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let registry = Registry::new(Store::open(file.clone()).unwrap()).unwrap();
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
        std::fs::remove_file(file).unwrap();
    }
}
