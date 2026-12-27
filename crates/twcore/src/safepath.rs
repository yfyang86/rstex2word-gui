//! The one rule for project file paths, applied wherever a path is stored or
//! written to disk: relative, `/`-separated, and unable to leave the project
//! or reach a repository's `.git` directory.

/// `Ok` when `path` names a file inside the project.
pub fn check(path: &str) -> Result<(), String> {
    let bad = path.is_empty()
        || path.contains(['\\', '\0'])
        // a Windows drive ("C:...") is absolute there
        || path.as_bytes().get(1) == Some(&b':')
        || path.split('/').any(|seg| {
            // Windows ignores trailing dots and spaces in a name
            let name = seg.trim_end_matches(['.', ' ']);
            name.is_empty() || name.eq_ignore_ascii_case(".git")
        });
    if bad {
        Err(format!("illegal file path: '{path}'"))
    } else {
        Ok(())
    }
}

pub fn is_safe(path: &str) -> bool {
    check(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_project_paths_and_rejects_escapes() {
        for ok in [
            "main.tex",
            "figs/a b.png",
            ".latexmkrc",
            "图/表.tex",
            "a..b/c",
            ".github/x",
        ] {
            assert!(is_safe(ok), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a//b",
            "a/",
            "./a",
            "a\\b",
            "C:/x",
            ".git/config",
            "sub/.GIT/hooks/pre-commit",
            ".git./config",
            "a\0b",
        ] {
            assert!(!is_safe(bad), "{bad:?}");
        }
    }
}
