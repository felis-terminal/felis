//! The compiled `xterm-felis` entry this daemon carries, written to a
//! per-user directory and handed to PTY children through `TERMINFO_DIRS`
//! (docs/reference/terminal-identity.md).

use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use felis_pty::Command;

use crate::DEFAULT_TERM;

const TERMINFO_DIRS: &str = "TERMINFO_DIRS";

/// `tic -x` output of `felis.terminfo`; `just terminfo` regenerates it.
const ENTRY: &[u8] = include_bytes!("../terminfo/xterm-felis");

/// ncurses files an entry under its first letter, or under that
/// letter's hex code where it was built for a case-insensitive
/// filesystem (macOS); a reader looks for one of the two.
const LEAVES: [&str; 2] = ["x", "78"];

/// The directory to list in a session's `TERMINFO_DIRS`, the entry
/// verified in it on this call; `None` when it cannot be written.
pub(crate) fn materialized_dir() -> Option<PathBuf> {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let result = root().and_then(|root| ensure_in(&root, ENTRY));
    match result {
        Ok(dir) => Some(dir),
        Err(err) => {
            if WARNED.swap(true, Ordering::Relaxed) {
                tracing::debug!(%err, "terminfo entry still not written");
            } else {
                tracing::warn!(%err, "cannot write the terminfo entry; sessions get no TERMINFO_DIRS entry");
            }
            None
        }
    }
}

/// Unit tests that spawn sessions keep the entry out of the user's data
/// directory.
fn root() -> std::io::Result<PathBuf> {
    if cfg!(test) {
        return Ok(std::env::temp_dir().join("felis-terminfo-test"));
    }
    let dirs = directories::ProjectDirs::from("", "", "felis").ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no local application data directory",
        )
    })?;
    Ok(dirs.data_local_dir().join("terminfo"))
}

/// `<root>/<digest>/<leaf>/xterm-felis` for each leaf, holding `entry`.
/// A digest per entry keeps every build's directory valid for the
/// sessions that listed it.
fn ensure_in(root: &Path, entry: &[u8]) -> std::io::Result<PathBuf> {
    let dir = root.join(format!("{:016x}", fnv1a(entry)));
    for leaf in LEAVES {
        let leaf_dir = dir.join(leaf);
        let path = leaf_dir.join(DEFAULT_TERM);
        if holds(&path, entry) {
            continue;
        }
        if let Err(err) = replace(&leaf_dir, &path, entry)
            && !holds(&path, entry)
        {
            return Err(err);
        }
    }
    Ok(dir)
}

fn holds(path: &Path, entry: &[u8]) -> bool {
    std::fs::read(path).is_ok_and(|bytes| bytes == entry)
}

/// Written under a name no other writer can pick, then renamed into place,
/// so a concurrent daemon or a reader never sees a partial entry.
fn replace(leaf_dir: &Path, path: &Path, entry: &[u8]) -> std::io::Result<()> {
    static ATTEMPT: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(leaf_dir)?;
    let tmp = leaf_dir.join(format!(
        ".{DEFAULT_TERM}.{}.{}.tmp",
        std::process::id(),
        ATTEMPT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| file.write_all(entry))
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        drop(std::fs::remove_file(&tmp));
    }
    written
}

/// Stable across builds and Rust releases, unlike `DefaultHasher`, so
/// two daemons carrying one entry agree on its directory.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub(crate) fn list_in(cmd: &mut Command, dir: &Path) {
    let current = cmd
        .get_envs()
        .find(|(key, _)| *key == TERMINFO_DIRS)
        .map(|(_, value)| value.to_os_string());
    if let Some(merged) = prepend(dir, current.as_deref()) {
        cmd.env(TERMINFO_DIRS, merged);
    }
}

