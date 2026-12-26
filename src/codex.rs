use std::{collections::HashMap, path::PathBuf, process::Stdio};

use crate::{
    events::{Client, Events},
    store::{Admission, Store},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Duration, interval, timeout};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command as Process},
};

use crate::response::{Answer, INSTRUCTIONS, Prompt};

pub enum Command {
    Attach(Client),
    Input(Client, Value),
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

pub async fn run(path: PathBuf, store: Store, mut input: mpsc::Receiver<Command>) {
    while let Some(command) = input.recv().await {
        let Command::Attach(client) = command else {
            continue;
        };
        let mut events = Events::new(path.clone(), store.clone());
        events.attach(client);
        let mut force = store.force.subscribe();
        if *force.borrow() {
            continue;
        }
        let result = serve(&path, &mut input, &mut events, &mut force).await;
        if events.current.is_some() && events.terminal.is_none() {
            let reason = match &result {
                Ok(()) => "Interrupted by reload".to_owned(),
                Err(error) => format!("Interrupted. {error:#}"),
            };
            let _ = events.emit(json!({"type":"failed","interrupted":true,"message":reason}));
        }
        while events.terminal.is_some() {
            tokio::time::sleep(Duration::from_secs(1)).await;
            events.commit();
        }
        if let Err(error) = result {
            events.broadcast(json!({"type":"error","message":format!("{error:#}")}));
        }
    }
}

async fn serve(
    path: &std::path::Path,
    input: &mut mpsc::Receiver<Command>,
    events: &mut Events,
    force: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    ensure!(path.canonicalize()? == path, "Project directory changed");
    let mut child = Process::new("codex")
        .current_dir(path)
        .env("PWD", path)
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

    let mut tick = interval(Duration::from_millis(500));
    let work = async {
        loop {
            tokio::select! {
                command = input.recv() => match command {
                    Some(Command::Attach(client)) => events.attach(client),
                    Some(Command::Input(client, msg)) => {
                        session.browser(path, events, client, &mut pipe, msg).await?;
                    }
                    None => return Ok(()),
                },
                _ = tick.tick() => {
                    events.commit();
                    if events.idle() { return Ok(()); }
                },
                line = lines.next_line() => {
                    let line = line?.context("Codex exited. Check your Codex installation and configuration.")?;
                    session.receive(path, events, &mut pipe, serde_json::from_str(&line)?).await?;
                }
            }
        }
    };
    let result = tokio::select! {
        result=work => result,
        _=async {let _=force.wait_for(|forced| *forced).await;} => {
            events.invalidate();
            if session.prompt.is_some() {
                let _=timeout(Duration::from_millis(200),session.stop(&mut pipe)).await;
            }
            Ok(())
        }
    };
    let _ = timeout(Duration::from_secs(2), child.kill()).await;
    result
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
        let matches_turn = events.current.is_some()
            && msg["turnId"].as_str() == events.current.as_deref()
            && events.terminal.is_none()
            && !*events.store.force.borrow();
        let reject = |error: String| {
            let _ =
                client.try_send(json!({"type":"rejected","message":error,"turnId":msg["turnId"]}));
        };
        match msg["type"].as_str() {
            Some("ask") => {
                let Ok(prompt) = serde_json::from_value::<Prompt>(msg.clone()) else {
                    reject("Invalid question".into());
                    return Ok(());
                };
                if events.ready.is_none() {
                    reject("Wait for Codex to connect".into());
                    return Ok(());
                }
                let text = match prompt.text() {
                    Ok(text) => text,
                    Err(e) => {
                        reject(e.to_string());
                        return Ok(());
                    }
                };
                match events.store.admit(path, &msg) {
                    Ok(Admission::New) => {
                        events.current = msg["turnId"].as_str().map(str::to_owned);
                        events.publish();
                    }
                    Ok(Admission::Duplicate) => {
                        let _ = client.try_send(events.snapshot());
                        return Ok(());
                    }
                    Err(e) => {
                        reject(format!("{e:#}"));
                        return Ok(());
                    }
                }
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
            Some("delete" | "clear" | "rename") => {
                match events.store.edit(path, &msg) {
                    Ok(()) => events.publish(),
                    Err(e) => reject(format!("{e:#}")),
                }
                Ok(())
            }
            Some("stop") if matches_turn && !self.stopping => {
                events.invalidate();
                self.requests.clear();
                self.stop(pipe).await
            }
            Some("reply") if matches_turn && !self.stopping => {
                let id = &msg["id"];
                if let Some(request) = self.requests.remove(&id.to_string()) {
                    let result = approval(&request, &msg);
                    write(pipe, json!({"id":id, "result":result})).await?;
                    events.emit(json!({"type":"resolved","id":id}))?;
                } else {
                    reject("This request has already been resolved.".into());
                }
                Ok(())
            }
            Some("stop" | "reply") => {
                reject("This turn is no longer active.".into());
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
                        if self.stopping
                            || self.thread.is_none()
                            || params["threadId"].as_str() != self.thread.as_deref()
                            || (params["turnId"].is_string()
                                && self.turn.is_some()
                                && params["turnId"].as_str() != self.turn.as_deref())
                        {
                            return write(
                                pipe,
                                json!({"id":id,"error":{"code":-32602,"message":"Inactive turn"}}),
                            )
                            .await;
                        }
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
