# Future work

- Add SVG diagram rendering to chat responses alongside fixed-width text diagrams. Mermaid rendering would be a useful first step if full SVG support comes later.
- Explore a “Set aside this task for future completion” action. A user should be able to return to a deferred task, see where they left off, and continue.

## Planned reload behavior

- `browdex ctl reload` defaults to `--after-turn`. Once the replacement app is ready, each browser tab reloads after every turn it started has finished and the tab has saved the answers. This includes turns in projects other than the one selected in the sidebar. An idle browser tab can reload immediately.
- `browdex ctl reload --now` reloads browser tabs as soon as the replacement app is ready, even if that interrupts a turn.
- Both commands return when the supervisor accepts the request, so a turn can request its own deferred reload and still finish.
