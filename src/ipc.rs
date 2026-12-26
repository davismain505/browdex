// Only local CLI invocations may add folders. No directory-registration method
// is exposed on the HTTP listener.
use std::{
    fs::{self, DirBuilder},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::timeout,
};

use crate::projects::Registry;

fn socket_path(port: u16) -> Result<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".local/state")))
        .context("Cannot locate your home directory")?;
    let dir = state.join("browdex");
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "{} must be a private directory (mode 700)",
        dir.display()
    );
    // Never register projects with an older, token-based server on this port.
    Ok(dir.join(format!("tailnet-{port}.sock")))
}

async fn read(stream: &mut UnixStream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    stream.take(65537).read_to_end(&mut buf).await?;
    ensure!(buf.len() <= 65536, "IPC message too long");
    Ok(buf)
}

pub async fn join(port: u16, paths: &[PathBuf]) -> Result<bool> {
    if port == 0 {
        return Ok(false);
    }
    let mut stream = match UnixStream::connect(socket_path(port)?).await {
        Ok(stream) => stream,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    };
    stream.write_all(&serde_json::to_vec(paths)?).await?;
    stream.shutdown().await?;
    let bytes = timeout(Duration::from_secs(5), read(&mut stream)).await??;
    let response: Value = serde_json::from_slice(&bytes)?;
    if let Some(error) = response["error"].as_str() {
        bail!("{error}");
    }
    println!("Registered with the running Browdex server on port {port}.");
    println!(
        "{}",
        response["url"].as_str().context("Invalid IPC response")?
    );
    Ok(true)
}

pub struct Socket(PathBuf);

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn listen(port: u16, registry: Registry, url: String) -> Result<Socket> {
    // The caller has already acquired the TCP port. Clean up only a stale socket.
    let path = socket_path(port)?;
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            meta.file_type().is_socket()
                && matches!(std::os::unix::net::UnixStream::connect(&path),
                    Err(e) if e.kind() == ErrorKind::ConnectionRefused),
            "Cannot replace {}",
            path.display()
        );
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let registry = registry.clone();
            let url = url.clone();
            tokio::spawn(async move {
                let result = timeout(Duration::from_secs(5), async {
                    let paths: Vec<PathBuf> = serde_json::from_slice(&read(&mut stream).await?)?;
                    ensure!(
                        paths.iter().all(|p| p.is_absolute()),
                        "Expected absolute paths"
                    );
                    registry.register(&paths)
                })
                .await;
                let reply = match result {
                    Ok(Ok(())) => json!({"url":url}),
                    Ok(Err(e)) => json!({"error":format!("{e:#}")}),
                    Err(_) => return,
                };
                let _ = stream.write_all(reply.to_string().as_bytes()).await;
            });
        }
    });
    Ok(Socket(path))
}
