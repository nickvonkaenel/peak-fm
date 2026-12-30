use std::collections::HashMap;
use std::path::PathBuf;

use super::buffer::Buffer;
use super::{compute_diff, topological_sort, BufferLine, FsOperation};

use super::entry::FileIdentity;

type SourceOrigins = HashMap<PathBuf, (Option<FileIdentity>, Option<BufferLine>)>;

pub fn check_source(path: &std::path::Path, expected: Option<FileIdentity>) -> std::io::Result<()> {
    path.symlink_metadata().map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("Staged source {}: {error}", path.display()),
        )
    })?;
    if expected.is_some() && FileIdentity::of_path(path) != expected {
        return Err(std::io::Error::other(format!(
            "Staged source was replaced: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Global store for pending filesystem operations across all directories
#[derive(Default)]
pub struct GlobalOperationStore {
    /// Operations grouped by directory
    operations_by_dir: HashMap<PathBuf, Vec<FsOperation>>,
    /// Metadata for tracking
    origins: HashMap<PathBuf, SourceOrigins>,
}

impl GlobalOperationStore {
    pub fn new() -> Self {
        Self {
            operations_by_dir: HashMap::new(),
            origins: HashMap::new(),
        }
    }

    /// Capture operations from a buffer for a given directory
    pub fn capture_from_buffer(&mut self, dir: &PathBuf, buffer: &Buffer) {
        let ops = compute_diff(buffer);

        let mut previous = self.origins.remove(dir).unwrap_or_default();
        if ops.is_empty() {
            self.operations_by_dir.remove(dir);
            return;
        }
        let mut origins = HashMap::new();
        for path in ops.iter().filter_map(FsOperation::source) {
            let origin = previous.remove(path).unwrap_or_else(|| {
                let line = buffer
                    .snapshot
                    .iter()
                    .find(|line| dir.join(line.filename()) == *path);
                let identity = line
                    .and_then(|line| line.id?.identity())
                    .or_else(|| FileIdentity::of_path(path));
                (identity, line.cloned())
            });
            origins.entry(path.clone()).or_insert(origin);
        }
        self.origins.insert(dir.clone(), origins);
        self.operations_by_dir.insert(dir.clone(), ops);
    }

    pub fn checked_source_identities(&self) -> std::io::Result<HashMap<PathBuf, FileIdentity>> {
        let mut identities = HashMap::new();
        for origins in self.origins.values() {
            for (path, (expected, _)) in origins {
                if let Some(expected) = expected {
                    check_source(path, Some(*expected))?;
                    identities.insert(path.clone(), *expected);
                }
            }
        }
        Ok(identities)
    }

    pub fn finish_prefix(
        &mut self,
        applied: &[FsOperation],
        identities: &HashMap<PathBuf, FileIdentity>,
    ) {
        let applied: std::collections::HashSet<_> = applied.iter().collect();
        let moved: std::collections::HashSet<_> = applied
            .iter()
            .filter_map(|op| match op {
                FsOperation::Rename { from, .. } => Some(from),
                _ => None,
            })
            .collect();
        for (dir, ops) in &mut self.operations_by_dir {
            ops.retain(|op| {
                !applied.contains(op)
                    && !matches!(op, FsOperation::Delete { path } if moved.contains(path))
            });
            if let Some(origins) = self.origins.get_mut(dir) {
                let remaining: std::collections::HashSet<_> =
                    ops.iter().filter_map(FsOperation::source).collect();
                origins.retain(|path, _| remaining.contains(path));
                for (path, (identity, _)) in origins {
                    *identity = identities.get(path).copied();
                }
            }
        }
        self.operations_by_dir.retain(|_, ops| !ops.is_empty());
        self.origins
            .retain(|dir, _| self.operations_by_dir.contains_key(dir));
    }

    /// Get all operations across all directories
    /// Resolves conflicts like delete+move becoming just a move
    pub fn all_operations(&self) -> Vec<FsOperation> {
        self.collect_operations(None)
    }

    /// Preview sync with a proposed buffer, without updating staged source identities.
    pub fn operations_with_buffer(&self, buffer: &Buffer) -> Vec<FsOperation> {
        self.collect_operations(Some(buffer))
    }

    fn collect_operations(&self, proposed: Option<&Buffer>) -> Vec<FsOperation> {
        let mut all_ops = Vec::new();
        for (dir, ops) in &self.operations_by_dir {
            if !proposed.is_some_and(|buffer| buffer.path == *dir) {
                all_ops.extend(ops.iter().cloned());
            }
        }
        if let Some(buffer) = proposed {
            all_ops.extend(compute_diff(buffer));
        }

        // Resolve cross-directory move conflicts:
        // If we have Delete(A/file) and Rename(A/file -> B/file),
        // remove the Delete since Rename will handle the move
        let renames: std::collections::HashSet<PathBuf> = all_ops
            .iter()
            .filter_map(|op| {
                if let FsOperation::Rename { from, .. } = op {
                    Some(from.clone())
                } else {
                    None
                }
            })
            .collect();

        // Filter out Delete operations that have a corresponding Rename
        all_ops.retain(|op| {
            if let FsOperation::Delete { path } = op {
                !renames.contains(path)
            } else {
                true
            }
        });

        // Apply topological sort across all operations to respect dependencies
        // between renames and copies, even when they originate in different directories.
        topological_sort(&mut all_ops);

        all_ops
    }

    /// Get operations for a specific directory
    pub fn operations_for_dir(&self, dir: &PathBuf) -> Vec<FsOperation> {
        self.operations_by_dir.get(dir).cloned().unwrap_or_default()
    }

    /// Get total count of all pending operations
    pub fn total_count(&self) -> usize {
        self.operations_by_dir.values().map(|ops| ops.len()).sum()
    }

    /// Get count of operations for a specific directory
    pub fn count_for_dir(&self, dir: &PathBuf) -> usize {
        self.operations_by_dir
            .get(dir)
            .map(|ops| ops.len())
            .unwrap_or(0)
    }

    /// Clear all pending operations
    pub fn clear(&mut self) {
        self.operations_by_dir.clear();
        self.origins.clear();
    }

    /// Restore buffer state from pending operations
    /// Reconstructs the edited state by applying pending operations to the fresh snapshot
    pub fn restore_to_buffer(&self, dir: &PathBuf, buffer: &mut Buffer) {
        let ops = self.operations_for_dir(dir);

        if ops.is_empty() {
            return;
        }

        // Keep staged sources visible in the snapshot even if a filter or an
        // external change removed them from the directory listing.
        if let Some(origins) = self.origins.get(dir) {
            for (path, (_, original)) in origins {
                if let Some(line) = original {
                    if !buffer
                        .snapshot
                        .iter()
                        .any(|l| dir.join(l.filename()) == *path)
                    {
                        buffer.snapshot.push(line.clone());
                    }
                }
            }
        }
        let mut lines = buffer.snapshot.clone();
        let source_id = |path: &PathBuf| {
            buffer
                .snapshot
                .iter()
                .find(|l| dir.join(l.filename()) == *path)
                .and_then(|l| l.id)
        };
        for op in ops {
            let (dest, mut line) = match op {
                FsOperation::Delete { path } => {
                    if let Some(id) = source_id(&path) {
                        lines.retain(|l| l.id != Some(id));
                    }
                    continue;
                }
                FsOperation::Create { path, is_dir } => {
                    let mut line = BufferLine::new_empty();
                    line.is_dir = is_dir;
                    (path, line)
                }
                FsOperation::Copy { from, to, is_dir } => {
                    (to, BufferLine::new_copy(String::new(), is_dir, from))
                }
                FsOperation::Rename { from, to } => {
                    if let Some(id) = source_id(&from) {
                        if let Some(index) = lines.iter().position(|line| line.id == Some(id)) {
                            let line = lines.remove(index);
                            if to.starts_with(dir) {
                                let mut line = line;
                                line.set_filename(to.strip_prefix(dir).unwrap().as_os_str());
                                lines.insert(index, line);
                            }
                            continue;
                        }
                    }
                    let is_dir = from.is_dir();
                    (to, BufferLine::new_move(String::new(), is_dir, from))
                }
            };
            line.set_filename(dest.strip_prefix(dir).unwrap_or(&dest).as_os_str());
            lines.push(line);
        }

        // Update buffer with reconstructed state
        buffer.lines = lines;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::{Buffer, BufferLine};
    use crate::core::entry::EntryId;
    use std::path::PathBuf;

    fn line_with_id(name: &str, is_dir: bool) -> BufferLine {
        BufferLine {
            id: Some(EntryId::new()),
            native_name: None,
            text: name.to_string(),
            is_dir,
            copy_from: None,
            move_from: None,
            size: None,
            modified: None,
            mode: None,
        }
    }

    fn buffer_from(path: &str, entries: &[(&str, bool)]) -> Buffer {
        let lines: Vec<BufferLine> = entries
            .iter()
            .map(|(name, is_dir)| line_with_id(name, *is_dir))
            .collect();
        Buffer {
            path: PathBuf::from(path),
            snapshot: lines.clone(),
            lines,
            dirty: false,
            edit_cursor: 0,
            is_volumes: false,
        }
    }

    #[test]
    fn test_cross_directory_move_resolves_delete() {
        let mut store = GlobalOperationStore::new();
        let dir_a = PathBuf::from("/dir_a");
        let dir_b = PathBuf::from("/dir_b");

        // Simulate: Delete file in dir_a, then move it to dir_b
        // This creates a Delete in dir_a and a Rename in dir_b
        let file_in_a = dir_a.join("file.txt");
        let file_in_b = dir_b.join("file.txt");

        // Manually insert operations (simulating what would happen)
        store.operations_by_dir.insert(
            dir_a.clone(),
            vec![FsOperation::Delete {
                path: file_in_a.clone(),
            }],
        );

        store.operations_by_dir.insert(
            dir_b.clone(),
            vec![FsOperation::Rename {
                from: file_in_a.clone(),
                to: file_in_b.clone(),
            }],
        );

        // Get all operations - should resolve the conflict
        let ops = store.all_operations();

        // Should only have the Rename operation, Delete should be filtered out
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FsOperation::Rename { from, to } => {
                assert_eq!(from, &file_in_a);
                assert_eq!(to, &file_in_b);
            }
            _ => panic!("Expected Rename operation"),
        }
    }

    /// Regression: when capturing then restoring a buffer for a cross-directory
    /// move INTO a directory that already has a same-named file, the old code
    /// matched by filename alone and silently overwrote the move with a no-op
    /// rename on the unrelated original file.
    #[test]
    fn restore_cross_dir_move_preserves_move_when_dest_dir_has_same_name() {
        let mut store = GlobalOperationStore::new();
        let dir_b = PathBuf::from("/dir_b");
        let move_op = FsOperation::Rename {
            from: PathBuf::from("/dir_a/file.txt"),
            to: dir_b.join("file.txt"),
        };
        store.operations_by_dir.insert(dir_b.clone(), vec![move_op]);

        // Buffer B already contains its own /dir_b/file.txt.
        let mut buf = buffer_from("/dir_b", &[("file.txt", false)]);
        store.restore_to_buffer(&dir_b, &mut buf);

        // After restoring, the buffer should contain BOTH lines: the original
        // file.txt (with id) and the pending move (without id, move_from set).
        assert_eq!(buf.lines.len(), 2);
        let original = buf
            .lines
            .iter()
            .find(|l| l.id.is_some())
            .expect("original line");
        assert_eq!(original.text, "file.txt");

        let move_line = buf
            .lines
            .iter()
            .find(|l| l.move_from.is_some())
            .expect("move line");
        assert_eq!(move_line.text, "file.txt");
        assert_eq!(
            move_line.move_from.as_ref().unwrap(),
            &PathBuf::from("/dir_a/file.txt")
        );

        // And recomputing the diff yields the same Rename — i.e. capture/restore
        // is round-trip stable.
        let ops = compute_diff(&buf);
        assert_eq!(
            ops.len(),
            1,
            "expected a single Rename on round-trip: {:?}",
            ops
        );
        match &ops[0] {
            FsOperation::Rename { from, to } => {
                assert_eq!(from, &PathBuf::from("/dir_a/file.txt"));
                assert_eq!(to, &PathBuf::from("/dir_b/file.txt"));
            }
            other => panic!("expected Rename, got {:?}", other),
        }
    }

    #[test]
    fn restore_same_dir_rename_round_trips() {
        let mut store = GlobalOperationStore::new();
        let dir = PathBuf::from("/dir");
        store.operations_by_dir.insert(
            dir.clone(),
            vec![FsOperation::Rename {
                from: dir.join("a.txt"),
                to: dir.join("b.txt"),
            }],
        );

        let mut buf = buffer_from("/dir", &[("a.txt", false), ("c.txt", false)]);
        store.restore_to_buffer(&dir, &mut buf);

        // The line that originally held "a.txt" now reads "b.txt" (keeping its id).
        let renamed = buf
            .lines
            .iter()
            .find(|l| l.text == "b.txt")
            .expect("renamed line should exist");
        assert!(renamed.id.is_some(), "renamed line should keep its id");

        // Re-computing the diff produces the same rename.
        let ops = compute_diff(&buf);
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FsOperation::Rename { from, to } => {
                assert_eq!(from, &dir.join("a.txt"));
                assert_eq!(to, &dir.join("b.txt"));
            }
            other => panic!("expected Rename, got {:?}", other),
        }
    }

    /// When the user yanks a file in dir A, renames the original to C, and
    /// pastes a copy renamed to B, all_operations() should arrange them so
    /// the copy reads /dir/A before the rename consumes it.
    #[test]
    fn all_operations_orders_copy_before_consuming_rename() {
        let mut store = GlobalOperationStore::new();
        let dir = PathBuf::from("/dir");
        store.operations_by_dir.insert(
            dir.clone(),
            vec![
                FsOperation::Rename {
                    from: dir.join("A"),
                    to: dir.join("C"),
                },
                FsOperation::Copy {
                    from: dir.join("A"),
                    to: dir.join("B"),
                    is_dir: false,
                },
            ],
        );

        let ops = store.all_operations();
        let copy_idx = ops
            .iter()
            .position(|op| matches!(op, FsOperation::Copy { .. }))
            .unwrap();
        let rename_idx = ops
            .iter()
            .position(|op| matches!(op, FsOperation::Rename { .. }))
            .unwrap();
        assert!(
            copy_idx < rename_idx,
            "Copy must precede Rename when they share a source: {:?}",
            ops
        );
    }

    #[test]
    fn test_delete_without_rename_is_preserved() {
        let mut store = GlobalOperationStore::new();
        let dir_a = PathBuf::from("/dir_a");
        let file_in_a = dir_a.join("file.txt");

        // Just a regular delete without a corresponding rename
        store.operations_by_dir.insert(
            dir_a.clone(),
            vec![FsOperation::Delete {
                path: file_in_a.clone(),
            }],
        );

        let ops = store.all_operations();

        // Delete should be preserved
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FsOperation::Delete { path } => {
                assert_eq!(path, &file_in_a);
            }
            _ => panic!("Expected Delete operation"),
        }
    }
}
