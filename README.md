# Tentakit

A keyboard-first developer toolkit that runs as both a CLI and a desktop UI from
one binary. The UI is an editor-first scratchpad: paste or type into a tabbed
buffer, and Tentakit detects what the text is (a JWT, some JSON, a URL, a
timestamp…) and offers the matching tool one keypress away. Tools also live
behind a ⌘K command palette. The desktop app stays resident in the system tray
and is summoned Spotlight-style with a global hotkey, so paste-and-go is
instant. Every tool is a pure function in a UI-agnostic core crate, so the CLI
and the UI run exactly the same code.

## Features

- **8 tools** across four categories:
  - Encode / Decode — `base64`, `jwt.decode`, `url`
  - Format / Validate — `json.format`
  - Generate — `hash`, `uuid.generate`
  - Text / Data — `case.convert`, `time.convert`
- **Auto-detection** — pasted text is sniffed by local heuristics (no network),
  and the likely actions surface as suggestion chips above the editor.
- **Tabs with persistence** — multiple scratch buffers; content, order, and the
  active tab are autosaved and restored on next launch.
- **Command palette** — ⌘K to search every tool; detected tools are suggested
  first.
- **Summon hotkey** — ⌥Space shows/hides the window from anywhere.
- **System tray** — the process stays resident; left-click or the tray menu
  toggles the window, and Quit exits.
- **CLI parity** — anything the UI can do is scriptable and reads stdin, so tools
  compose in a pipe.
- **Light and dark** — follows the OS by default, or pin one.

## Build and run

```sh
cargo build --release
```

The binary is `target/release/tentakit`.

```sh
# Launch the UI (also summoned by ⌥Space once resident)
tentakit
tentakit ui

# List every tool by category
tentakit list

# Run a tool; input is the argument or piped stdin
tentakit run jwt.decode "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig"
echo '{"b":2,"a":1}' | tentakit run json.format
tentakit run base64 -p mode=decode aGVsbG8=
tentakit run hash "hello" -p algorithm=sha256
tentakit run uuid.generate -p version=v7 -p count=3
pbpaste | tentakit run url            # -p mode=encode|decode (default decode)

# Ask the configured AI provider about piped text (optional, opt-in — see AI below)
echo "$SOME_TEXT" | tentakit ask "what is this and how do I decode it"
```

Parameters are passed as `-p key=value` (repeatable). Tool parameters:

| Tool | Parameters |
|---|---|
| `base64` | `mode=encode\|decode` (default `encode`) |
| `url` | `mode=encode\|decode` (default `decode`) |
| `json.format` | `minify=true\|false` (default `false`) |
| `hash` | `algorithm=sha256\|sha512\|sha1\|md5` (default `sha256`) |
| `uuid.generate` | `version=v4\|v7` (default `v4`), `count=N` (1–1000, default 1) |
| `case.convert` | `to=camel\|pascal\|snake\|kebab\|constant\|title\|upper\|lower` (default `snake`) |
| `time.convert` | `unit=auto\|s\|ms` (default `auto`) |
| `jwt.decode` | none |

## Keyboard map

`⌘` is the command key on macOS, `Ctrl` elsewhere.

| Chord | Action |
|---|---|
| ⌘K | Toggle the command palette |
| `?` (start of empty palette query) | Enter ask mode — the `?` becomes an "Ask" badge; ⏎ sends the question with the tab/selection as context; Backspace on the empty field (or Esc) leaves |
| ⌘⏎ | Open the action popup for the primary suggestion |
| ⌘1 … ⌘3 | Open/switch the popup to detection N |
| ⏎ / ⇥ / ⌘C (popup open) | Replace / insert at cursor / copy the selected result |
| ⌘T / ⌘W | New / close tab |
| Ctrl+Tab, Ctrl+Shift+Tab (also ⌘⇧] / ⌘⇧[) | Next / previous tab |
| ⌘⇧C | Copy the output |
| ⌘, | Open settings (Esc returns) |
| Esc | Close palette → close output panel → close settings → hide window |
| ⌥Space | Summon / hide the window (global) |

## Configuration

Settings are stored as TOML at `config.toml` in the platform config directory:

| OS | Path |
|---|---|
| macOS | `~/Library/Application Support/com.octopus.tentakit/config.toml` |
| Linux | `~/.config/tentakit/config.toml` |
| Windows | `%APPDATA%\octopus\tentakit\config\config.toml` |

