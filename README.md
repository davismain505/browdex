# Browdex

Browdex opens Codex in your browser over Tailscale. Click a section of an answer, ask a follow-up, and read the reply directly below that section. Every reply can branch again.

## Run

Install a recent Rust toolchain, the Codex CLI and Tailscale. Connect Tailscale with your user account. Browdex uses the Tailscale app in /Applications on macOS or the `tailscale` CLI on your PATH. Check that `codex login status` reports a signed-in account. From this repository, run

```sh
cargo install --path . --locked
browdex
```

Run `browdex` from the directory you want Codex to work in. It opens your default browser at the host’s Tailscale IPv4 address on port 7878. Keep the terminal running and press Ctrl+C to stop the server.

- `browdex --no-open` prints the Tailscale URL without launching a browser.
- `browdex --port 0` picks an available port. You can also supply a specific port.
- `cargo run --locked` runs directly from this source tree.

The binary embeds its web assets. Rebuild after editing them. Node is only needed to run the JavaScript tests.

## Multiple projects in one UI

Start Browdex in one project and leave it running. On macOS or Linux, run `browdex` in another folder in a second terminal. The second invocation registers the folder, prints the existing URL, and exits. The sidebar updates immediately. Select any project to start working there.

You can also pass one or more folders together. For example, to start a network server for two folders and later add a third from another terminal, use

```sh
# First terminal
browdex --port 7879 --no-open ~/projects/api ~/projects/web

# Second terminal
browdex --port 7879 ~/projects/docs
```

- Use the **same port** for every registration. Port 0 always starts a new server.
- The local CLI sends canonical paths to a private Unix socket under `$XDG_STATE_HOME/browdex` or `~/.local/state/browdex`. Registering the same directory twice, including through a symlink, creates one entry. On non-Unix systems supply the full list at startup.
- The browser can select registered projects only. The authorized Tailscale user can access **all projects on that server**, including folders added later. Registrations last until the server stops.
- Each project starts a separate Codex process when opened. It uses that folder as its working directory and communicates with Browdex over standard input and output. Tabs share a project's worker, which exits after the last tab connected to it closes. These processes use the same OS account and inherit the web server's environment.
- Projects can work concurrently. A project accepts one turn at a time across tabs. Only the initiating tab receives the answer and approval requests. Sidebar dots indicate work in progress (purple), input needed (amber), a new answer (green), or a disconnected worker (red).

## Tailscale access

Open the printed URL on this computer or another device signed in to the same Tailscale account. The URL has no secret token. Your tailnet policy must allow the device to reach the server port.

At startup Browdex uses `tailscale ip -4` to select its only listening address and [`tailscale whois --json`](https://tailscale.com/docs/reference/tailscale-cli#whois) to identify the host’s owner. Each HTTP request and WebSocket upgrade must come from an untagged device with that same Tailscale login. Browdex checks the TCP peer address and denies access if the lookup fails or takes more than three seconds. The server uses HTTP over the Tailscale connection. Connect directly, since a proxy could make other clients appear to be the proxy’s owner.

Stop previous versions before upgrading and remove `--bind` from launch commands. Restart Browdex if the host changes Tailscale accounts or addresses. Existing WebSockets authenticate when they connect, so stop the server to end active sessions.

## Try it

Ask “Explain this project’s entry point, data model, and tests in separate sections.” Click **Reply** on the tests section and ask “Which edge cases are missing?” Click the reply count to fold or expand the branch. Escape or the × next to the selected heading cancels a reply before sending.

Enter sends a message. Shift+Enter inserts a line break. Choose a folder under **Projects**. Click the chat title at the top to switch between that project’s chats. Use **New chat** or Cmd/Ctrl+K to start a fresh chat in the selected project. A question sent from Getting started without selecting a section opens a new chat.

Use **MCP servers** to inspect tools available from your Codex configuration. Ask Codex to use a tool by name. Expand the tool count on a response to see commands, tool names, and their status. The **Stop** button interrupts a turn. It cannot undo actions already taken.

## Permissions and privacy

- Browdex launches a local [Codex app server](https://developers.openai.com/codex/app-server/) over standard input and output. It uses your Codex account, configured provider, workspace, and MCP setup. Prompts and relevant context go to the model provider. Tool calls can contact other services.
- Commands start in **Read only** mode. Choose **Workspace write** to allow workspace edits. Browdex requests on-demand approvals and shows prompts from Codex for review. MCP tools can have independent permissions and may change external data in either mode.
- Anyone using a device signed in to your Tailscale account with network access to Browdex can exercise your Codex permissions.
- Chat history and command labels are kept in browser session storage per workspace. They survive reloads and normally disappear when the tab closes. Use **Settings → Clear history** to remove the current workspace’s chats from that tab. This does not clear provider or tool logs.

## How a response works

Each question starts an ephemeral Codex thread. A main-chat question includes completed main-chat turns. A section reply includes only the questions and selected sections along its path, oldest first. Other branches, raw tool transcripts, and unrelated sections are excluded. Workspace changes are still shared. Each outgoing request is limited to 2 MiB.

Rust generates the per-turn JSON schema from the types in [src/response.rs](src/response.rs) and validates the completed answer. For example, a response could be

```json
{
  "sections": [
    {
      "heading": "Running the tests",
      "blocks": [
        {"paragraph": "Run the Rust tests from the repository root."},
        {"language": "sh", "code": "cargo test"}
      ]
    }
  ]
}
```

Blocks support paragraphs, bullet lists, code, tables, and HTTP(S) links. Browdex constructs DOM elements and inserts model text as text. Invalid answers show an error with an option to edit and retry. Tool activity appears during the turn, and the answer appears after validation.

## Development checks

Tested with Codex CLI 0.180.0. The app-server protocol can vary across versions. Use a recent Node release (22.7+ or 24+) for the branch tests.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node --test tests/context.test.mjs
```


The optional browser test uses your active Tailscale connection, headless Google Chrome and a temporary Codex stand-in. It checks Tailscale access, origin rejection, composer settings, registering a second project, concurrent answers, per-project drafts and chat history, worker reuse, approval routing, interruption, and mobile switching. Run from the repository root on macOS or Linux.

```sh
cargo build --locked
npm install --prefix target/browser playwright-core
node tests/projects.browser.mjs
```
