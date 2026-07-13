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

- **10 tools** across five categories:
  - Encode / Decode — `base64`, `jwt.decode`, `url`
  - Format / Validate — `json.format`
  - Generate — `hash`, `uuid.generate`
  - Text / Data — `case.convert`, `regex`, `time.convert`
  - System — `shell.run`
- **Auto-detection** — pasted text is sniffed by local heuristics (no network),
  and the likely actions surface as suggestion chips above the editor.
- **Tabs with persistence** — multiple scratch buffers; content, order, and the
  active tab are autosaved and restored on next launch. Click the active tab's
  title to rename it inline.
- **Save to file** — ⌘S writes the tab to its file (⌘⇧S opens a save dialog and
  remembers the path across restarts).
- **Command palette** — ⌘K to search every tool; detected tools are suggested
  first.
- **Summon hotkey** — ⌥Space (Ctrl+Alt+Space on Windows) shows/hides the window
  from anywhere.
- **System tray** — the process stays resident; left-click or the tray menu
  toggles the window, and Quit exits.
- **CLI parity** — anything the UI can do is scriptable and reads stdin, so tools
  compose in a pipe.
- **Light and dark** — follows the OS by default, or pin one.

## Install

Prebuilt archives for each platform are attached to every GitHub Release.

### macOS

Download `Tentakit-<version>-macos-universal.dmg`, open it, and drag
**Tentakit** into Applications. The app is signed with a Developer ID and
notarized by Apple with the ticket stapled to it, so it opens on a
double-click — no Gatekeeper warning and no quarantine flag to clear.

Prefer `tentakit` on your `PATH`? Take `tentakit-<version>-macos-universal.tar.gz`
instead — a signed, universal CLI binary. Extract it anywhere on your `PATH`, or,
if you also installed the app, symlink the bundled binary so both share one copy:

```sh
ln -s /Applications/Tentakit.app/Contents/MacOS/tentakit /usr/local/bin/tentakit
```

The tarball binary is signed but *not* stapled, so Gatekeeper verifies its
notarization online the first time it runs (needs a network connection once).
Only an **unsigned** build — a local `cargo build`, or a tarball from a release
cut without signing secrets — is quarantined on download; clear it once with
`xattr -d com.apple.quarantine <path>`, or right-click → Open the first time.

### Linux

Download `tentakit-<version>-linux-x86_64.tar.gz`, extract, and put `tentakit`
on your `PATH`. The tray icon needs GTK3 and an appindicator library at runtime
(present on most desktops).

### Windows

Download `tentakit-<version>-windows-x86_64.zip` and extract `tentakit.exe`.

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
tentakit run shell.run 'echo "hi $(date +%Y)"'   # runs under $SHELL from home
tentakit run regex 'deploy 2024-01-15' -p 'pattern=(\d{4})-(\d{2})-(\d{2})'
tentakit run regex 'a 1 b 2' -p 'pattern=(\d)' -p mode=replace -p 'replacement=[$1]'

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
| `regex` | `pattern=…` (required), `flavor=rust\|pcre\|ecma` (default `rust`), `i`/`m`/`s` `=true\|false`, `mode=match\|replace` (default `match`), `replacement=…` (`$1`, `${name}`, `$$`) |
| `time.convert` | `unit=auto\|s\|ms` (default `auto`) |
| `shell.run` | `timeout=N` seconds (default `10`, max `120`) |
| `jwt.decode` | none |

`shell.run` runs its input under the user's shell from the home directory,
captures stdout/stderr and the exit status, and kills the process on timeout.
It is palette- and CLI-only: it has no auto-detection and is never offered by the
AI, so it can only run when you name it.

## Keyboard map

