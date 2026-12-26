mod codex;
mod events;
#[cfg(unix)]
mod ipc;
mod projects;
mod response;
mod store;
mod tailscale;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use anyhow::Result;
use axum::{
    Router,
    extract::{ConnectInfo, Path, Request, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use clap::Parser;
use tokio::net::TcpListener;

/// Start a Browdex web UI or register folders with the UI on this port.
#[derive(Parser)]
#[command(version)]
struct Options {
    /// TCP port (0 selects an available port)
    #[arg(long, default_value_t = 7878)]
    port: u16,
    /// Print the Tailscale URL without opening a browser
    #[arg(long)]
    no_open: bool,
    /// Project folders to register with the web UI (defaults to the current folder)
    #[arg(value_name = "FOLDER")]
    folders: Vec<PathBuf>,
}

#[derive(Clone)]
struct Server {
    registry: projects::Registry,
    port: u16,
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let folders = if options.folders.is_empty() {
        vec![std::env::current_dir()?]
    } else {
        projects::canonical_folders(&options.folders)?
    };
    #[cfg(unix)]
    if ipc::join(options.port, &folders).await? {
        return Ok(());
    }

    let (ip, login) = tailscale::local_identity().await?;
    let listener = TcpListener::bind((ip, options.port)).await?;
    let port = listener.local_addr()?.port();
    let registry = projects::Registry::new(store::Store::open(
        store::state_dir()?.join(format!("history-{port}.json")),
    )?)?;
    registry.register(&folders)?;
    let host = if port == 80 {
        ip.to_string()
    } else {
        format!("{ip}:{port}")
    };
    let url = format!("http://{host}/");
    #[cfg(unix)]
    let _registration = ipc::listen(port, registry.clone(), url.clone())?;
    println!("Browdex  {url}");
    println!("Tailscale access limited to {login}. Press Ctrl+C to stop.");

    let app = Router::new()
        .route("/", get(async || Html(include_str!("../web/index.html"))))
        .route(
            "/style.css",
            asset("text/css", include_str!("../web/style.css")),
        )
        .route(
            "/favicon.svg",
            asset("image/svg+xml", include_str!("../web/favicon.svg")),
        )
        .route(
            "/app.js",
            asset("text/javascript", include_str!("../web/app.js")),
        )
        .route(
            "/context.js",
            asset("text/javascript", include_str!("../web/context.js")),
        )
        .route("/projects", get(|state, ws| session(state, ws, None)))
        .route(
            "/session/{id}",
            get(|state, ws, Path(id): Path<String>| session(state, ws, Some(id))),
        )
        .with_state(Server { registry, port })
        .layer(middleware::from_fn_with_state(
            Arc::new(Access { host, login }),
            authorize,
        ));

    if !options.no_open
        && let Err(error) = webbrowser::open(&url)
    {
        eprintln!("Could not open the browser ({error}). Open the link above.");
    }
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => (),
                _ = tokio::signal::ctrl_c() => (),
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn asset(mime: &'static str, body: &'static str) -> axum::routing::MethodRouter<Server> {
    get(move || async move { ([(header::CONTENT_TYPE, mime)], body) })
}

struct Access {
    host: String,
    login: String,
}

impl Access {
    fn allows_user(&self, lookup: Result<String>) -> bool {
        lookup.is_ok_and(|login| login == self.login)
    }

    fn valid_origin(&self, headers: &HeaderMap, session: bool) -> bool {
        if !headers
            .get(header::HOST)
            .is_some_and(|host| host == &self.host)
        {
            return false;
        }
        match headers.get(header::ORIGIN) {
            Some(origin) => origin == &format!("http://{}", self.host),
            None => !session,
        }
    }
}

async fn authorize(
    State(access): State<Arc<Access>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let session = path == "/projects" || path.starts_with("/session/");
    let SocketAddr::V4(peer) = peer else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !access.valid_origin(req.headers(), session)
        || !access.allows_user(tailscale::whois(*peer.ip()).await)
    {
        return (StatusCode::FORBIDDEN, "Tailscale access denied.").into_response();
    }
    let host = &access.host;
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    headers.insert(header::CONTENT_SECURITY_POLICY, format!(
        "default-src 'self'; connect-src ws://{host}; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    ).parse().unwrap());
    res
}

async fn session(
    State(server): State<Server>,
    ws: WebSocketUpgrade,
    id: Option<String>,
) -> Response {
    ws.max_message_size(2 * 1024 * 1024)
        .on_upgrade(async move |mut ws| {
            let result = match id {
                Some(id) => match server.registry.find(&id) {
                    Some(project) => project.connect(&mut ws).await,
                    None => Err(anyhow::anyhow!(
                        "Unknown project. Reload your project list."
                    )),
                },
                None => server.registry.subscribe(&mut ws, server.port).await,
            };
            if let Err(error) = result {
                let _ = projects::send(
                    &mut ws,
                    serde_json::json!({"type":"error","message":format!("{error:#}")}),
                )
                .await;
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access() -> Access {
        Access {
            host: "100.64.0.1:7878".into(),
            login: "me@example.com".into(),
        }
    }

    #[test]
    fn require_same_tailnet_login_and_deny_failed_lookups() {
        let access = access();
        assert!(access.allows_user(Ok("me@example.com".into())));
        assert!(!access.allows_user(Ok("other@example.com".into())));
        assert!(!access.allows_user(Err(anyhow::anyhow!("lookup timed out"))));
    }

    #[test]
    fn require_exact_host_and_matching_websocket_origin() {
        let access = access();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, access.host.parse().unwrap());
        assert!(access.valid_origin(&headers, false));
        assert!(!access.valid_origin(&headers, true));
        headers.insert(header::ORIGIN, "http://100.64.0.1:7878".parse().unwrap());
        assert!(access.valid_origin(&headers, true));
        headers.insert(header::ORIGIN, "http://127.0.0.1:7878".parse().unwrap());
        assert!(!access.valid_origin(&headers, true));
        headers.insert(header::HOST, "other.example:7878".parse().unwrap());
        headers.insert(header::ORIGIN, "http://other.example:7878".parse().unwrap());
        assert!(!access.valid_origin(&headers, true));
    }
}
