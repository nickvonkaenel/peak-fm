use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::App;
use crate::core::batch_rename::{valid_filename, RenamePreview};
use crate::fs;
use crate::input::{mode::RenameDraft, Mode};

pub(super) fn open(app: &mut App, anchor: usize) {
    if app.in_trash() {
        app.set_status("Restore files from the trash before batch renaming");
        return;
    }
    let (start, end) = app.visual_selection_range(anchor);
    let buffer = &app.current.buffer;
    let mut files = Vec::new();
    for i in start..=end {
        let Some(line) = buffer.get_line(i) else {
            continue;
        };
        if buffer.is_volumes || line.is_dir || line.id.is_none() {
            continue;
        }
        if line.filename().to_str().is_none() || !valid_filename(&line.text) {
            app.set_status(
                "Batch rename requires UTF-8 filenames without paths or control characters",
            );
            return;
        }
        files.push(i);
    }
    if files.is_empty() {
        app.set_status("Select existing files to rename");
        return;
    }

    app.mode = Mode::BatchRename(Box::new(RenameDraft {
        anchor,
        files,
        fields: Default::default(),
        focus: 0,
        match_case: true,
        scroll: 0,
        page_size: 1,
        horizontal: 0,
        preview: RenamePreview::default(),
        validation_error: None,
    }));
}

pub(super) fn handle(app: &mut App, key: KeyEvent) {
    let Mode::BatchRename(draft) = &mut app.mode else {
        return;
    };
    let input = &mut draft.fields[draft.focus];
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
            app.mode = Mode::Visual {
                anchor: draft.anchor,
            };
            return;
        }
        (KeyCode::Enter, _) => {
            stage(app);
            return;
        }
        (KeyCode::BackTab | KeyCode::Up, _) | (KeyCode::Tab, KeyModifiers::SHIFT) => {
            draft.focus = (draft.focus + draft.fields.len() - 1) % draft.fields.len();
            return;
        }
        (KeyCode::Tab | KeyCode::Down, _) => {
            draft.focus = (draft.focus + 1) % draft.fields.len();
            return;
        }
        (KeyCode::Left, _) => {
            draft.horizontal = draft.horizontal.saturating_sub(8);
            return;
        }
        (KeyCode::Right, _) => {
            draft.horizontal = draft.horizontal.saturating_add(8);
            return;
        }
        (KeyCode::PageDown, _) => {
            draft.scroll = (draft.scroll + draft.page_size)
                .min(draft.preview.changes.len().saturating_sub(draft.page_size));
            return;
        }
        (KeyCode::PageUp, _) => {
            draft.scroll = draft.scroll.saturating_sub(draft.page_size);
            return;
        }
        (KeyCode::Char('t'), KeyModifiers::CONTROL) => draft.match_case = !draft.match_case,
        (KeyCode::Char('u' | 'l'), KeyModifiers::CONTROL) => input.clear(),
        (KeyCode::Backspace, _) | (KeyCode::Char('h'), KeyModifiers::CONTROL) => {
            if let Some((last, _)) = input.grapheme_indices(true).next_back() {
                input.truncate(last);
            }
        }
        (KeyCode::Char(c), mods) if !mods.contains(KeyModifiers::CONTROL) && !c.is_control() => {
            if draft.focus < 2 && (!c.is_ascii_digit() || input.len() >= 4) {
                return;
            }
            input.push(c);
        }
        _ => return,
    }
    let [start, end, find, replace] = &draft.fields;
    draft.scroll = 0;
    draft.horizontal = 0;
    draft.validation_error = None;
    draft.preview = RenamePreview::build(
        &app.current.buffer,
        &draft.files,
        start.parse().unwrap_or(0),
        end.parse().unwrap_or(0),
        find,
        replace,
        draft.match_case,
    );
}

fn stage(app: &mut App) {
    let Mode::BatchRename(draft) = &mut app.mode else {
        return;
    };
    let count = draft.preview.changes.len();
    if draft.preview.error.is_some() || count == 0 {
        return;
    }

    // Use sync's actual ordering and checks, including hidden files, dangling
    // symlinks and operations from other directories. Nothing mutates on error.
    let mut candidate = app.current.buffer.clone();
    for (i, name) in &draft.preview.changes {
        candidate.lines[*i].set_filename(name.as_ref());
    }
    let ops = app.global_operations.operations_with_buffer(&candidate);
    if let Err(error) = fs::validate_global_operations(&ops) {
        draft.validation_error = Some(error);
        return;
    }

    app.save_undo_state();
    app.current.buffer.lines = candidate.lines;
    app.current.buffer.mark_dirty();
    app.mode = Mode::Normal;
    app.refresh_preview();
    app.set_status(format!(
        "Staged {count} rename(s) · u to undo · Ctrl+y to sync"
    ));
}
