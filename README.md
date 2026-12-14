# Conduit

A unified Rust Terminal UI (TUI) for controlling **Antigravity (`agy`)**, **Codex**, and **OpenCode** from a single interface—with seamless in-session model/provider switching, automatic context handoff, rate-limit failover, and sync-friendly session persistence.

## Features

- **Unified Control Plane**: Drive `agy`, `codex`, and `opencode` from one `ratatui` interface with streaming output and cancellable runs (`Esc` / `Ctrl+C`).
- **In-Session Provider & Model Switching**: Switch between Antigravity, Codex, and OpenCode—or change models on the fly—without closing the app (`Ctrl+P` or `/switch`).
  - **Antigravity**: Discovers models via `agy models`.
  - **Codex**: Discovers visible models from `~/.codex/models_cache.json`.
  - **OpenCode**: Discovers models via `opencode models`.
- **Context Preservation on Switch**:
  - **Same provider**: Resumes using the provider's native session/conversation ID (`--conversation`, `codex exec resume`, `-s`).
  - **Cross-provider handoff**: Automatically builds a compact `[CONDUIT CONTEXT HANDOFF]` packet containing the original goal, condensed earlier turns, recent turns verbatim, and live `git status` / `git diff --stat` workspace state.
- **Rate-Limit Detection & Failover**: Detects 429 / quota / usage-limit errors, puts the limited provider on a 5-minute cooldown, and offers one-keystroke (`Enter`) or automatic (`/autofailover`) continuation on the next available provider with full context handoff.
- **Auto-Resume per Project**: Opening `conduit` in a directory automatically resumes the most recent non-empty session for that workspace (or start fresh with `/new`).
- **Cross-Device Sync (Laptop ↔ Desktop)**:
  - Stores each session as an append-only JSONL file in `~/.conduit/sessions/` (override with `CONDUIT_SESSIONS_DIR` or `--sessions-dir`) for conflict-safe syncing with **Syncthing**, **OneDrive**, or **Dropbox**.
  - Optional Git-backed sync via `/sync` (`Ctrl+Y`) if the sessions directory is a Git repository.
- **TUI Ergonomics**:
  - Slash-command autocomplete popup when typing `/` (`Tab` to complete, `Up`/`Down` to select).
  - Mouse-wheel and keyboard scrolling with a vertical scrollbar.
  - Drag-to-select & auto-copy to system clipboard (`arboard`), plus `/copy` for the last reply.

## Prerequisites

- **Rust** (`rustc` & `cargo`)
- One or more supported agent CLIs installed and authenticated:
  - **Antigravity**: `agy`
  - **Codex**: `codex`
  - **OpenCode**: `opencode`

## Installation

```powershell
cargo install --path .
```

This installs `conduit` into your Cargo bin directory (`~/.cargo/bin`).

## Usage

Run in your current project directory:

```powershell
conduit
```

Or specify options:

```powershell
conduit --dir C:\path\to\project --provider codex --model gpt-6-luna --sessions-dir C:\Users\you\Syncthing\conduit-sessions
```

### CLI Flags

| Flag | Description |
| --- | --- |
| `--dir`, `-C <PATH>` | Target workspace directory (defaults to current directory) |
| `--provider`, `-p <NAME>` | Initial provider: `agy` / `antigravity`, `codex`, or `opencode` |
| `--model`, `-m <ID>` | Initial model ID |
| `--sessions-dir <PATH>` | Custom directory for JSONL session files (also `CONDUIT_SESSIONS_DIR`) |

## Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| `Enter` | Send prompt / run command |
| `Ctrl+P` | Open provider & model switcher (`Tab` switches provider, `Ctrl+Enter` uses custom model text) |
| `Ctrl+N` | Quick-cycle to the next provider |
| `Ctrl+S` | Open session picker to resume any saved/synced session |
| `Ctrl+Y` | Run Git session sync (`/sync`) |
| `Esc` | Cancel the currently running agent turn |
| `Ctrl+C` | Copy selected text (if any), cancel running turn, or quit |
| `Ctrl+Q` | Quit Conduit |
| `PageUp` / `PageDown` / Mouse Wheel | Scroll conversation |
| `Ctrl+Up` / `Ctrl+Down` | Scroll 2 lines (also `Up`/`Down` when prompt is empty) |
| `Ctrl+Home` / `Ctrl+End` | Jump to top / bottom of conversation |
| Mouse Drag | Select chat text and copy to clipboard on release |

## Slash Commands

- `/switch` — Open provider & model switcher
- `/model <id>` — Switch model on the active provider
- `/provider <agy|codex|opencode>` — Switch active provider
- `/sessions` — Open saved sessions picker
- `/new` — Start a new session
- `/sync` — Sync sessions via Git (or display the sessions directory path)
- `/autofailover` — Toggle automatic failover when a provider hits a rate limit
- `/copy` — Copy selected text or the last assistant response
- `/help` — Show commands and shortcuts
- `/quit` — Exit Conduit

## Project Structure

- `src/main.rs` — CLI parsing, terminal lifecycle, and keyboard/mouse event loop
- `src/app.rs` — Application state, slash commands, stream handling, and failover logic
- `src/ui.rs` — `ratatui` rendering (timeline, scrollbar, selection highlight, modals, autocomplete)
- `src/types.rs` — Core domain types (`ProviderKind`, `Session`, `ChatMessage`, `StreamEvent`)
- `src/store.rs` — Append-only JSONL `SessionStore` and Git sync helper
- `src/handoff.rs` — Cross-provider context handoff builder and rate-limit detector
- `src/providers/` — Subprocess adapters for `agy`, `codex`, and `opencode`

## Development

```powershell
cargo test
cargo build --release
```
