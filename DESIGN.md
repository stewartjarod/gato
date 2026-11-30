# Gato design

How a change to Gato should behave. README.md is the user guide; AGENTS.md is the contributor and
agent guide. Honour these rules. If a change breaks one, say so in the PR and ask first.

## Picture

- Chrome (frames, text, buttons, icons) comes from `qs.Commons` tokens, so it follows the Omarchy theme.
- Data colours come from the data's own palette, not from theme tokens. Mark each such line
  `// theme-ok: data palette from <source>` (see AGENTS.md).
- Keep it quiet: the content is what the eye should find. Decoration that carries no information goes.

## Data and freshness

- [ ] Show the age of anything that can go stale, and the absolute time it was observed, not only "5 min ago".
- [ ] Mark stale, offline and cached data. Never present old data as live.
- [ ] Name what a filter hides, with a count or a note in the UI.

## Settings and state

- [ ] Deliberate settings are declared in `manifest.json` (`barWidget.schema`). The UI never rewrites them
      because the user did something else.
- [ ] Session memory (last view, last selection) goes to `~/.local/state/gato/state.json`, written atomically.
- [ ] Write down the precedence when a value can come from several places, for example:
      explicit setting, then remembered state, then a system value, then a prompt.
- [ ] Read other tools' settings if you need them. Never write them.

## Network and privacy

- [ ] Network access happens only on an explicit user action, or on a documented polling interval.
- [ ] Name the host, what is sent, and when, in the README's Privacy section.
- [ ] Every request is bounded: a timeout, and one request per click rather than a retry loop.
- [ ] No background tracking, and no credentials in files, command lines or logs.

## Loading and empty states

- [ ] Reserve space while empty. No spinner that resizes the bar or popover.
- [ ] Keep the previous good data on screen while a replacement loads.
- [ ] Popovers have a fixed size. Do not bind it to the loaded content.

## Scope

- Keep the feature set small. Prefer the shell's own mechanisms (`qs.Ui`, `omarchy` commands) over a parallel one.
- A visual question is settled by changing the running shell and looking at it (a capture), not by argument.

## Decisions

Record a decision here when it overrides one of the rules above, with the date and the reason.

| Date | Decision | Why |
|---|---|---|
| 2026-10-29 | The full app's overlay uses `WlrKeyboardFocus.OnDemand`, not `Exclusive` (Monitor Manager uses Exclusive). | An Exclusive layer-shell overlay takes every key from every other app while it is open. OnDemand still gets the keys the overlay needs (it is focused on map and by click), and Esc and click-outside close it. AGENTS.md bans exclusive overlays. |
| 2026-10-29 | Key Lights tray helper dropped. Gato's bar icon is always shown. | The Python D-Bus tray helper of the Key Lights plugin duplicated the bar icon. One always-present icon, with degraded state shown in its tint and tooltip, is simpler and cannot disagree with the shell. |
| 2026-10-29 | Camera in-use tracking is event-driven (inotify open/close on `/dev/video*`), not polled. | A poll misses any open shorter than its interval. inotify reports every open and close, so the bar dot is accurate without a timer. The Camera tab still polls while open, per SPEC. |
| 2026-10-29 | Prompter Screen off reconciles on every monitor change, not only on `configreloaded`. | Hyprland 0.56 emits no `configreloaded` event, so that trigger cannot be relied on. Reconciling the saved Screen-off flag against `monitors all` on every monitor change works on this Hyprland and any later one. |
| 2026-10-29 | The deck daemon is a systemd user unit, not a child of the shell, so the deck survives shell restarts. | A child of the shell dies with it, and every shell restart would drop the deck. As a user unit it keeps rendering and running actions; the shell only edits the config and asks for take-over and hand-back. |
| 2026-10-29 | Stream Deck lock detection polls `hyprctl monitors` for the `LOCK` blocker every 2 s, not logind. | Omarchy locks through its own shell (`ext-session-lock`), which logind never sees, so a logind `Lock` signal would never fire. The check mirrors `omarchy-hyprland-session-locked`. |
