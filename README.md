# rstex2word-gui — Tex Word Studio

English | [简体中文](README-CN.md)

**Tex Word Studio** is a desktop workspace that turns LaTeX projects into
editable Microsoft Word documents. It is a Tauri v2 port of the upstream
Python/FastAPI **tex2word-gui** app: the entire backend runs in Rust with no
Python runtime, and the vanilla-JS single-page app (SPA) is served directly
without a frontend bundler.

The LaTeX → Word engine is the
[`tex2word`](https://crates.io/crates/tex2word) Rust crate family, currently on
**2.5.0**.

![Tex Word Studio walkthrough](./assets/tex2wordGUI.gif)

## Highlights

- **LaTeX → Word conversion & round-trip** — converts multi-file LaTeX projects
  to `.docx` via `tex2word::convert_source`, embeds a conversion manifest for
  round-tripping (`.docx` → LaTeX via `tex2word::roundtrip`), and validates
  output with `tex2word-validate`.
- **Live preview & page rendering** — in-memory project working set with
  debounced full/quick preview, source mapping, live HTML/OMML math preview via
  `tex2word-math`, and optional system-TeX page rendering.
- **Word templates & styles** — preset templates plus custom Word style
  inspection and editing (`wordtemplates.rs`, `wordstyle.js`, `template-ui.js`),
  backed by `tex2word-backend` template styles.
- **Editing productivity** — project outline, LaTeX autocomplete, symbol
  palette (`symbols.js` / visual symbols), find/replace, minimap, and visual
  table editing (`tablegen.js` / `tablegen-ui.js`).
- **Visual TikZ editor** — embeds
  [DominikPeters/tikz-editor](https://github.com/DominikPeters/tikz-editor)
  (MIT) in an iframe with a `postMessage` bridge. Built locally rather than
  committed (see [TikZ editor bundle](#tikz-editor-bundle)).
- **Bibliography** — BibTeX parsing and formatting (`tex2word-bib`), citation
  UI, and optional online reference lookup (`bibfetch.rs`, configurable via
  `[bibliography]`).
- **Versions, snapshots & Git** — version history, snapshots, diffs, merges,
  and repository branch operations from inside the workspace.
- **LLM assistant & knowledge graph** — streaming agent loop with reviewed file
  edits, chat/agent modes, skills, and a project knowledge graph (`agent.rs`,
  `kg.rs`). Supports OpenAI, Anthropic (Claude), DeepSeek, OpenRouter,
  Moonshot (Kimi), and local OpenAI-compatible servers such as Ollama and vLLM.
- **Accounts & encrypted secrets** — local accounts enabled by default (can be
  turned off for single-user mode) and AES-GCM-sealed provider API keys
  protected by a master key (`TEX2WORD_SECRET_KEY` or a local key file).
- **Large archives & multilingual UI** — ZIP import (default limits: 100 MB,
  500 files) and UI internationalization (`ui/i18n.js`).

## Engine stack (`tex2word` 2.5.0)

All `tex2word*` dependencies are pinned as workspace dependencies in
`Cargo.toml` at **2.5.0**:

| Crate | Used for in this app |
|---|---|
| `tex2word` | Core `convert_source` conversion, `ConversionOptions` / `ConversionReport`, manifest round-trip (`roundtrip::read_manifest`, `roundtrip::to_latex`) |
| `tex2word-frontend` | LaTeX preprocessing (comment stripping, etc.) and document AST parsing for outline / live preview / agent context |
| `tex2word-ir` | Shared intermediate representation types |
| `tex2word-bib` | Reference formatting for bibliography entries in preview/output |
| `tex2word-backend` | DOCX `DocumentWriter`, preset `templates::load_styles_xml`, TikZ rendering (`tikz::render`, `DRAWING_ENVS`), figure/PDF rasterization |
| `tex2word-math` | OMML math rendering (`omml::render_block_lines`) for live math preview |
| `tex2word-validate` | Post-conversion `.docx` validation (`validate_docx`) |

Transitive `tex2word` 2.5.0 crates in `Cargo.lock` also include
`tex2word-latex`, `tex2word-latexwalker`, and `tex2word-ooxml`. `Cargo.lock` is
tracked in git so builds resolve reproducibly.

## Architecture & layout

The desktop webview and the browser test harness share the exact same backend:
`twcore::dispatch(method, path, body)`. In Tauri, requests cross a single async
IPC command (`api`, executed on a blocking thread pool so previews never block
the UI); over HTTP, `twserver` routes `/api/*` into the same function.

| Path | What it is |
|---|---|
| `ui/` | Vanilla-JS SPA (`index.html`, no build step): editor, preview, tables, symbols, bibliography, templates, versions, assistant/KG UI |
| `crates/twcore/` | All backend logic behind `dispatch` / `ipc_call`: routing, workspace & autosave, conversion (`service.rs`), live preview, accounts, SQLite storage, vault/secrets, LLM providers & agent loop, bibliography, Git, word templates |
| `crates/twserver/` | Axum HTTP harness over `twcore` (binds `127.0.0.1` only, enforces same-origin) for browser-based e2e testing |
| `src-tauri/` | Tauri v2 shell: `api`, `save_data_b64`, `save_data_url` commands, `twasset://` asset protocol, native dialogs, app-data paths, clean shutdown flush |
| `tests/js/` | Node unit tests for the SPA engines (bib, completion, find, i18n, markdown, outline, sync, tables, TikZ edit, word styles, etc.) |
| `scripts/build_tikz_editor.sh` | Fetches pinned `tikz-editor` upstream, applies local patches, builds `ui/vendor/tikz-editor` |
| `scripts/perf_probe.sh` | HTTP benchmark of preview/save/typing loops against a seed database copy |
| `standalone/` | Release packaging script for a self-contained macOS `.app` and `.dmg` |
| `tools/tikz-editor-embed/` | Embed shell (`index.html`, `src/`, `patches/`) injected into the upstream TikZ editor build |

## Requirements

- **Rust 1.82+** and the Tauri v2 system prerequisites for your OS (on macOS,
  Xcode Command Line Tools). The `cargo tauri` CLI is needed for `cargo tauri dev`
  and release bundling.
- **Node.js 20+ (with npm)** for running JS tests and building the embedded TikZ
  editor. Node is **not** needed at runtime.
- **Optional TeX toolchain** (`xelatex` / `pdflatex` and PDF rasterizers such as
  `pdftoppm` or Ghostscript) for TikZ compilation and TeX figure rasterization.
  The app augments `PATH` on startup so Finder/Dock launches can find TeX tools;
  without them, figures degrade gracefully to placeholders.

## Development

```bash
# Unit tests (verified: 186 Rust tests, 111 JS tests)
cargo test -p twcore
node --test tests/js/*.test.js

# Browser harness (serves ui/ + /api/* at http://127.0.0.1:8399)
cargo run -p twserver -- --db /tmp/t.db --port 8399

# Desktop app (Tauri v2)
cargo tauri dev

# Standalone macOS .app + .dmg → standalone/dist/
./standalone/build.sh
```

`twserver` also accepts `--static DIR` (defaults to `./ui`) and reads
`./config.toml` from the current directory. Its database defaults to
`./twserver.db` unless `--db` or `TEX2WORD_DB` is set.

Note: if you use an HTTP proxy environment variable (e.g. `http_proxy` for
crates.io), local mock-server tests in `twcore` can fail unless
`NO_PROXY=127.0.0.1,localhost` is also set.

## TikZ editor bundle

The embedded TikZ editor bundle is ~50 MB (mostly font outlines) and is
gitignored. Build it with:

```bash
scripts/build_tikz_editor.sh
```

The script clones `https://github.com/DominikPeters/tikz-editor` into
`.cache/tikz-editor` (default), checks out a pinned commit (`0.6.0` by default),
applies `tools/tikz-editor-embed/patches/*.patch`, and builds the embed shell
into `ui/vendor/tikz-editor/`. Environment overrides:

- `TIKZ_EDITOR_REF` — upstream commit to build
- `TIKZ_EDITOR_SRC` — upstream checkout directory
- `TIKZ_EDITOR_OUT` — output bundle directory

`standalone/build.sh` runs this script automatically and fails if the bundle is
missing. During development the app works without it; the TikZ tool then shows
instructions for building the bundle.

## Configuration & runtime data

Desktop data (SQLite database, config, key file) lives in the Tauri app-data
directory, e.g. on macOS:

```
~/Library/Application Support/com.yfyang.rstex2word-gui/
```

Environment variables:

| Variable | Effect |
|---|---|
| `TEX2WORD_DB` | Overrides the SQLite database path (default `<app-data>/tex2word.db`) |
| `TEX2WORD_SECRET_KEY` | Base64 master key used to seal stored LLM API keys; otherwise a local `0600` key file is used |
| `TEX2WORD_RENDER` | Set to `0` to disable system-TeX page rendering in preview |

The desktop app reads `<app-data>/config.toml`; `twserver` reads `./config.toml`.
Useful sections (all optional — defaults are shown or sensible):

```toml
[auth]
enabled = true            # false restores single-user mode without login

[default]
provider = "openai"       # default provider name (see below)
model = "gpt-4o"          # default model

[import]
max_archive_mb = 100      # ZIP import size cap
max_archive_files = 500   # ZIP entry count cap

[bibliography]
online = true             # enable online bibliography lookup

[assistant]
instructions = ""         # extra system instructions for the assistant
max_steps = 24            # max tool-use loop iterations
```

LLM providers can be configured in the Settings UI (stored sealed in the
database, never returned in plaintext by `GET /api/config`) or via environment
variables. Built-in provider presets:

| Provider | Default API base | API key env var |
|---|---|---|
| OpenAI | `https://api.openai.com/v1` | `OPENAI_API_KEY` |
| Anthropic (Claude) | `https://api.anthropic.com` | `ANTHROPIC_API_KEY` |
| DeepSeek | `https://api.deepseek.com` | `DEEPSEEK_API_KEY` |
| OpenRouter | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` |
| Moonshot (Kimi) | `https://api.moonshot.cn/v1` | `MOONSHOT_API_KEY` |
| Ollama (local) | `http://localhost:11434/v1` | none required |
| vLLM / OpenAI-compatible | `http://localhost:8000/v1` | none required |

## Standalone desktop build

`./standalone/build.sh` builds a self-contained release binary with the SPA and
`tex2word` compiled in — no Python, Node, or background server needed at runtime.
See [standalone/README.md](standalone/README.md) for details.

```bash
./standalone/build.sh                     # host arch .app + .dmg
./standalone/build.sh --target universal  # Intel + Apple Silicon universal binary
./standalone/build.sh --skip-dmg          # .app only

# Sign with a Developer ID instead of the default ad-hoc signature:
CODESIGN_IDENTITY="Developer ID Application: …" ./standalone/build.sh
```

Artifacts are written to `standalone/dist/` (gitignored). The first release
build uses LTO and can take several minutes.

## License

Apache-2.0 (see [LICENSE](LICENSE)). The embedded TikZ editor is a separate
MIT-licensed project by Dominik Peters; its license is copied into the built
bundle.
