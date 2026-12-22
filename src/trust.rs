// SPDX-License-Identifier: GPL-3.0-or-later
//! Directory trust.
//!
//! `shio.toml` and the default `./bin/llama-server` live in the working
//! directory, so merely starting shio inside a hostile checkout could execute
//! its code.  Directories the user has approved are remembered (one path per
//! line) in `~/.local/share/shio/trusted_dirs`.

use anyhow::{Context, Result};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

fn store_path() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join("shio/trusted_dirs"))
}

fn is_trusted(store: &Path, dir: &Path) -> bool {
    let Some(dir) = dir.to_str() else {
        return false;
    };
    std::fs::read_to_string(store).is_ok_and(|s| s.lines().any(|l| l == dir))
}

fn remember(store: &Path, dir: &Path) -> Result<()> {
    // Paths that cannot be stored on one line are simply asked about again.
    let Some(line) = dir.to_str().filter(|d| !d.contains(['\n', '\r'])) else {
        return Ok(());
    };
    if is_trusted(store, dir) {
        return Ok(());
    }
    if let Some(parent) = store.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(store)
        .with_context(|| format!("Cannot open {}", store.display()))?;
    writeln!(file, "{line}")?;
    Ok(())
}

/// Make sure the current directory is trusted before running `server_bin`
/// from it, asking the user if it is not yet known.
pub fn require_for_server(server_bin: &Path) -> Result<()> {
    let cwd = std::env::current_dir().context("Cannot determine current directory")?;
    if store_path().is_some_and(|s| is_trusted(&s, &cwd)) {
        return Ok(());
    }
    let refusal = || {
        format!(
            "refusing to run {} from untrusted directory {} — pass --server-bin to choose the \
             binary explicitly, or --no-spawn to use a running server",
            server_bin.display(),
            cwd.display()
        )
    };
    anyhow::ensure!(std::io::stdin().is_terminal(), refusal());
    eprintln!("\n  This will run: {}", server_bin.display());
    anyhow::ensure!(prompt()?, refusal());
    Ok(())
}

/// Ask the user whether to trust the current working directory.  Returns
/// `true` (and remembers the directory) if the user typed `y`/`Y`.
pub fn prompt() -> Result<bool> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let path = cwd.display().to_string();

    // Inner box width: must fit all static text lines (longest is 56 chars)
    // plus 4 chars of side padding (2 each side), so minimum is 60.
    // Also expand if the path is longer.
    let inner = 60usize.max(path.len() + 4);
    let bar = "─".repeat(inner);
    let w = inner - 4; // text column width (2 spaces each side)

    eprintln!();
    eprintln!("  ╭{bar}╮");
    eprintln!("  │  {:<w$}  │", "Do you trust the files in this folder?");
    eprintln!("  │  {:<w$}  │", "");
    eprintln!("  │  \x1b[1m{:<w$}\x1b[0m  │", path);
    eprintln!("  │  {:<w$}  │", "");
    eprintln!(
        "  │  {:<w$}  │",
        "ShioRamen may read/write files and run programs and"
    );
    eprintln!(
        "  │  {:<w$}  │",
        "commands here. Only proceed if you trust this directory."
    );
    eprintln!("  ╰{bar}╯");
    eprintln!();
    eprint!("  Trust this directory? [y/N] ");
    std::io::stderr().flush()?;

    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let trusted = answer.trim().eq_ignore_ascii_case("y");
    eprintln!();
    if trusted
        && let Some(store) = store_path()
        && let Err(e) = remember(&store, &cwd)
    {
        eprintln!("  ⚠️  Could not remember this choice: {e:#}");
    }
    Ok(trusted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remember_makes_exactly_that_directory_trusted() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("nested/trusted_dirs");
        let dir = Path::new("/work/project");
        assert!(!is_trusted(&store, dir));
        remember(&store, dir).unwrap();
        remember(&store, dir).unwrap();
        assert!(is_trusted(&store, dir));
        assert!(!is_trusted(&store, Path::new("/work")));
        assert!(!is_trusted(&store, Path::new("/work/project/sub")));
        assert_eq!(std::fs::read_to_string(&store).unwrap(), "/work/project\n");
    }

    #[test]
    fn remember_never_stores_paths_that_would_forge_other_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("trusted_dirs");
        remember(&store, Path::new("/a\n/etc")).unwrap();
        assert!(!is_trusted(&store, Path::new("/etc")));
    }
}