/// `current` with `dir` in front, or `None` when nothing should change.
///
/// An unset `current` gains a trailing empty element, ncurses' spelling
/// for its compiled-in default directories; without it the host's own
/// database would stop being searched.
fn prepend(dir: &Path, current: Option<&OsStr>) -> Option<OsString> {
    // `TERMINFO_DIRS` has no quoting, so such a directory cannot be listed.
    if dir.as_os_str().as_encoded_bytes().contains(&b':') {
        return None;
    }
    if let Some(current) = current
        && std::env::split_paths(current).any(|listed| listed == dir)
    {
        return None;
    }
    let mut merged = dir.as_os_str().to_os_string();
    merged.push(":");
    if let Some(current) = current {
        merged.push(current);
    }
    Some(merged)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_entry_is_one_the_macos_reader_parses() {
        assert_eq!(&ENTRY[..2], [0x1a, 0x01], "the legacy 16-bit format");
        assert!(ENTRY.len() < 4096, "{} bytes", ENTRY.len());
    }

    #[test]
    fn the_entry_lands_under_both_leaf_spellings() {
        let root = tempfile::tempdir().unwrap();
        let dir = ensure_in(root.path(), ENTRY).unwrap();
        for leaf in ["x", "78"] {
            assert_eq!(
                std::fs::read(dir.join(leaf).join(DEFAULT_TERM)).unwrap(),
                ENTRY
            );
        }
    }

    #[test]
    fn an_altered_entry_is_rewritten() {
        let root = tempfile::tempdir().unwrap();
        let dir = ensure_in(root.path(), ENTRY).unwrap();
        let path = dir.join("x").join(DEFAULT_TERM);
        std::fs::write(&path, b"stale").unwrap();
        assert_eq!(ensure_in(root.path(), ENTRY).unwrap(), dir);
        assert_eq!(std::fs::read(&path).unwrap(), ENTRY);
    }

    #[test]
    fn a_removed_directory_is_written_again() {
        let root = tempfile::tempdir().unwrap();
        let dir = ensure_in(root.path(), ENTRY).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        ensure_in(root.path(), ENTRY).unwrap();
        assert!(holds(&dir.join("78").join(DEFAULT_TERM), ENTRY));
    }

    #[test]
    fn different_entries_get_different_directories() {
        let root = tempfile::tempdir().unwrap();
        let ours = ensure_in(root.path(), ENTRY).unwrap();
        let other = ensure_in(root.path(), b"another build's entry").unwrap();
        assert_ne!(ours, other);
        assert!(holds(&ours.join("x").join(DEFAULT_TERM), ENTRY));
    }

    #[test]
    fn an_unwritable_root_is_an_error_and_leaves_no_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let blocker = root.path().join("terminfo");
        std::fs::write(&blocker, b"").unwrap();
        assert!(ensure_in(&blocker, ENTRY).is_err());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn prepending_to_an_unset_list_keeps_the_default_directories() {
        assert_eq!(
            prepend(Path::new("/opt/felis/share/terminfo"), None),
            Some(OsString::from("/opt/felis/share/terminfo:")),
        );
    }

    #[test]
    fn prepending_keeps_the_existing_list_behind_the_directory() {
        assert_eq!(
            prepend(
                Path::new("/opt/felis/share/terminfo"),
                Some(OsStr::new("/usr/local/share/terminfo:")),
            ),
            Some(OsString::from(
                "/opt/felis/share/terminfo:/usr/local/share/terminfo:"
            )),
        );
    }

    #[test]
    fn prepending_to_an_empty_list_yields_the_directory_and_defaults() {
        assert_eq!(
            prepend(Path::new("/opt/felis/share/terminfo"), Some(OsStr::new(""))),
            Some(OsString::from("/opt/felis/share/terminfo:")),
        );
    }

    #[test]
    fn an_already_listed_directory_changes_nothing() {
        assert_eq!(
            prepend(
                Path::new("/opt/felis/share/terminfo"),
                Some(OsStr::new(
                    "/home/u/.nix-profile/share/terminfo:/opt/felis/share/terminfo:"
                )),
            ),
            None,
        );
    }

    #[test]
    fn a_directory_containing_the_separator_is_never_listed() {
        assert_eq!(prepend(Path::new("/Users/u/My:Apps/terminfo"), None), None);
    }
}
