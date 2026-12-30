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

mod batch_rename {
    use super::*;
    use crate::input::mode::RenameDraft;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
    use ratatui::{backend::TestBackend, Terminal};

    fn key(app: &mut App, code: KeyCode) {
        handler::handle_key(app, KeyEvent::new(code, KeyModifiers::NONE)).unwrap();
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            key(
                app,
                match c {
                    '\t' => KeyCode::Tab,
                    '\n' => KeyCode::Enter,
                    _ => KeyCode::Char(c),
                },
            );
        }
    }

    fn draft(app: &App) -> &RenameDraft {
        let Mode::BatchRename(draft) = &app.mode else {
            panic!("expected draft")
        };
        draft
    }

    #[test]
    fn trim_and_replace_stage_as_one_undoable_edit_then_sync() {
        let (tmp, mut app) = app_with(&[
            ("1.FOO.fooX.txt", false),
            ("2.foo.fooY.foo", false),
            ("folder", true),
        ]);
        app.current.set_cursor(0);
        type_text(&mut app, "vGr1\t1\t.foo\t$1");
        assert_eq!(draft(&app).files.len(), 2);
        assert!(draft(&app)
            .preview
            .changes
            .iter()
            .any(|(_, s)| s == ".FOO$1.txt"));
        handler::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        )
        .unwrap();
        assert!(app.pending_ops().is_empty());
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.pending_ops().len(), 2);
        assert!(tmp.path().join("1.FOO.fooX.txt").exists());
        app.undo();
        assert!(app.pending_ops().is_empty());
        app.redo();
        app.sync().unwrap();
        for name in ["$1$1.txt", "$1$1.foo", "folder"] {
            assert!(tmp.path().join(name).exists(), "{name}");
        }
    }

    #[test]
    fn safe_chain_moves_each_source_once() {
        let (tmp, mut app) = app_with(&[("aaa", false), ("aa", false)]);
        let path = tmp.path();
        stdfs::write(path.join("aaa"), "long").unwrap();
        app.current.set_cursor(1);
        type_text(&mut app, "vgr1\n");
        app.sync().unwrap();
        assert_eq!(stdfs::read_to_string(path.join("aa")).unwrap(), "long");
        assert_eq!(stdfs::read_to_string(path.join("a")).unwrap(), "contents");
    }

    #[test]
    fn duplicate_targets_invalid_input_and_cancel_leave_selection_intact() {
        let (_tmp, mut app) = app_with(&[("a-1.txt", false), ("a-2.txt", false)]);
        app.current.set_cursor(0);
        type_text(&mut app, "vGr\t2\n");
        assert!(draft(&app)
            .preview
            .error
            .as_ref()
            .unwrap()
            .contains("Multiple"));
        key(&mut app, KeyCode::Backspace);
        type_text(&mut app, "99\n");
        assert!(draft(&app)
            .preview
            .error
            .as_ref()
            .unwrap()
            .contains("Empty"));
        key(&mut app, KeyCode::Backspace);
        key(&mut app, KeyCode::Backspace);
        type_text(&mut app, "\ta\t../bad\n");
        assert!(draft(&app)
            .preview
            .error
            .as_ref()
            .unwrap()
            .contains("Invalid"));
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Visual { anchor: 0 });
        assert_eq!(app.current.cursor, 1);
        assert!(app.undo_history.is_empty());
        assert!(!app.is_dirty());
    }

    #[test]
    fn checks_unselected_staged_and_hidden_targets_without_modifying_buffer() {
        let (tmp, mut app) = app_with(&[("ax.txt", false), ("x.txt", false), (".txt", false)]);
        app.select_by_name("ax.txt");
        type_text(&mut app, "vr1\n");
        assert!(draft(&app).preview.error.is_some());
        assert!(app.undo_history.is_empty());
        key(&mut app, KeyCode::Esc);
        let mut staged = BufferLine::new_empty();
        staged.text = "a.txt".into();
        app.current.buffer.lines.push(staged);
        type_text(&mut app, "r\t1\n");
        assert!(draft(&app).preview.error.is_some());
        key(&mut app, KeyCode::Esc);
        stdfs::write(tmp.path().join(".ax.txt"), "existing").unwrap();
        type_text(&mut app, "r\t\ta\t.a\n");
        assert!(draft(&app)
            .validation_error
            .as_ref()
            .unwrap()
            .contains("exists"));
        assert_eq!(app.pending_ops().len(), 1);
        assert!(app.undo_history.is_empty());
        assert_eq!(
            stdfs::read_to_string(tmp.path().join(".ax.txt")).unwrap(),
            "existing"
        );
    }

    #[test]
    fn no_matches_keep_history_and_unicode_trim_preserves_dotfiles() {
        let (_tmp, mut app) = app_with(&[("e\u{301}abc👩‍🔬.txt", false), (".config", false)]);
        app.show_hidden = true;
        app.refresh_current_dir().unwrap();
        app.current.set_cursor(0);
        type_text(&mut app, "vGr\t\ttxt\n");
        assert!(draft(&app).preview.changes.is_empty());
        assert!(app.undo_history.is_empty());
        key(&mut app, KeyCode::Esc);
        type_text(&mut app, "r1\t1\n");
        let names: Vec<_> = app
            .current
            .buffer
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect();
        assert!(names.contains(&"abc.txt"));
        assert!(names.contains(&"confi"));
    }

    #[test]
    fn sync_rechecks_late_collisions_before_applying_any_renames() {
        let (tmp, mut app) = app_with(&[("1a.txt", false), ("2b.txt", false)]);
        app.current.set_cursor(0);
        type_text(&mut app, "vGr1\n");
        assert_eq!(app.pending_ops().len(), 2);
        stdfs::write(tmp.path().join("b.txt"), "late").unwrap();
        assert!(app.sync().is_err());
        assert!(tmp.path().join("1a.txt").exists());
        assert!(tmp.path().join("2b.txt").exists());
        assert_eq!(
            stdfs::read_to_string(tmp.path().join("b.txt")).unwrap(),
            "late"
        );
    }

    #[test]
    fn rejects_collision_with_a_pending_destination_from_another_directory() {
        let (_tmp, mut app) = app_with(&[("nested", true)]);
        let nested = cwd_path(&app, "nested");
        stdfs::write(nested.join("ax.txt"), "source").unwrap();
        let mut staged = BufferLine::new_empty();
        staged.text = "nested/x.txt".into();
        app.current.buffer.lines.push(staged);
        app.navigate_to(nested).unwrap();
        type_text(&mut app, "vr1\n");
        assert!(draft(&app).validation_error.is_some());
        assert!(app.pending_ops().is_empty());
        assert_eq!(app.global_operations.total_count(), 1);
    }

    #[test]
    fn case_collisions_follow_the_directory() {
        let (tmp, mut app) = app_with(&[("1Foo.txt", false), ("2foo.txt", false)]);
        app.current.set_cursor(0);
        type_text(&mut app, "vGr1");
        assert_eq!(
            draft(&app).preview.error.is_some(),
            tmp.path().join("1foo.txt").exists()
        );
        assert!(app.pending_ops().is_empty());
    }

    #[test]
    fn equivalent_unicode_destinations_conflict() {
        let (_tmp, mut app) = app_with(&[("1é.txt", false), ("2e\u{301}.txt", false)]);
        app.current.set_cursor(0);
        type_text(&mut app, "vGr1\n");
        assert!(draft(&app).preview.error.is_some());
        assert!(!app.is_dirty());
    }

    #[cfg(unix)]
    #[test]
    fn skips_unsupported_names_without_rewriting_them() {
        let (tmp, mut app) = app_with(&[("1file.txt", false), ("2bad\nname", false)]);
        app.current.set_cursor(0);
        type_text(&mut app, "vGr1");
        assert_eq!(draft(&app).skipped, 1);
        key(&mut app, KeyCode::Enter);
        app.sync().unwrap();
        assert!(tmp.path().join("file.txt").exists());
        assert!(tmp.path().join("2bad\nname").exists());
    }

    #[test]
    fn preview_scroll_shortcuts_preserve_input_and_stop_at_the_edges() {
        let names: Vec<_> = (0..12).map(|i| format!("file{i}.txt")).collect();
        let files: Vec<_> = names.iter().map(|s| (s.as_str(), false)).collect();
        let (_tmp, mut app) = app_with(&files);
        app.current.set_cursor(0);
        type_text(&mut app, "vGr\t\tmissing");
        let Mode::BatchRename(state) = &mut app.mode else {
            panic!("expected draft")
        };
        state.page_size = 4;
        for (c, offset) in [('d', 2), ('j', 6), ('j', 8), ('u', 6), ('k', 2), ('k', 0)] {
            handler::handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
            )
            .unwrap();
            assert_eq!(draft(&app).scroll, offset);
            assert_eq!(draft(&app).fields[2], "missing");
        }
        handler::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL),
        )
        .unwrap();
        assert!(draft(&app).fields[2].is_empty());
        assert!(app.pending_ops().is_empty());
    }

    #[test]
    fn mouse_scroll_is_scoped_to_help_and_rename_and_preserves_the_selection() {
        use MouseEventKind::{Moved, ScrollDown, ScrollLeft, ScrollRight, ScrollUp};

        let (_tmp, mut app) =
            app_with(&[("one.txt", false), ("two.txt", false), ("three.txt", false)]);
        app.current.set_cursor(0);
        type_text(&mut app, "vG");
        let selection = app.mode.clone();
        handler::handle_mouse(&mut app, ScrollUp);
        assert_eq!(app.current.cursor, 2);
        handler::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
        )
        .unwrap();
        let Mode::Help(help) = &mut app.mode else {
            panic!("expected help")
        };
        help.max_scroll = 8;
        help.page_size = 4;
        handler::handle_mouse(&mut app, ScrollDown);
        key(&mut app, KeyCode::PageDown);
        handler::handle_mouse(&mut app, ScrollUp);
        assert!(matches!(&app.mode, Mode::Help(help) if help.scroll == 4));
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, selection);

        type_text(&mut app, "r1");
        let initial = draft(&app).clone();
        for (event, offset) in [
            (ScrollUp, 0),
            (ScrollDown, 1),
            (Moved, 1),
            (ScrollDown, 2),
            (ScrollDown, 2),
            (ScrollUp, 1),
            (ScrollUp, 0),
        ] {
            handler::handle_mouse(&mut app, event);
            assert_eq!(draft(&app).scroll, offset);
        }
        handler::handle_mouse(&mut app, ScrollRight);
        assert!(draft(&app).horizontal > 0);
        handler::handle_mouse(&mut app, ScrollLeft);
        assert_eq!(draft(&app), &initial);
        assert_eq!(app.current.cursor, 2);
        assert!(app.pending_ops().is_empty());
    }

    #[test]
    fn preview_is_scrollable_and_handles_small_terminals() {
        let (_tmp, mut app) = app_with(&[
            ("1abc.txt", false),
            ("2long_filename_that_needs_horizontal_scrolling.txt", false),
        ]);
        app.current.set_cursor(0);
        type_text(&mut app, "vGr");
        let mut terminal = Terminal::new(TestBackend::new(120, 16)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, &mut app))
            .unwrap();
        let screen = format!("{:?}", terminal.backend().buffer());
        assert!(screen.contains("0 of 2 files will change"));
        assert_eq!(screen.matches("1abc.txt").count(), 2);
        assert_eq!(screen.matches("2long_filename").count(), 2);

        type_text(&mut app, "\t\tabc\tdef");
        terminal
            .draw(|frame| crate::ui::render(frame, &mut app))
            .unwrap();
        let screen = format!("{:?}", terminal.backend().buffer());
        assert!(screen.contains("1 of 2 files will change"));
        assert!(screen.contains("1abc.txt") && screen.contains("1def.txt"));
        assert_eq!(screen.matches("2long_filename").count(), 2);
        assert!(app.pending_ops().is_empty());
        key(&mut app, KeyCode::Esc);
        type_text(&mut app, "r");
        for (w, h) in [(10, 4), (60, 11), (80, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| crate::ui::render(frame, &mut app))
                .unwrap();
            if h == 11 {
                key(&mut app, KeyCode::PageDown);
                assert_eq!(draft(&app).scroll, 1);
                type_text(&mut app, "1");
                terminal
                    .draw(|frame| crate::ui::render(frame, &mut app))
                    .unwrap();
                assert_eq!(draft(&app).scroll, 1);
                let screen = format!("{:?}", terminal.backend().buffer());
                assert!(screen.contains("Row 2"));
                let second = &app.current.buffer.lines[draft(&app).files[1]].text;
                assert!(screen.contains(second.split('_').next().unwrap()));
            } else if h == 24 {
                let screen = format!("{:?}", terminal.backend().buffer());
                assert!(screen.contains("1abc.txt") && screen.contains(" abc.txt"));
                assert!(screen.contains("2 of 2 files will change"));
                assert_eq!(draft(&app).scroll, 0);
                assert!(!screen.contains("scrolling.txt"));
                for _ in 0..3 {
                    key(&mut app, KeyCode::Right);
                }
                terminal
                    .draw(|frame| crate::ui::render(frame, &mut app))
                    .unwrap();
                assert!(format!("{:?}", terminal.backend().buffer()).contains("scrolling.txt"));
            }
        }
    }
}
