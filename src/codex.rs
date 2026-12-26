use std::{collections::HashMap, path::PathBuf, process::Stdio};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command as Process},
};

use crate::response::{Answer, INSTRUCTIONS, Prompt};

type Client = mpsc::Sender<Value>;

pub enum Command {
    Attach(Client),
    Input(Client, Value),
}

// One project can be open in several tabs. Broadcast only project metadata.
// Tool events, approvals and answers always go to the tab that asked.
#[derive(Default)]
struct Events {
    clients: Vec<Client>,
    models: Option<Value>,
    ready: Option<Value>,
    owner: Option<Client>,
    discovery: Vec<Client>,
}

impl Events {
    fn attach(&mut self, client: Client) {
        self.clients.retain(|c| !c.is_closed());
        for event in [&self.models, &self.ready].into_iter().flatten() {
            let _ = client.try_send(event.clone());
        }
        self.clients.push(client);
    }

    fn emit(&mut self, event: Value) -> Result<()> {
        match event["type"].as_str() {
            Some("ready" | "models" | "error") => {
                if event["type"] == "ready" {
                    self.ready = Some(event.clone());
                }
                if event["type"] == "models" {
                    self.models = Some(event.clone());
                }
                for client in &self.clients {
                    let _ = client.try_send(event.clone());
                }
            }
            Some("servers") => {
                for client in self.discovery.drain(..) {
                    let _ = client.try_send(event.clone());
                }
            }
            _ => {
                if let Some(owner) = &self.owner
                    && let Err(mpsc::error::TrySendError::Full(_)) = owner.try_send(event.clone())
                {
                    bail!("Browser stopped consuming project events");
                }
                if event["type"] == "done" || event["type"] == "failed" {
                    self.owner = None;
                }
            }
        }
        Ok(())
    }

    async fn disconnected(&self) {
        match &self.owner {
            Some(client) => client.closed().await,
            None => std::future::pending().await,
        }
    }
}

async fn write(pipe: &mut ChildStdin, value: Value) -> Result<()> {
    let mut line = serde_json::to_vec(&value)?;
    line.push(b'\n');
    pipe.write_all(&line).await?;
    Ok(())
}

async fn call(pipe: &mut ChildStdin, method: &str, params: Value) -> Result<()> {
    // Only one request of each kind can be in flight per worker.
    write(pipe, json!({"id":method, "method":method, "params":params})).await
}

#[derive(Default)]
struct Session {
    prompt: Option<String>,
    stopping: bool,
    thread: Option<String>,
    turn: Option<String>,
    final_text: String,
    requests: HashMap<String, Value>,
    file_changes: HashMap<String, Value>,
}

pub async fn run(path: PathBuf, mut input: mpsc::Receiver<Command>) {
    let mut events = Events::default();
    let Some(Command::Attach(client)) = input.recv().await else {
        return;
    };
    events.attach(client);
    if let Err(error) = serve(path, &mut input, &mut events).await {
        let _ = events.emit(json!({"type":"error","message":format!("{error:#}")}));
    }
}

async fn serve(
    path: PathBuf,
    input: &mut mpsc::Receiver<Command>,
    events: &mut Events,
) -> Result<()> {
    ensure!(path.canonicalize()? == path, "Project directory changed");
    let mut child = Process::new("codex")
        .current_dir(&path)
        .env("PWD", &path)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Cannot start Codex. Install codex and ensure it is on PATH")?;
    let mut pipe = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut session = Session::default();

    call(
        &mut pipe,
        "initialize",
        json!({
            "clientInfo":{"name":"browdex","title":"Browdex","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":false,"requestAttestation":false}
        }),
    )
    .await?;

    loop {
        tokio::select! {
            command = input.recv() => match command {
                Some(Command::Attach(client)) => events.attach(client),
                Some(Command::Input(client, msg)) => {
                    session.browser(&path, events, client, &mut pipe, msg).await?;
                }
                None => return Ok(()),
            },
            _ = events.disconnected(), if !session.stopping => {
                session.stop(&mut pipe).await?;
            }
            line = lines.next_line() => {
                let line = line?.context("Codex exited. Check your Codex installation and configuration.")?;
                session.receive(&path, events, &mut pipe, serde_json::from_str(&line)?).await?;
            }
        }
    }
}

