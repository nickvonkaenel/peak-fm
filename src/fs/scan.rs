use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use ignore::{WalkBuilder, WalkState};

use crate::core::entry::FileIdentity;
use crate::core::search::SearchEntry;
use crate::core::{Entry, EntryId, EntryKind};
use crate::paths::{
    COPY_STAGING_PREFIX, IGNORE_FILE_NAME, MOVE_STAGING_PREFIX, TRASH_INDEX_FILE_NAME,
    TRASH_LOCK_FILE_NAME,
};

const MAX_SEARCH_DEPTH: usize = 10;

fn is_internal_bookkeeping_name(name: &str) -> bool {
    matches!(name, TRASH_INDEX_FILE_NAME | TRASH_LOCK_FILE_NAME)
}

/// Get file mode/permissions from metadata
#[cfg(unix)]
fn get_mode(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode())
}

/// Get file mode/permissions from metadata (Windows stub)
#[cfg(windows)]
fn get_mode(metadata: &fs::Metadata) -> Option<u32> {
    // On Windows, we could read attributes but for now just return read-only status
    let readonly = metadata.permissions().readonly();
    Some(if readonly { 0o444 } else { 0o666 })
}

pub fn read_dir_filtered(path: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    // One batched query instead of a handle per entry; a failure only drops the
    // fast path, entries then resolve their identity individually.
    #[cfg(windows)]
    let identities = crate::core::entry::dir_identities(path).unwrap_or_default();

    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = entry.metadata()?;
        let file_type = entry.file_type()?;

        let filename = entry.file_name();
        let name = filename.to_string_lossy().into_owned();

        if is_internal_bookkeeping_name(&name) {
            continue;
        }

        // Skip hidden files if show_hidden is false
        if !show_hidden && name.starts_with('.') {
            continue;
        }

        let kind = if file_type.is_symlink() {
            let target = fs::read_link(&path).ok();
            EntryKind::Symlink(target.unwrap_or_default())
        } else if file_type.is_dir() {
            EntryKind::Directory
        } else {
            EntryKind::File
        };

        #[cfg(windows)]
        let identity = identities
            .get(&filename)
            .copied()
            .or_else(|| FileIdentity::of_path(&path));
        #[cfg(not(windows))]
        let identity = FileIdentity::from_metadata(&metadata);
        entries.push(Entry {
            id: EntryId::scanned(identity),
            native_name: filename.to_str().is_none().then_some(filename),
            name,
            kind,
            size: Some(metadata.len()),
            modified: metadata.modified().ok(),
            mode: get_mode(&metadata),
        });
    }

    Ok(entries)
}

const INITIAL_SCAN_LIMIT: usize = 2_048;

/// How long the caller is willing to block collecting the initial batch.
/// On a fast disk the entry limit is reached in a few milliseconds; on a slow
/// (e.g. network) filesystem this caps startup latency instead of blocking
/// until INITIAL_SCAN_LIMIT entries have been found.
const INITIAL_SCAN_BUDGET: Duration = Duration::from_millis(100);

