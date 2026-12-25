# LLM Usage

A tray app that shows how much of your AI coding plans you have used, when each limit resets, and
where your tokens went. It covers agents you use from a desktop app, a CLI or an editor.

- **Limits**: every session, weekly and per-model limit, its reset time, and a warning when your
  current pace would run out first. Notifies you at 30% and 10% left.
- **Usage**: tokens per day, split by agent, by where you ran it (desktop, CLI, VS Code and so on)
  and by model, plus your time worked with agents.
- **Time worked** comes only from your agents' model calls, so a computer left on with nothing
  running adds none. A pause of more than 10 minutes counts for nothing, and agents running at the
  same time count once.
- **Lifetime**: the same for everything collected so far, with your total time worked, busiest day and daily average.
  **Share as image** turns it into a picture to copy or save. It holds totals, agent names and your
  top model, nothing else.

The tray icon fills up with your most used limit. Click it to open the panel.

<p>
  <img src="docs/screenshots/limits.png" width="32%" alt="Limits tab: session and weekly limits for Claude, Codex and Antigravity, with reset times">
  <img src="docs/screenshots/usage.png" width="32%" alt="Usage tab: tokens over 7 days, stacked by agent">
  <img src="docs/screenshots/lifetime.png" width="32%" alt="Lifetime tab: total tokens, daily chart, busiest day and daily average">
</p>
<p>
  <img src="docs/screenshots/share.png" width="32%" alt="Share as image: preview with Copy image and Save to Downloads buttons">
  <img src="docs/screenshots/settings.png" width="32%" alt="Settings: start at sign-in, low limit alerts, and show what is left">
</p>

## Install

**Windows only for now. Linux and macOS are coming soon.**

Download the setup file from the [latest release](https://github.com/d22dev/LLMUsage/releases/latest)
and run it.

The app is not code signed, so Windows may show a security prompt such as "Windows protected your
PC" with an unknown publisher. If it does, choose **More info**, then **Run anyway**.

To check your download first, run this in PowerShell and compare the result with the SHA-256 hash
listed on the release:

```powershell
Get-FileHash .\LLM-Usage_0.2.0_x64-setup.exe
```

## Supported agents

| Agent | Live limits | Token history | Tested with |
|---|---|---|---|
| Claude (Code, Desktop) | Yes | Yes | Real account and logs |
| Codex (CLI, desktop) | Yes | Yes | Real account and logs |
| Antigravity | Yes, needs the `agy` CLI | Yes | Real account and logs |
| OpenCode | No plan limits | Yes | Real logs |
| Gemini CLI | No | Yes | Sample files only |
| GitHub Copilot | Yes | CLI sessions | Sample files only |
| Cursor | Yes | No | Sample files only |

Things to know:

- Chats in the Claude, ChatGPT and Gemini apps or websites count towards the limits shown, where the
  plan shares them, but those apps keep no token counts on disk, so they are not in the history.
- OpenCode does not record whether a call came from its CLI or its desktop app.
- Agents running inside WSL are not read.

## Privacy

Agent files are only read, never changed. Limits come from each provider's own service, using the
sign-in that agent already has on this computer. The app never renews a sign-in, because that could
sign you out of the agent; when one expires, the panel asks you to use the agent once.

Collected usage stays in `%APPDATA%\app.llmusage.desktop\usage.db`, and is kept after an agent
deletes its own logs. There is no telemetry.

The usage services for Claude, Codex, Cursor and Copilot are not documented for outside use and can
change without notice. If one stops working, the panel says so and keeps the last reading.

## Build

Needs [Node.js](https://nodejs.org), [Rust](https://rustup.rs) and the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your system.

```sh
npm install
npx tauri dev                  # run it
npx tauri build                # installer, in src-tauri/target/release/bundle
cargo test                     # in src-tauri
cargo run --example dump -- test.db --limits   # in src-tauri: print everything it can collect
```

## Layout

- `src-tauri/src/history/`: one file per agent, turning its logs into token events.
- `src-tauri/src/limits/`: one file per agent, reading its live limits.
- `src-tauri/src/worker.rs`: reads logs every minute and limits every five.
- `src/`: the panel.

To add an agent, add its file to one or both folders, call it from that folder's `mod.rs`, add it to
`PROVIDERS` in `src-tauri/src/lib.rs`, and give it a color in `src/style.css`.

## Linux and macOS

Coming soon. Only Windows is supported right now. The code is shared and the bundle targets are set,
but neither has been built or run yet. Known work:

- **macOS**: Claude Code keeps its sign-in in the Keychain, which is not read yet.
- **Linux**: tray icons send no click events, so the panel opens from the tray menu.

## Credits

[OpenUsage](https://github.com/robinebers/openusage) and
[ccusage](https://github.com/ryoppippi/ccusage), both MIT licensed, were references for several
agents' file formats and usage services.
