use std::{net::Ipv4Addr, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use tokio::{process::Command, sync::Semaphore, time::timeout};

fn cli() -> &'static str {
    const MAC_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
    if cfg!(target_os = "macos") && Path::new(MAC_APP).is_file() {
        MAC_APP
    } else {
        "tailscale"
    }
}

async fn run(args: &[&str]) -> Result<Vec<u8>> {
    // Bound concurrent CLI processes even when an unauthenticated peer floods the server.
    static LOOKUPS: Semaphore = Semaphore::const_new(16);
    let _permit = LOOKUPS
        .try_acquire()
        .context("Too many Tailscale lookups")?;
    let output = timeout(
        Duration::from_secs(3),
        Command::new(cli()).args(args).kill_on_drop(true).output(),
    )
    .await
    .context("Tailscale lookup timed out")?
    .context("Could not run the Tailscale CLI")?;
    ensure!(
        output.status.success(),
        "Tailscale {} failed. Check that Tailscale is connected.",
        args[0]
    );
    Ok(output.stdout)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Identity {
    node: Node,
    user_profile: UserProfile,
}

#[derive(Deserialize)]
struct Node {
    #[serde(rename = "Tags")]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct UserProfile {
    #[serde(rename = "LoginName")]
    login_name: String,
}

fn login(data: &[u8]) -> Result<String> {
    let identity: Identity = serde_json::from_slice(data)?;
    ensure!(
        identity.node.tags.unwrap_or_default().is_empty(),
        "Expected a user-owned Tailscale device"
    );
    let name = identity.user_profile.login_name;
    ensure!(!name.trim().is_empty(), "Missing Tailscale login");
    Ok(name)
}

pub async fn whois(ip: Ipv4Addr) -> Result<String> {
    ensure!(
        matches!(ip.octets(), [100, 64..=127, _, _]),
        "Expected a Tailscale IPv4 address"
    );
    login(&run(&["whois", "--json", &ip.to_string()]).await?)
}

pub async fn local_identity() -> Result<(Ipv4Addr, String)> {
    let output = run(&["ip", "-4"]).await?;
    let ip = std::str::from_utf8(&output)?
        .trim()
        .parse()
        .context("Expected one Tailscale IPv4 address")?;
    let login = whois(ip)
        .await
        .context("Cannot identify this device's Tailscale user")?;
    Ok((ip, login))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_an_untagged_device_with_a_login() {
        assert_eq!(
            login(br#"{"Node":{},"UserProfile":{"LoginName":"me@example.com"}}"#).unwrap(),
            "me@example.com"
        );
        for json in [
            "bad json",
            r#"{"Node":{},"UserProfile":null}"#,
            r#"{"Node":{},"UserProfile":{"LoginName":" "}}"#,
            r#"{"Node":{"Tags":["tag:server"]},"UserProfile":{"LoginName":"me@example.com"}}"#,
        ] {
            assert!(login(json.as_bytes()).is_err());
        }
    }
}
