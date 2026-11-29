//! State-transition tests for the `App` layer.
//!
//! These exercise the buffer/diff/operation-store plumbing that drives
//! yank/cut/paste, deletion, and cross-directory operation persistence —
//! the stateful logic that has historically had no coverage. They assert on
//! staged operations and sync results using temporary directories and an isolated trash.

use super::*;
use crate::core::FsOperation;
use std::fs as stdfs;
use tempfile::TempDir;

/// Build an `App` rooted at a fresh temp directory containing `files`.
/// Each entry is `(name, is_dir)`. Returns the `TempDir` guard (keep it alive
/// for the duration of the test) and the constructed `App`.
fn app_with(files: &[(&str, bool)]) -> (TempDir, App) {
    let tmp = TempDir::new().expect("create temp dir");
    for (name, is_dir) in files {
        let path = tmp.path().join(name);
        if *is_dir {
            stdfs::create_dir(&path).expect("create dir");
        } else {
            stdfs::write(&path, b"contents").expect("write file");
        }
    }

    let mut app =
        App::new(tmp.path().to_path_buf(), false, false, None, None).expect("construct app");
    // Hidden files don't exist in these temp dirs, but pin the setting so the
    // visible entry set is independent of the developer's saved config.
    app.show_hidden = false;
    app.refresh_current_dir().expect("refresh");
    (tmp, app)
}

/// The path the app uses internally for `name` in the current directory.
/// `App::new` canonicalizes the cwd (on Windows this adds the `\\?\` prefix),
/// so derive expected paths from `app.cwd` rather than the raw temp path.
fn cwd_path(app: &App, name: &str) -> PathBuf {
    app.cwd.join(name)
}

#[test]
fn app_defers_audio_device_initialization() {
    let (_tmp, app) = app_with(&[]);
    assert!(
        app.audio_player.is_none(),
        "opening a file manager should not open the system audio device"
    );
}

#[test]
fn delete_stages_a_delete_op() {
    let (_tmp, mut app) = app_with(&[("a.txt", false), ("b.txt", false)]);
    app.select_by_name("a.txt");

    app.delete_line();

    let ops = app.pending_ops();
    assert_eq!(ops.len(), 1, "exactly one op expected, got {:?}", ops);
    match &ops[0] {
        FsOperation::Delete { path } => assert_eq!(path, &cwd_path(&app, "a.txt")),
        other => panic!("expected Delete, got {:?}", other),
    }
    // Deleting is also a cut: the file should be on the clipboard as a cut.
    assert!(app.yank_is_cut);
    assert_eq!(app.yank, vec![(cwd_path(&app, "a.txt"), false)]);
}

#[test]
fn delete_then_paste_same_dir_restores_with_no_pending_op() {
    let (_tmp, mut app) = app_with(&[("a.txt", false)]);
    app.select_by_name("a.txt");

    app.delete_line();
    assert_eq!(app.pending_ops().len(), 1, "delete should be staged");

    // Pasting the just-cut file back into its origin directory restores the
    // original line, cancelling the delete entirely.
    app.paste();
    assert!(
        app.pending_ops().is_empty(),
        "restore should cancel the delete, got {:?}",
        app.pending_ops()
    );
}

#[test]
fn yank_then_paste_into_other_dir_stages_a_copy() {
    let (_tmp, mut app) = app_with(&[("a.txt", false), ("sub", true)]);
    let source = cwd_path(&app, "a.txt");
    let sub = cwd_path(&app, "sub");

    app.select_by_name("a.txt");
    app.yank_selected();
    assert!(!app.yank_is_cut, "yank is a copy, not a cut");

    app.navigate_to(sub.clone()).expect("enter sub");
    app.paste();

    let ops = app.pending_ops();
    assert_eq!(ops.len(), 1, "expected one copy, got {:?}", ops);
    match &ops[0] {
        FsOperation::Copy { from, to, is_dir } => {
            assert_eq!(from, &source);
            assert_eq!(to, &sub.join("a.txt"));
            assert!(!is_dir);
        }
        other => panic!("expected Copy, got {:?}", other),
    }
}

