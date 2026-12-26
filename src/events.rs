use crate::store::{Activity, Store};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::sync::mpsc;

pub type Client = mpsc::Sender<Value>;

/// Written only by the project actor. Snapshots include every live request,
/// but private approval payloads never enter the history file.
pub struct Events {
    pub store: Store,
    pub path: PathBuf,
    clients: Vec<Client>,
    models: Option<Value>,
    pub ready: Option<Value>,
    pub discovery: Vec<Client>,
    pub current: Option<String>,
    model: Option<String>,
    activity: Vec<Activity>,
    requests: Vec<Value>,
    pub terminal: Option<Value>,
    save_error: Option<String>,
}

impl Events {
    pub fn new(path: PathBuf, store: Store) -> Self {
        Self {
            path,
            store,
            clients: vec![],
            models: None,
            ready: None,
            discovery: vec![],
            current: None,
            model: None,
            activity: vec![],
            requests: vec![],
            terminal: None,
            save_error: None,
        }
    }

    pub fn idle(&mut self) -> bool {
        self.clients.retain(|c| !c.is_closed());
        self.clients.is_empty() && self.current.is_none()
    }

    pub fn attach(&mut self, client: Client) {
        let _ = client.try_send(self.snapshot());
        for value in [&self.models, &self.ready].into_iter().flatten() {
            let _ = client.try_send(value.clone());
        }
        self.clients.push(client);
    }

    pub fn snapshot(&self) -> Value {
        let mut msg = self.store.snapshot(&self.path);
        msg["requests"] = json!(self.requests);
        msg["activity"] = json!(self.activity);
        msg["model"] = json!(self.model);
        msg["saveError"] = json!(self.save_error);
        msg
    }

    pub fn publish(&mut self) {
        self.broadcast(self.snapshot());
    }

    pub fn broadcast(&mut self, event: Value) {
        // A lagging subscriber reconnects for a fresh snapshot. Never block a worker on it.
        self.clients.retain(|c| c.try_send(event.clone()).is_ok());
    }

    pub fn commit(&mut self) {
        let (Some(id), Some(event)) = (&self.current, &self.terminal) else {
            return;
        };
        match self.store.finish(
            &self.path,
            id,
            self.model.clone(),
            self.activity.clone(),
            event,
        ) {
            Ok(()) => {
                self.current = None;
                self.terminal = None;
                self.model = None;
                self.activity.clear();
                self.save_error = None;
            }
            Err(error) => {
                let message = format!("Saving answer failed. Retrying. {error:#}");
                if self.save_error.is_some() {
                    return;
                }
                eprintln!("{message}");
                self.save_error = Some(message);
            }
        }
        self.publish();
    }

    pub fn invalidate(&mut self) {
        self.requests.clear();
        self.publish();
    }

    pub fn emit(&mut self, mut event: Value) -> Result<()> {
        match event["type"].as_str() {
            Some("ready") => self.ready = Some(event.clone()),
            Some("models") => self.models = Some(event.clone()),
            Some("servers") => {
                for client in self.discovery.drain(..) {
                    let _ = client.try_send(event.clone());
                }
                return Ok(());
            }
            Some("done" | "failed") => {
                self.requests.clear();
                self.terminal = Some(event);
                self.commit();
                return Ok(());
            }
            _ => {
                event["turnId"] = json!(self.current);
                match event["type"].as_str() {
                    Some("started") => self.model = event["model"].as_str().map(str::to_owned),
                    Some("request") => self.requests.push(event.clone()),
                    Some("resolved") => self.requests.retain(|r| r["id"] != event["id"]),
                    Some("activity") => {
                        let item: Activity = serde_json::from_value(event.clone())?;
                        if let Some(old) = self.activity.iter_mut().find(|a| a.id == item.id) {
                            *old = item;
                        } else {
                            self.activity.push(item);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.broadcast(event);
        Ok(())
    }
}