impl Session {
    async fn stop(&mut self, pipe: &mut ChildStdin) -> Result<()> {
        self.stopping = true;
        if self.turn.is_some() {
            call(
                pipe,
                "turn/interrupt",
                json!({"threadId":self.thread, "turnId":self.turn}),
            )
            .await?;
        }
        Ok(())
    }

    async fn browser(
        &mut self,
        path: &std::path::Path,
        events: &mut Events,
        client: Client,
        pipe: &mut ChildStdin,
        msg: Value,
    ) -> Result<()> {
        let owns_turn = events
            .owner
            .as_ref()
            .is_some_and(|c| c.same_channel(&client));
        match msg["type"].as_str() {
            Some("ask") => {
                if self.prompt.is_some() {
                    let _ = client.try_send(json!({"type":"failed","message":"This project is busy in another tab. Try again when its turn finishes."}));
                    return Ok(());
                }
                let Ok(prompt) = serde_json::from_value::<Prompt>(msg) else {
                    let _ = client.try_send(json!({"type":"failed","message":"Invalid question"}));
                    return Ok(());
                };
                if events.ready.is_none() {
                    let _ = client
                        .try_send(json!({"type":"failed","message":"Wait for Codex to connect"}));
                    return Ok(());
                }
                let text = match prompt.text() {
                    Ok(text) => text,
                    Err(error) => {
                        let _ =
                            client.try_send(json!({"type":"failed","message":error.to_string()}));
                        return Ok(());
                    }
                };
                events.owner = Some(client);
                let params = json!({
                    "ephemeral":true, "cwd":path,
                    "model":prompt.model, "developerInstructions":INSTRUCTIONS,
                    "sandbox": if prompt.writable {"workspace-write"} else {"read-only"},
                    "approvalPolicy":"on-request", "approvalsReviewer":"user"
                });
                self.prompt = Some(text);
                call(pipe, "thread/start", params).await
            }
            Some("servers") => {
                if events.discovery.is_empty() {
                    call(pipe, "mcpServerStatus/list", json!({"limit":100})).await?;
                }
                if !events.discovery.iter().any(|c| c.same_channel(&client)) {
                    events.discovery.push(client);
                }
                Ok(())
            }
            Some("stop") if owns_turn && !self.stopping => self.stop(pipe).await,
            Some("reply") if owns_turn => {
                let id = &msg["id"];
                if let Some(request) = self.requests.remove(&id.to_string()) {
                    let result = approval(&request, &msg);
                    write(pipe, json!({"id":id, "result":result})).await?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn receive(
        &mut self,
        path: &std::path::Path,
        events: &mut Events,
        pipe: &mut ChildStdin,
        msg: Value,
    ) -> Result<()> {
        let method = msg["method"].as_str();
        let params = &msg["params"];
        if let Some(method) = method {
            if let Some(id) = msg.get("id") {
                match method {
                    "item/commandExecution/requestApproval"
                    | "item/fileChange/requestApproval"
                    | "item/permissions/requestApproval"
                    | "mcpServer/elicitation/request"
                    | "item/tool/requestUserInput" => {
                        let changes = params["itemId"]
                            .as_str()
                            .and_then(|id| self.file_changes.get(id));
                        events.emit(json!({"type":"request","id":id,"method":method,"params":params,"changes":changes}))?;
                        self.requests.insert(id.to_string(), msg);
                    }
                    _ => write(
                        pipe,
                        json!({"id":id,"error":{"code":-32601,"message":"Unsupported request"}}),
                    )
                    .await?,
                }
            } else if self.thread.is_some() && params["threadId"].as_str() == self.thread.as_deref()
            {
                match method {
                    "serverRequest/resolved" => {
                        let id = &params["requestId"];
                        if self.requests.remove(&id.to_string()).is_some() {
                            events.emit(json!({"type":"resolved","id":id}))?;
                        }
                    }
                    "item/started" | "item/completed" => {
                        let item = &params["item"];
                        if item["type"] == "fileChange"
                            && let Some(id) = item["id"].as_str()
                        {
                            if method == "item/started" {
                                self.file_changes
                                    .insert(id.to_owned(), item["changes"].clone());
                            } else {
                                self.file_changes.remove(id);
                            }
                        }
                        if item["type"] == "agentMessage"
                            && method == "item/completed"
                            && item["phase"] != "commentary"
                            && item["phase"] != "partial_answer"
                        {
                            self.final_text = item["text"].as_str().unwrap_or_default().to_owned();
                        } else if let Some(event) = activity(item) {
                            events.emit(event)?;
                        }
                    }
                    "turn/completed" => {
                        let turn = &params["turn"];
                        let event = match turn["status"].as_str() {
                            Some("completed") => match Answer::parse(&self.final_text) {
                                Ok(answer) => json!({"type":"done","answer":answer}),
                                Err(e) => {
                                    json!({"type":"failed","message":format!("Codex returned an invalid structured response. {e}")})
                                }
                            },
                            Some("interrupted") => json!({"type":"failed","message":"Stopped"}),
                            _ => {
                                json!({"type":"failed","message":turn["error"]["message"].as_str().unwrap_or("Codex could not complete the turn")})
                            }
                        };
                        self.finish(pipe).await?;
                        events.emit(event)?;
                    }
                    _ => {}
                }
            }
            return Ok(());
        }

        let id = msg["id"].as_str().unwrap_or_default();
        let result = &msg["result"];
        if let Some(error) = msg["error"]["message"].as_str() {
            return match id {
                "thread/start" | "turn/start" => {
                    self.finish(pipe).await?;
                    events.emit(json!({"type":"failed","message":error}))
                }
                "mcpServerStatus/list" => events.emit(json!({"type":"servers","error":error})),
                "thread/unsubscribe" | "model/list" => Ok(()),
                "turn/interrupt" if self.prompt.is_none() => Ok(()),
                _ => bail!("{error}"),
            };
        }
        match id {
            "initialize" => {
                write(pipe, json!({"method":"initialized"})).await?;
                call(pipe, "account/read", json!({"refreshToken":false})).await?;
                call(pipe, "model/list", json!({})).await?;
            }
            "account/read" => {
                ensure!(
                    result["requiresOpenaiAuth"] != true || !result["account"].is_null(),
                    "Sign in with codex login, then reconnect."
                );
                events.emit(json!({"type":"ready","workspace":path}))?;
            }
            "model/list" => {
                let models: Vec<_> = result["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|m| json!({"id":m["model"],"name":m["displayName"]}))
                    .collect();
                events.emit(json!({"type":"models","models":models}))?;
            }
            "mcpServerStatus/list" => {
                let servers: Vec<_> = result["data"].as_array().into_iter().flatten()
                    .map(|s| json!({"name":s["name"],"tools":s["tools"].as_object().map(|t| t.keys().collect::<Vec<_>>()),"error":s["toolsError"]})).collect();
                events.emit(json!({"type":"servers","servers":servers}))?;
            }
            "thread/start" => {
                self.thread = Some(
                    result["thread"]["id"]
                        .as_str()
                        .context("Missing thread ID")?
                        .into(),
                );
                if self.stopping {
                    self.finish(pipe).await?;
                    return events.emit(json!({"type":"failed","message":"Stopped"}));
                }
                let text = self.prompt.as_ref().context("Missing prompt")?;
                call(pipe, "turn/start", json!({
                    "threadId":self.thread, "input":[{"type":"text","text":text,"text_elements":[]}],
                    "outputSchema":schemars::schema_for!(Answer)
                })).await?;
                events.emit(json!({"type":"started","model":result["model"]}))?;
            }
            "turn/start" => {
                self.turn = Some(
                    result["turn"]["id"]
                        .as_str()
                        .context("Missing turn ID")?
                        .into(),
                );
                if self.stopping {
                    self.stop(pipe).await?;
                } else {
                    events.emit(json!({"type":"running"}))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn finish(&mut self, pipe: &mut ChildStdin) -> Result<()> {
        if let Some(id) = &self.thread {
            call(pipe, "thread/unsubscribe", json!({"threadId":id})).await?;
        }
        *self = Self::default();
        Ok(())
    }
}

fn activity(item: &Value) -> Option<Value> {
    let label = match item["type"].as_str()? {
        "mcpToolCall" => format!("{} / {}", item["server"].as_str()?, item["tool"].as_str()?),
        "commandExecution" => item["command"].as_str()?.to_owned(),
        "fileChange" => format!(
            "Edit {}",
            item["changes"]
                .as_array()?
                .iter()
                .filter_map(|c| c["path"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "webSearch" => format!("Search {}", item["query"].as_str().unwrap_or_default()),
        _ => return None,
    };
    Some(json!({"type":"activity","id":item["id"],"label":label,"status":item["status"]}))
}

fn approval(request: &Value, reply: &Value) -> Value {
    let allow = reply["allow"] == true;
    let content = &reply["content"];
    match request["method"].as_str() {
        Some("item/permissions/requestApproval") => json!({
            "permissions":if allow {request["params"]["permissions"].clone()} else {json!({})},
            "scope":"turn"
        }),
        Some("mcpServer/elicitation/request") => json!({
            "action":if allow {"accept"} else {"decline"},
            "content":if allow {content} else {&Value::Null}, "_meta":null
        }),
        Some("item/tool/requestUserInput") => {
            json!({"answers":if allow {content.clone()} else {json!({})}})
        }
        _ => json!({"decision": if allow {"accept"} else {"decline"}}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_share_metadata_but_only_the_owner_sees_turn_events() {
        let (first, mut inbox) = mpsc::channel(8);
        let (second, mut other) = mpsc::channel(8);
        let mut events = Events::default();
        events.attach(first.clone());
        let ready = json!({"type":"ready","workspace":"alpha"});
        events.emit(ready.clone()).unwrap();
        events.attach(second);
        assert_eq!(inbox.try_recv().unwrap(), ready);
        assert_eq!(other.try_recv().unwrap(), ready);
        events.owner = Some(first);
        for kind in ["request", "activity", "done"] {
            events.emit(json!({"type":kind})).unwrap();
            assert_eq!(inbox.try_recv().unwrap()["type"], kind);
            assert!(other.try_recv().is_err());
        }
        assert!(events.owner.is_none());
    }

    #[test]
    fn approval_is_explicit_and_never_persistent() {
        let command = json!({"method":"item/commandExecution/requestApproval"});
        assert_eq!(
            approval(&command, &json!({})),
            json!({"decision":"decline"})
        );
        assert_eq!(
            approval(&command, &json!({"allow":true})),
            json!({"decision":"accept"})
        );
        let permissions = json!({"network":{"enabled":true}});
        let request = json!({"method":"item/permissions/requestApproval","params":{"permissions":permissions}});
        assert_eq!(
            approval(&request, &json!({"allow":false})),
            json!({"permissions":{},"scope":"turn"})
        );
        assert_eq!(
            approval(&request, &json!({"allow":true})),
            json!({"permissions":permissions,"scope":"turn"})
        );
    }

    #[test]
    fn declined_mcp_form_drops_content() {
        let request = json!({"method":"mcpServer/elicitation/request"});
        let reply = json!({"content":{"name":"sample"}});
        let declined = approval(&request, &reply);
        assert_eq!(declined["action"], "decline");
        assert!(declined["content"].is_null());
        let accepted = approval(&request, &json!({"allow":true,"content":reply["content"]}));
        assert_eq!(accepted["content"], reply["content"]);
    }

    #[test]
    fn mcp_activity_reports_tool_identity_without_arguments_or_raw_output() {
        let item = json!({"type":"mcpToolCall","id":"abc","server":"demo","tool":"read",
            "status":"completed","arguments":{"key":"secret"},"result":"private"});
        assert_eq!(
            activity(&item),
            Some(json!({"type":"activity","id":"abc","label":"demo / read","status":"completed"}))
        );
    }
}