/// Scan a directory recursively, returning an initial batch synchronously and
/// a receiver for the remaining results.
///
/// A single parallel walk (one walker per CPU core) starts immediately on a
/// background thread; the calling thread drains the first entries from its
/// channel so the UI can render instantly, then hands back the receiver for
/// incremental draining. The bounded channel provides backpressure: the
/// walkers block rather than buffering unboundedly if the receiver falls
/// behind.
pub fn spawn_recursive_scan(
    root: PathBuf,
    show_hidden: bool,
    recurse_hidden_dirs: bool,
    use_gitignore: bool,
) -> (Vec<SearchEntry>, Option<Receiver<SearchEntry>>) {
    let (tx, rx) = mpsc::sync_channel(20_000);

    let walker_root = root;
    thread::spawn(move || {
        let mut builder = WalkBuilder::new(&walker_root);
        builder
            .hidden(!show_hidden)
            .git_ignore(use_gitignore)
            .git_global(use_gitignore)
            .git_exclude(use_gitignore)
            .max_depth(Some(MAX_SEARCH_DEPTH));
        builder.add_custom_ignore_filename(IGNORE_FILE_NAME);
        builder.add_custom_ignore_filename(".ignore");
        builder.filter_entry(|entry| {
            entry.file_name().to_str().is_none_or(|name| {
                !is_internal_bookkeeping_name(name)
                    && !name.starts_with(COPY_STAGING_PREFIX)
                    && !name.starts_with(MOVE_STAGING_PREFIX)
            })
        });

        // Use available CPU cores for parallel I/O
        let num_threads = std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4);
        builder.threads(num_threads);

        builder.build_parallel().run(|| {
            let tx = tx.clone();
            let root = walker_root.clone();

            Box::new(move |result| {
                if let Some(entry) = process_walk_entry(result, &root, recurse_hidden_dirs) {
                    if tx.send(entry).is_err() {
                        // Receiver dropped - stop all walker threads
                        return WalkState::Quit;
                    }
                }
                WalkState::Continue
            })
        });
        // The walker's channel senders drop here, disconnecting the receiver
        // to signal that the scan is complete.
    });

    // Drain the initial batch synchronously so callers can render immediately.
    let mut initial_entries = Vec::with_capacity(INITIAL_SCAN_LIMIT);
    let deadline = Instant::now() + INITIAL_SCAN_BUDGET;
    while initial_entries.len() < INITIAL_SCAN_LIMIT {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(entry) => initial_entries.push(entry),
            Err(RecvTimeoutError::Timeout) => return (initial_entries, Some(rx)),
            Err(RecvTimeoutError::Disconnected) => return (initial_entries, None),
        }
    }

    (initial_entries, Some(rx))
}

fn process_walk_entry(
    result: Result<ignore::DirEntry, ignore::Error>,
    root: &Path,
    recurse_hidden_dirs: bool,
) -> Option<SearchEntry> {
    let entry = result.ok()?;
    let path = entry.path().to_path_buf();

    // Skip the root directory itself
    if path == root {
        return None;
    }

    let name = path.file_name()?.to_string_lossy().into_owned();
    if is_internal_bookkeeping_name(&name) {
        return None;
    }
    let is_hidden = name.starts_with('.');
    // Use cached file_type from DirEntry to avoid extra syscall
    let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);

    // Additional hidden directory filtering for recursion
    if is_dir && is_hidden && !recurse_hidden_dirs {
        let is_in_root = path.parent() == Some(root);
        if !is_in_root {
            return None;
        }
    }

    let display = path
        .strip_prefix(root)
        .unwrap_or(&path)
        .to_string_lossy()
        .into_owned();

    Some(SearchEntry {
        path,
        display,
        is_dir,
        score: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn directory_listing_hides_internal_bookkeeping_files() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(TRASH_INDEX_FILE_NAME), "{}").unwrap();
        fs::write(dir.path().join(TRASH_LOCK_FILE_NAME), "").unwrap();
        fs::write(dir.path().join("visible.txt"), "visible").unwrap();

        let entries = read_dir_filtered(dir.path(), true).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "visible.txt");
    }

    #[test]
    fn recursive_scan_streams_all_entries() {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("a.txt"), "a").unwrap();
        fs::write(dir.path().join("sub").join("b.txt"), "b").unwrap();

        let (initial, receiver) =
            spawn_recursive_scan(dir.path().to_path_buf(), false, false, false);

        // Depending on timing the entries arrive in the initial batch or
        // through the receiver; together they must cover the whole tree.
        let mut entries = initial;
        if let Some(rx) = receiver {
            while let Ok(entry) = rx.recv() {
                entries.push(entry);
            }
        }

        let mut displays: Vec<String> = entries
            .iter()
            .map(|e| e.display.replace('\\', "/"))
            .collect();
        displays.sort();
        assert_eq!(displays, vec!["a.txt", "sub", "sub/b.txt"]);
    }
}