#[test]
fn cut_then_paste_into_other_dir_resolves_to_single_rename() {
    let (_tmp, mut app) = app_with(&[("a.txt", false), ("sub", true)]);
    let source = cwd_path(&app, "a.txt");
    let sub = cwd_path(&app, "sub");

    // Cut in the source directory (stages a Delete there)...
    app.select_by_name("a.txt");
    app.delete_line();
    assert_eq!(app.pending_ops().len(), 1, "delete staged in source dir");

    // ...then paste into the subdirectory (stages a move there).
    app.navigate_to(sub.clone()).expect("enter sub");
    app.paste();

    // Capture the subdir's pending move into the global store, then confirm
    // the cross-directory resolver collapses Delete(source) + move into a
    // single Rename rather than deleting and re-creating the file.
    app.capture_current_operations();
    let ops = app.global_operations.all_operations();
    assert_eq!(
        ops.len(),
        1,
        "delete should be absorbed by the move, got {:?}",
        ops
    );
    match &ops[0] {
        FsOperation::Rename { from, to } => {
            assert_eq!(from, &source);
            assert_eq!(to, &sub.join("a.txt"));
        }
        other => panic!("expected Rename, got {:?}", other),
    }
}

#[test]
fn pending_ops_persist_across_directory_navigation() {
    let (_tmp, mut app) = app_with(&[("a.txt", false), ("b.txt", false), ("sub", true)]);
    let sub = cwd_path(&app, "sub");
    let deleted = cwd_path(&app, "a.txt");

    app.select_by_name("a.txt");
    app.delete_line();
    assert_eq!(app.pending_ops().len(), 1);

    // Navigating away captures the staged op into the global store...
    app.navigate_to(sub).expect("enter sub");
    assert!(app.pending_ops().is_empty(), "sub dir has no pending ops");

    // ...and navigating back restores it to the buffer.
    app.navigate_to(app.cwd.parent().unwrap().to_path_buf())
        .expect("return to parent");
    let ops = app.pending_ops();
    assert_eq!(ops.len(), 1, "op should be restored, got {:?}", ops);
    match &ops[0] {
        FsOperation::Delete { path } => assert_eq!(path, &deleted),
        other => panic!("expected restored Delete, got {:?}", other),
    }
    assert!(
        !app.current.buffer.lines.iter().any(|l| l.text == "a.txt"),
        "restored delete should keep a.txt out of the visible list"
    );
}

#[test]
fn yank_marked_collects_all_marked_files_and_clears_marks() {
    let (_tmp, mut app) = app_with(&[("a.txt", false), ("b.txt", false)]);

    app.select_by_name("a.txt");
    app.toggle_mark();
    app.select_by_name("b.txt");
    app.toggle_mark();
    assert_eq!(app.mark_count(), 2);

    app.yank_marked();

    assert_eq!(app.yank.len(), 2, "both marked files should be yanked");
    assert!(!app.yank_is_cut, "marked yank is a copy");
    assert_eq!(app.mark_count(), 0, "marks should be cleared after yank");
    let yanked: std::collections::HashSet<_> = app.yank.iter().map(|(p, _)| p.clone()).collect();
    assert!(yanked.contains(&cwd_path(&app, "a.txt")));
    assert!(yanked.contains(&cwd_path(&app, "b.txt")));
}

#[test]
fn undo_restores_buffer_after_delete() {
    let (_tmp, mut app) = app_with(&[("a.txt", false), ("b.txt", false)]);
    app.select_by_name("a.txt");

    app.delete_line();
    assert!(!app.current.buffer.lines.iter().any(|l| l.text == "a.txt"));

    app.undo();
    assert!(
        app.current.buffer.lines.iter().any(|l| l.text == "a.txt"),
        "undo should bring a.txt back"
    );
    assert!(
        app.pending_ops().is_empty(),
        "undo should clear the staged delete"
    );
}

// ===== Shell command (`!`) substitution helpers =====

