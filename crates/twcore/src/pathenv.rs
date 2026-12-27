//! GUI apps launch with launchd's minimal PATH (`/usr/bin:/bin:/usr/sbin:
//! /sbin`), not the user's shell PATH — so `xelatex` (MacTeX), `pdftoppm`
//! and `gs` (Homebrew) are invisible to a Finder/Dock-launched build while
//! working from a terminal. `augment()` prepends the standard tool
//! directories (when they exist) so figure rasterisation and TikZ compiles
//! behave the same however the app was started. Must run at boot, before the
//! first figure request: tool availability is cached per process.

/// Directories the engine's external tools (TeX engines, poppler, gs) live in
/// on macOS, beyond the launchd default PATH.
#[cfg(target_os = "macos")]
fn candidates() -> Vec<std::path::PathBuf> {
    let home = std::env::var_os("HOME");
    let mut dirs = vec![
        "/Library/TeX/texbin".into(), // MacTeX / TeX Live
        "/opt/homebrew/bin".into(),   // Homebrew (arm)
        "/usr/local/bin".into(),      // Homebrew (x86) / manual
        "/opt/X11/bin".into(),        // XQuartz (gs)
        "/usr/texbin".into(),         // legacy TeX symlink dir
    ];
    if let Some(h) = home {
        let h = std::path::PathBuf::from(h);
        for arch in ["universal-darwin", "aarch64-darwin", "x86_64-darwin"] {
            dirs.push(h.join("Library/TinyTeX/bin").join(arch));
        }
    }
    dirs
}

#[cfg(not(target_os = "macos"))]
fn candidates() -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// Prepend the existing tool directories to `PATH` (idempotent).
pub fn augment() {
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut have: Vec<std::path::PathBuf> = std::env::split_paths(&current).collect();
    let mut extra: Vec<std::path::PathBuf> = Vec::new();
    for dir in candidates() {
        if !dir.is_dir() || have.iter().any(|d| *d == dir) {
            continue;
        }
        have.push(dir.clone());
        extra.push(dir);
    }
    if extra.is_empty() {
        return;
    }
    let mut merged = extra;
    merged.extend(std::env::split_paths(&current));
    if let Ok(joined) = std::env::join_paths(merged) {
        std::env::set_var("PATH", joined);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn augment_is_idempotent_and_adds_existing_dirs() {
        augment();
        let before = std::env::var("PATH").unwrap();
        augment();
        assert_eq!(before, std::env::var("PATH").unwrap());
        for dir in candidates() {
            if dir.is_dir() {
                assert!(
                    std::env::split_paths(&std::env::var_os("PATH").unwrap()).any(|p| p == dir),
                    "augment() should keep {dir:?} on PATH"
                );
            }
        }
    }

    #[test]
    fn augment_makes_tex_engine_discoverable() {
        augment();
        // mirrors raster.rs's probe: only meaningful on machines with a TeX
        // install; skip silently elsewhere (as figures.rs's tests do)
        if !std::path::Path::new("/Library/TeX/texbin").is_dir() {
            return;
        }
        assert!(
            !tex2word_backend::tikz::available_engines().is_empty(),
            "xelatex should be found after augment()"
        );
    }
}
