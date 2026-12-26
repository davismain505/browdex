# Develop Browdex from inside Browdex

The first end-to-end milestone is a Codex turn that edits Browdex, runs `browdex ctl reload`, and finishes on the old app. The replacement serves the same URL and shows the saved answer, even if the user closed the browser before the build finished.

## Process boundaries

```text
Browser ── HTTP / WebSocket ──► Tailscale listener and supervisor
                                         ▲            │
browdex / browdex ctl ── local IPC ──────┘            │ private Unix socket
                                                      ▼
                                                Browdex app
                                                  ├─ project A worker ── codex app-server
                                                  └─ project B worker ── codex app-server
```

The supervisor owns the stable address, authentication, local CLI sockets, and app process lifecycle. The app owns the routes, assets, registered projects, chat protocol, and durable turn state. Each project worker runs inside its app generation and manages a Codex child with the project directory as its working directory. Browsers can subscribe, disconnect, and reattach. Worker migration between generations is outside this milestone.

## 1. Give each project ownership of its turns

- Start in `src/codex.rs` and `src/projects.rs`. Today the submitting socket receives turn events, its disconnect requests an interrupt, and losing the last client can shut down the worker. Separate subscriber lifetime from turn lifetime. Keep a worker with unfinished work alive even with zero subscribers. Reclaim it once idle. Preserve explicit Stop and one active turn per project across all clients.
- Give a submitted turn a stable client-generated ID before sending it. Store its project, chat, parent turn and section, question, and status before acknowledging acceptance. A retry with the same ID must resolve to the original turn. Store the validated answer or terminal error before publishing completion or reporting the app drained. If persistence fails, surface the failure and keep the graceful handoff pending.
- Use a private app-owned store under the Browdex state directory, scoped to the server instance and canonical project path. Retain enough chat and branch context to render a detached answer in the right place from a fresh browser. Record only the activity summaries already exposed by the UI. On recovery from an unexpected app exit, mark orphaned work interrupted and keep committed answers. Never automatically resubmit a command that may already have edited files.
- Keep an outstanding Codex approval in the worker while the browser is away. An authorized browser reopening the project can see the outstanding request and respond. Accept a decision once for the matching live turn and request. Resolve the prompt in all subscribers and reject stale responses. Disconnecting grants no permission.

## 2. Make reconnect a normal browser operation

- Extend the project session protocol with a coherent snapshot and subsequent updates. Subscribe without a gap between the snapshot and new events. Reconnect by canonical project path, then reconcile chats, turn IDs, terminal results, and pending approvals. Repeated reconnects must produce one answer in the original branch.
- Update `web/app.js` to render server-owned turns and restore pending approval dialogs. Keep view state such as the selected project, draft, and reply target across a page reload. A project switch in the sidebar and closing the last browser tab should both leave work running.
- Preserve existing per-tab session-storage chats. When continuing an older chat, carry its existing IDs and required branch history into the server store so detached replies have their parents. Make import idempotent. Update chat deletion, Clear history, and the README’s privacy text to describe which records are now stored on the server and what deletion removes.
- Verify this milestone with the current single-process server before extracting the supervisor. A fresh browser session with empty session storage must be able to find a completed answer or an outstanding approval.

## 3. Put a stable supervisor in front of the app

- Extract the listener and access checks from `src/main.rs`, reusing `src/tailscale.rs`. Preserve the bound Tailscale address, same-login check on the actual TCP peer, rejection of tagged peers and failed lookups, and exact Host validation. Require a matching Origin for every WebSocket upgrade and validate any Origin on ordinary HTTP. Apply these checks independently of URL paths.
- Proxy HTTP and WebSocket traffic to the active app over an owner-private Unix socket. Give every candidate a fresh socket and an immutable executable for that build. Use a private lifecycle channel for ready, begin drain, drained, and shutdown. The supervisor has no project IDs, approval messages, browser assets, or UI route table.
- Preserve the existing CLI startup and folder-registration behavior in `src/ipc.rs`, including canonical-path deduplication, port selection, and the URL returned to the caller. The supervisor forwards registration to the serving app. Persist registered paths in the app store and refresh the candidate’s registry at promotion so a folder added during the build is retained. Preserve the existing single-process startup on platforms without Unix sockets.

## 4. Implement the reload command and handoff

1. Add `browdex ctl reload` as the default spelling of `browdex ctl reload --after-turn`. Support `browdex ctl reload --now` and the existing port selection convention. Send the request over private local IPC and return as soon as the supervisor accepts it. Report build, startup, and handoff outcomes in the supervisor terminal. Serialize reload operations so overlapping requests cannot promote an older build over a newer one.
2. In development mode, build the Browdex checkout selected at startup, even when the command is invoked from another registered project. Keep the current app serving throughout the build. Start the successful candidate in standby and require readiness before asking the current app to drain. A failed build or startup leaves the current app accepting turns.
3. For the default handoff, keep new and reconnecting browsers routed to the old app while it drains. The old app atomically closes admission for new turns across all projects and finishes every accepted turn, including turns waiting for approval. Allow reattachment, approval responses, and Stop throughout. Show a brief update-pending state to users who try to start work. This ordering lets a returning user resolve an old approval at the same URL and prevents two generations from starting work in one project.
4. Once terminal results are committed, the old app reports drained. Activate the candidate against the final committed state, switch routing, then have the old app notify connected browsers to refresh and close its connections. Retire the old workers and process. No browser acknowledgement gates promotion. If the candidate fails before the switch, restore admission on the old app and surface the error. Keep standby startup compatible with the serving app’s store.
5. For `--now`, still require a ready candidate. Close admission, interrupt outstanding turns, invalidate their pending approvals, record interrupted outcomes, and reap the old children before admitting replacement turns. Use a bounded shutdown for unresponsive children. Surface the interrupted status on reconnect. Previously committed answers and file edits survive.

## 5. Shorten the frontend edit loop

Add opt-in development asset serving from the checkout’s `web/` directory. Keep release assets embedded. Watch the existing asset set and send change notices from the app over its authenticated project-directory WebSocket. Swap CSS in place. For HTML or JavaScript, save the browser’s draft and reply target, reload the same URL, and reattach through the snapshot protocol. An asset refresh during an approval must restore that same request. This step can ship after reconnect works, independently of Rust build supervision.

## Acceptance checks

- Extend `tests/fixtures/mock-codex.cjs` and `tests/projects.browser.mjs` with a controllable long turn and approval. Close the only browser, finish the turn, then open a fresh session and find its answer exactly once. Repeat with an approval outstanding, reconnect two browsers, and verify only one decision reaches Codex.
- Run turns in two projects. Request the default reload from inside one turn and verify the command returns while that turn is still active. Close its tab. Reopen the other project during drain and resolve its approval. Verify promotion waits for both saved results, the URL stays stable, and both chats and registered paths are recoverable.
- Exercise a broken build, a candidate that exits before readiness, overlapping reload requests, registration during handoff, and forced reload during an approval. Check continued service after failure, one worker per active project, and cleanup of retired children and sockets. Verify a CSS change and a JavaScript change while a turn is running.
- Retain the current Host, Origin, and Tailscale authorization tests. Exercise an upgrade on an unfamiliar route to check that the proxy enforces the same rules there. Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`, and `node --test tests/context.test.mjs`. Run the browser suite using the prerequisites in README.md.
- Update README.md with the tested development commands, reload timing, approval recovery, and history retention. Reconcile the older reload notes in TODO.md as part of implementation. This plan supersedes their browser-owned completion rule.
