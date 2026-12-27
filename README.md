# rstex2word-gui — Tex Word Studio (Tauri)

A desktop port of **Tex Word Studio** (upstream: `tex2word-gui`, Python +
FastAPI + vanilla-JS SPA) as a Tauri v2 app with an **all-Rust backend**,
embedding the [`tex2word` Rust crate](https://crates.io/crates/tex2word)
(v2.0.0) as the LaTeX → Word engine. See [PLAN.md](PLAN.md) for the phase
roadmap and current status, [PORTING.md](PORTING.md) for every intentional
deviation from upstream.

## Features


![illustration](./assets/tex2wordGUI.gif)

- Permission binding, autocomplete optimization, new Outline
- Cache optimization for fully in-memory operations, large ZIP document support, preset template support
- Visual symbols
- Visual table editing (product logic replication and reimplementation)
- Visual TikZ editing (MIT, Tikz-Editor)
- LLM KG Agent
- Agent Loop (simplified Pi, LLM KG mode, Agent mode) | Skill | LLM Provider
- Multilingual support


## Layout

| Path | What |
|---|---|
| `ui/` | the SPA (ported from upstream `app/static`), no build step |
| `crates/twcore/` | all backend logic behind one `dispatch(method, path, body)` |
| `crates/twserver/` | HTTP harness over twcore (serves `ui/` + `/api/*`) for browser e2e |
| `src-tauri/` | the desktop shell: one `api` IPC command → twcore, save dialogs |
| `tests/js/` | the SPA's engine unit tests (node), ported verbatim |

## Dev loop

```bash
cargo test -p twcore            # backend suite
node --test tests/js/*.test.js  # SPA engine suite
cargo run -p twserver -- --db /tmp/t.db --port 8399   # browser harness
cargo tauri dev                 # desktop window
./standalone/build.sh           # standalone .app + .dmg → standalone/dist/
```

The desktop app stores its database in the app-data dir; `TEX2WORD_DB`
overrides it (the harness passes `--db`). `config.toml` next to the binary
(or in app-data) configures LLM providers as upstream.