#[test]
fn shell_quote_wraps_and_escapes() {
    #[cfg(not(windows))]
    {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("with space"), "'with space'");
        // Embedded single quote -> '\'' .
        assert_eq!(shell_quote("a'b"), r#"'a'\''b'"#);
    }
    #[cfg(windows)]
    {
        assert_eq!(shell_quote("plain"), "\"plain\"");
        assert_eq!(shell_quote("with space"), "\"with space\"");
    }
}

#[test]
fn expand_command_substitutes_placeholders() {
    let dir = PathBuf::from("/work");
    let files = vec![PathBuf::from("/work/a.txt"), PathBuf::from("/work/b c.txt")];

    // %f -> all targets, quoted and space-joined.
    let out = expand_command("echo %f", &files, &dir);
    assert_eq!(
        out,
        format!(
            "echo {} {}",
            shell_quote("/work/a.txt"),
            shell_quote("/work/b c.txt")
        )
    );

    // %n -> base names; %d -> dir.
    assert_eq!(
        expand_command("x %n in %d", &files, &dir),
        format!(
            "x {} {} in {}",
            shell_quote("a.txt"),
            shell_quote("b c.txt"),
            shell_quote("/work")
        )
    );

    // %% -> literal %, unknown %z left untouched.
    assert_eq!(expand_command("100%% %z", &files, &dir), "100% %z");

    // No placeholder -> verbatim.
    assert_eq!(expand_command("ls -la", &files, &dir), "ls -la");
}

#[test]
fn expand_command_with_no_targets_yields_empty_f() {
    let dir = PathBuf::from("/work");
    let files: Vec<PathBuf> = Vec::new();
    assert_eq!(expand_command("echo [%f]", &files, &dir), "echo []");
}

#[test]
fn text_file_detection_rejects_binary_content() {
    let temp = TempDir::new().expect("create temp dir");
    let text = temp.path().join("notes.txt");
    let binary = temp.path().join("data.bin");
    stdfs::write(&text, "hello\nworld\n").expect("write text fixture");
    stdfs::write(&binary, [0_u8, 1, 2, 3, 4]).expect("write binary fixture");

    assert!(App::is_text_file(&text));
    assert!(!App::is_text_file(&binary));
}

#[cfg(windows)]
#[test]
fn windows_default_open_preserves_path_data() {
    use std::os::windows::ffi::OsStringExt;

    let cases = [
        (
            PathBuf::from(r"C:\tmp\report & 100% ^(draft^).pdf"),
            PathBuf::from(r"C:\tmp\report & 100% ^(draft^).pdf"),
        ),
        (
            PathBuf::from(r"\\?\C:\tmp\résumé & report.pdf"),
            PathBuf::from(r"C:\tmp\résumé & report.pdf"),
        ),
        (
            PathBuf::from(r"\\?\UNC\server\share\共享 & report.pdf"),
            PathBuf::from(r"\\server\share\共享 & report.pdf"),
        ),
    ];

    for (input, expected) in cases {
        let encoded = windows_shell_path(&input).expect("encode shell path");
        assert_eq!(encoded.last(), Some(&0));
        let decoded = PathBuf::from(std::ffi::OsString::from_wide(
            &encoded[..encoded.len() - 1],
        ));
        assert_eq!(decoded, expected);
    }
}