Every chord below is a default — all of them are rebindable in Settings →
Keyboard, or by hand in the `[keys]` block of `config.toml` (see
[Configuration](#configuration)). `⌘` is the command key on macOS and `Ctrl`
elsewhere, so one binding set stays right on every OS; hints render in the
running platform's style (`⌘K` on macOS, `Ctrl+K` on Windows/Linux).

| Chord | Action |
|---|---|
| ⌘K | Toggle the command palette |
| `?` (start of empty palette query) | Enter ask mode — the `?` becomes an "Ask" badge; ⏎ sends the question with the tab/selection as context; Backspace on the empty field (or Esc) leaves |
| ⌘⏎ | Open the action popup for the primary suggestion; press again once the output panel shows a fresh, successful result to commit that output into the editor (also the panel's "Replace" button) |
| ⌘1 … ⌘3 | Open/switch the popup to detection N |
| ⏎ / ⇥ / ⌘C (popup open) | Replace / insert at cursor / copy the selected result |
| ⌘T / ⌘W | New / close tab |
| ⌘S / ⌘⇧S | Save the tab to its file / Save As (choose a file) |
| Ctrl+Tab, Ctrl+Shift+Tab (also ⌘⇧] / ⌘⇧[) | Next / previous tab |
| ⌘⇧C | Copy the output |
| ⌘, | Open settings (Esc returns) |
| Esc | Cancel a tab rename → close palette → close output panel → close settings → hide window |
| ⌥Space (Ctrl+Alt+Space on Windows) | Summon / hide the window (global) |

Rename a tab by clicking the active tab's title: it becomes an inline field
(Enter or clicking away commits, Esc cancels).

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
# "off" (default), "builtin", "openai", or "anthropic"
provider = "off"
# built-in: which catalogue model answers `ask` (see AI below). Classification
# always uses the 0.5B regardless; an unknown or not-downloaded id falls back to it.
builtin_ask_model = "qwen2.5-0.5b-instruct"
# openai: any OpenAI-compatible server — oMLX, LM Studio, or hosted OpenAI
openai_endpoint = "http://localhost:11434/v1"
openai_model = "llama3.2"
openai_api_key = ""   # optional, sent as a bearer token; stored in plaintext
# anthropic: the Anthropic Messages API
anthropic_endpoint = "https://api.anthropic.com"
anthropic_model = "claude-opus-4-8"
anthropic_api_key = ""   # required; sent as x-api-key; stored in plaintext

# Agentic Ask: `?` runs tools whenever the provider can call them — OpenAI and
# Anthropic natively, the built-in on a downloaded Coder model (the 0.5B can't
# tool-call and answers plainly). The agent's catalogue is fixed and small:
# editor.replace / editor.insert to act on the tab, web.search / web.fetch to
# gather facts.
agent_apply_mode = "propose"        # "propose" (review then Apply) or "auto"
agent_max_steps = 6                 # tool-call round-trips before it must answer
web_search_backend = "duckduckgo"   # "duckduckgo" (keyless), "brave", or "tavily"
web_search_api_key = ""             # required for brave/tavily
show_agent_trace = true             # narrate thinking + tool calls in the panel

# Rebind any action; omit one to keep its default. A value is a single chord
# string OR an array of them (bind several chords to one action). Tokens:
# cmd (the platform primary — ⌘ on macOS, Ctrl elsewhere), ctrl (literal
# Control everywhere), alt/option, shift, super/win, then a key (a-z, 0-9,
# enter, space, tab, comma, "[", "]", minus, equals, f1-f12, …). Case- and
# whitespace-insensitive; an invalid entry is ignored and its default kept.
# The Settings UI writes a single chord; edit here to bind multiple.
[keys]
palette = ["cmd+k", "cmd+p"]
save = "cmd+s"
summon = "alt+space"   # per-OS default; Windows defaults to ctrl+alt+space
```

Actions: `palette`, `primary` (the ⌘⏎ suggestion popup), `chip1`/`chip2`/`chip3`,
`new_tab`, `close_tab`, `next_tab`, `prev_tab`, `copy_output`, `settings`,
`save`, `save_as`, `undo`, `redo`, `summon`. If one chord is bound to two
actions, the earlier one in that list wins; Settings flags the conflict.

## Windows notes

- **Summon hotkey** defaults to **Ctrl+Alt+Space**, not ⌥Space — Alt+Space is
  Windows' system window menu, so shadowing it globally would be hostile. Rebind
  it (Settings → Keyboard, or `summon` under `[keys]`) and it re-registers live.
- **Chord hints** are rendered per-OS from the configured binding: Windows and
  Linux show spelled-out text (`Ctrl+Shift+C`) where macOS shows glyphs (`⌘⇧C`),
  on the tab bar, status bar, suggestion chips, palette, and settings alike.
- **Building** uses the standard MSVC toolchain. The only C dependencies are
  `ring` (TLS) and `onig` (syntax highlighting); both build with stock MSVC and
  need nothing extra (no NASM, CMake, or LLVM).
- **Built-in AI** runs on CPU on Windows (Metal acceleration is macOS-only); the
  models still download and run fully offline.
- **`shell.run`** invokes `%COMSPEC% /C <input>` (falling back to `cmd.exe`).

## AI (optional)

Detection is heuristic-first and needs no AI. When enabled, a model ranks the
best tool for fuzzy input the heuristics can't classify, and powers `tentakit ask`:

- **Built-in** — a fully local model run via candle (Metal on macOS, CPU
  elsewhere), offline after the one-time download from Settings → AI → Built-in.
  Three models are available, all downloaded into the data directory:

  | Model | Download | RAM | For |
  |---|---|---|---|
  | Qwen2.5 0.5B Instruct | ~498 MB | ~1 GB | Tool suggestions (always) and the default `ask` |
  | Qwen2.5 Coder 3B Instruct | ~2.1 GB | ~4 GB | Balanced `ask` — fine on CPU |
  | Qwen2.5 Coder 7B Instruct | ~4.7 GB | ~8 GB | Best-quality `ask` — Apple Silicon recommended |

  Tool suggestions always use the 0.5B — it's latency-critical, so it's never the
  choice; free-form `ask` uses the model you select. Because suggestions depend on
  it, downloading a 3B/7B ask model fetches the 0.5B first when it's missing (one
  sequential download), so suggestions and your chosen ask model come up together.
  The **Ask model** picker (Settings → AI → Built-in) only changes which model
  answers `ask`; select any downloaded one, or set `builtin_ask_model` in
  `config.toml`. An ask model you haven't downloaded falls back to the 0.5B; if the
  0.5B itself is missing, Settings shows that suggestions are inactive with a one-click download.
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

### Release engineering

Pushing a `v*` tag runs `.github/workflows/release.yml`, which builds the macOS
(universal), Linux, and Windows artifacts and attaches them to a GitHub Release
with checksums. The macOS job signs and notarizes when these repository secrets
are present, and falls back to an unsigned build when they aren't (tag builds
never hard-fail on missing credentials):

- `MACOS_CERTIFICATE` — base64 of the Developer ID Application `.p12`
- `MACOS_CERTIFICATE_PASSWORD` — its export password
- `MACOS_SIGNING_IDENTITY` — the identity name, e.g. `Developer ID Application: You (TEAMID)`
- notarization — *either* an App Store Connect API key (`NOTARY_KEY` holding the
  `.p8` contents, `NOTARY_KEY_ID`, `NOTARY_ISSUER_ID`) *or* an Apple ID
  (`NOTARY_APPLE_ID`, `NOTARY_PASSWORD` app-specific, `NOTARY_TEAM_ID`)

`scripts/package-macos.sh <version>` runs the exact same pipeline locally, e.g.
`./scripts/package-macos.sh v0.1.0`. It reads `MACOS_SIGNING_IDENTITY` and one of
the notarization flows from the environment — the two above, or a local
`notarytool store-credentials` keychain profile named in `NOTARY_PROFILE`. With
no signing identity set it produces an unsigned `.dmg` + `.tar.gz`, and
`PACKAGE_DRY_RUN=1 ./scripts/package-macos.sh v0.1.0` prints the exact
codesign/notarytool commands without running them. The icon is generated from
`assets/macos/make-icon.swift`; rerun `scripts/make-icns.sh` after editing it to
refresh `Tentakit-1024.png` and `Tentakit.icns`.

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
| `TENTAKIT_REPLACE=1` | After `TENTAKIT_RUN`, commit its output back into the editor — a headless stand-in for ⌘⏎ that exercises the replace-with-output path |
| `TENTAKIT_PALETTE=1` | Open the command palette |
| `TENTAKIT_RENAME=1` | Open the active tab's inline rename input |
| `TENTAKIT_SAVE_TO=<path>` | Save the active tab there at boot (stand-in for ⌘⇧S) |
| `TENTAKIT_TEST_REMOTE=1` | Fire the Remote connection test at boot |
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