Everything degrades to defaults — a missing file, missing fields, or a corrupt
file all resolve to sensible values without failing to boot. Schema:

```toml
# "system" (follow the OS), "dark", or "light"
theme = "system"

[ai]
# "off" (default), "builtin", or "remote"
provider = "off"
# remote: any OpenAI-compatible server — oMLX, LM Studio, Ollama (use its /v1 path)
remote_endpoint = "http://localhost:11434/v1"
remote_model = "llama3.2"
remote_api_key = ""   # optional, sent as a bearer token; stored in plaintext
```

## AI (optional)

Detection is heuristic-first and needs no AI. When enabled, a model ranks the
best tool for fuzzy input the heuristics can't classify, and powers `tentakit ask`:

- **Built-in** — downloads Qwen2.5-0.5B-Instruct (~470 MB, one time, from
  Settings → AI) into the data directory and runs it locally via candle
  (Metal on macOS, CPU elsewhere). Fully offline after the download.
- **Remote** — any OpenAI-compatible `chat/completions` endpoint.

AI suggestions are marked with an `AI` badge in the popup. When a suggestion
applies to a value embedded in prose (a timestamp in a sentence, a token in a
log line), Tentakit extracts and acts on just that value.

To ask a free-form question in the UI, open the palette (⌘K) and start the
query with `?` — the current tab (or selection) rides along as context and the
answer lands in the output panel. The CLI equivalent is
`echo "text" | tentakit ask "question"`.

Set `TENTAKIT_CONFIG_DIR` to relocate the config directory.

## Data

Scratch tabs are stored in the platform data directory — macOS shares the config
path above; Linux uses `~/.local/share/tentakit`; Windows uses
`%APPDATA%\octopus\tentakit\data`. Each tab's text is a file under `tabs/<id>.txt`
and `tabs.toml` holds the order and active selection. Writes are atomic
(temp file + rename). Set `TENTAKIT_DATA_DIR` to relocate it.

## Development

```
crates/
  core/   # the engine: the Tool trait, registry, tools, detectors, AI providers
  app/    # single binary: clap CLI dispatch + Iced UI + global hotkey + tray
```

Gates: `cargo clippy --workspace --all-targets -- -D warnings` clean, and
`cargo test --workspace` green.

### Screenshot harness

The app can render itself to a PNG from its own framebuffer (no OS
screen-recording permission needed), which is how the UI is iterated on. Set
`TENTAKIT_SHOT` and the app renders the requested state, writes the PNG, and
exits. Editor body glyphs do not appear in these captures (a known limitation of
the offscreen path); judge editor presence by the gutter, placeholder, and
status-bar counts.

| Variable | Effect |
|---|---|
| `TENTAKIT_SHOT=/path.png` | Capture the window after the first frames, then exit |
| `TENTAKIT_MODE=dark\|light` | Pin the theme |
| `TENTAKIT_VIEW=editor\|settings` | Pick the screen |
| `TENTAKIT_INPUT=<text>` | Pre-load the active tab |
| `TENTAKIT_RUN=<tool_id>` | Run a tool on the input after load |
| `TENTAKIT_PALETTE=1` | Open the command palette |
| `TENTAKIT_SIZE=WxH` | Pin the window size (e.g. `760x480`) |
| `TENTAKIT_TABS=N` | Seed N scratch tabs (exercises tab-bar overflow) |
| `TENTAKIT_NO_HOTKEY=1` | Skip hotkey + tray registration (sandbox/CI safe) |
| `TENTAKIT_NO_PERSIST=1` / `TENTAKIT_PERSIST=1` | Force isolation from / use of the on-disk session |

`TENTAKIT_SIZE` and `TENTAKIT_TABS` exist for the capture harness only.

### Vendored text editor

`crates/app/src/widget/text_editor.rs` is vendored from `iced_widget` 0.14.2 and
extended with a line-number gutter, a current-line highlight, and a stricter
key-press path. Every change from upstream is marked with a `// tentakit:`
comment so a future iced bump can be re-diffed against the pristine 0.14.2
source. The workspace tracks `iced` 0.14; re-check this widget when that version
changes.

## Fonts

Bundled in `crates/app/assets/fonts/`, loaded into the binary at build time:

- **Inter** (UI) — SIL Open Font License 1.1 — `LICENSE-Inter.txt`
- **JetBrains Mono** (code) — SIL Open Font License 1.1 — `LICENSE-JetBrainsMono.txt`
- **Lucide** (icons) — ISC License — `LICENSE-Lucide.txt`