#[cfg(windows)]
#[test]
fn windows_default_open_rejects_embedded_nul() {
    use std::os::windows::ffi::OsStringExt;

    let malformed = PathBuf::from(std::ffi::OsString::from_wide(&[
        b'C' as u16,
        b':' as u16,
        b'\\' as u16,
        b'a' as u16,
        0,
        b'b' as u16,
    ]));
    assert_eq!(
        windows_shell_path(&malformed).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn sync_rejects_duplicate_targets_before_moving_files() {
    let (_tmp, mut app) = app_with(&[("a", false), ("b", false)]);
    for line in &mut app.current.buffer.lines {
        line.text = "shared".into();
    }
    assert!(app.sync().is_err());
    assert!(app.cwd.join("a").exists());
    assert!(app.cwd.join("b").exists());
    assert!(!app.cwd.join("shared").exists());
}

#[test]
fn canceled_delete_is_removed_from_captured_operations() {
    let (_tmp, mut app) = app_with(&[("keep", false)]);
    app.delete_line();
    app.capture_current_operations();
    app.undo();
    app.sync().unwrap();
    assert!(app.cwd.join("keep").is_file());
}

#[test]
fn refresh_preserves_nested_operations_and_invalidates_old_undo() {
    let (_tmp, mut app) = app_with(&[("a", false), ("b", false)]);
    app.select_by_name("a");
    app.save_undo_state();
    app.current.buffer.lines[app.current.cursor].text = "sub/a..old".into();
    stdfs::write(app.cwd.join("new"), "new").unwrap();
    app.refresh_current_dir().unwrap();
    app.undo();
    assert!(
        matches!(&app.pending_ops()[..], [FsOperation::Rename { to, .. }] if to == &app.cwd.join("sub/a..old"))
    );
    app.sync().unwrap();
    assert!(app.cwd.join("sub/a..old").is_file());
    assert!(app.cwd.join("new").is_file());
}

#[test]
fn commit_rename_chain_vacates_each_destination() {
    let (_tmp, mut app) = app_with(&[("a", false), ("b", false)]);
    for line in &mut app.current.buffer.lines {
        let new = if line.text == "a" { "b" } else { "c" };
        stdfs::write(app.cwd.join(&line.text), &line.text).unwrap();
        line.text = new.into();
    }
    app.sync().unwrap();
    assert_eq!(stdfs::read_to_string(app.cwd.join("b")).unwrap(), "a");
    assert_eq!(stdfs::read_to_string(app.cwd.join("c")).unwrap(), "b");
}

#[test]
fn replacement_at_captured_source_survives_refresh_and_sync() {
    let (_tmp, mut app) = app_with(&[("source", false)]);
    let src = app.cwd.join("source");
    app.delete_line();
    app.capture_current_operations();
    stdfs::rename(&src, app.cwd.join("original")).unwrap();
    stdfs::write(&src, "replacement").unwrap();
    app.refresh_current_dir().unwrap();
    assert!(app.sync().is_err());
    assert_eq!(stdfs::read_to_string(src).unwrap(), "replacement");
}

#[test]
fn failed_sync_retries_only_outstanding_operations() {
    let (_tmp, mut app) = app_with(&[("a", false), ("b", false)]);
    app.select_by_name("a");
    app.delete_line();
    app.select_by_name("b");
    app.current.buffer.lines[app.current.cursor].text = "b/child".into();
    assert!(app.sync().is_err());
    assert_eq!(app.global_operations.total_count(), 1);
    assert!(!app.cwd.join("a").exists());
    app.current.buffer.lines[0].text = "recovered".into();
    app.sync().unwrap();
    assert!(app.cwd.join("recovered").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn trash_round_trip_preserves_non_unicode_filename() {
    use std::os::unix::ffi::OsStrExt;
    let (_tmp, mut app) = app_with(&[("file-�", false)]);
    let other = app.cwd.join(std::ffi::OsStr::from_bytes(b"file-\xff"));
    stdfs::write(&other, "native").unwrap();
    app.refresh_current_dir().unwrap();
    let i = app
        .current
        .buffer
        .lines
        .iter()
        .position(|l| l.filename() == other.file_name().unwrap())
        .unwrap();
    app.current.set_cursor(i);
    assert_eq!(app.current.selected_path(), Some(other.clone()));
    app.delete_line();
    app.sync().unwrap();
    assert!(app.cwd.join("file-�").is_file());
    assert!(!other.exists());
    let trash = crate::fs::trash_dir().unwrap();
    let entry = stdfs::read_dir(trash)
        .unwrap()
        .flatten()
        .find(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .unwrap();
    assert_eq!(
        crate::fs::restore_from_trash(&entry.path(), &app.cwd).unwrap(),
        other
    );
    assert_eq!(stdfs::read_to_string(other).unwrap(), "native");
}
