# Standalone desktop build

`./standalone/` packages the app as a real desktop application — no browser,
no server, no Python/Node at runtime. For macOS it produces a signed
(ad-hoc) `.app` bundle and a `.dmg` disk image.

```bash
./standalone/build.sh                     # host arch (Apple Silicon → aarch64)
./standalone/build.sh --target universal  # Intel + Apple Silicon
./standalone/build.sh --skip-dmg          # just the .app
```

Artifacts land in `standalone/dist/` (gitignored):

- `Tex Word Studio.app` — self-contained: the SPA is embedded in the binary,
  the `tex2word` 2.0.0 converter is compiled in, figures use the system TeX
  toolchain if installed (graceful placeholders otherwise).
- `Tex Word Studio_<version>_<arch>.dmg` — the distributable image.

Runtime data (projects database, config) lives in
`~/Library/Application Support/com.yfyang.rstex2word-gui/`. `TEX2WORD_DB`
still overrides the database path.

Notes:

- The build runs `cargo tauri build` in release (LTO) — expect several
  minutes for the first build. Verified working: DMG mounts with the app +
  an Applications symlink; the packaged app boots, creates
  `tex2word.db` in its app-data dir, and quits cleanly.
- Codesigning: the script re-signs the bundle ad-hoc (arm64 linker
  signatures can't seal bundle resources, so the explicit re-sign is what
  makes `codesign --verify` pass). For real distribution run
  `CODESIGN_IDENTITY="Developer ID Application: …" ./standalone/build.sh`
  and notarize afterwards.
- The build runs `scripts/build_tikz_editor.sh` automatically (requires Git
  and Node.js 20 or newer), embeds `ui/vendor/tikz-editor` into the app, and
  stops if the editor bundle is missing.
