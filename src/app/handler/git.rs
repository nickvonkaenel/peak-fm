//! Git mode key handling

use std::io;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;
use crate::config::Config;
use crate::input::{GitCommitDraft, Mode};

use super::handle_confirm_scroll;

pub(super) fn handle_git(app: &mut App, key: KeyEvent) -> io::Result<()> {
    match (key.code, key.modifiers) {
        // Exit git menu
        (KeyCode::Esc, _)
        | (KeyCode::Char('q'), _)
        | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
            app.mode = Mode::Normal;
        }
        // Status (s)
        (KeyCode::Char('s'), _) => app.open_git_status(),
        // Pull (g)
        (KeyCode::Char('g'), _) => {
            app.git_pull()?;
            app.mode = Mode::Normal;
        }
        // Push (p)
        (KeyCode::Char('p'), _) => {
            app.git_push();
            app.mode = Mode::Normal;
        }
        // Commit staged (c) or all (a)
        (KeyCode::Char('c'), _) => app.open_git_commit(false),
        (KeyCode::Char('a'), _) => app.open_git_commit(true),
        _ => {}
    }

    Ok(())
}

pub(super) fn handle_git_status(
    app: &mut App,
    key: KeyEvent,
    lines: Vec<String>,
    scroll: usize,
) -> io::Result<()> {
    let max_scroll = lines.len().saturating_sub(10);

    // Handle scrolling
    if let Some(new_scroll) = handle_confirm_scroll(key, scroll, max_scroll) {
        app.mode = Mode::GitStatus {
            lines,
            scroll: new_scroll,
        };
        return Ok(());
    }

    match (key.code, key.modifiers) {
        // Exit
        (KeyCode::Esc, _)
        | (KeyCode::Char('q'), _)
        | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
            app.mode = Mode::Normal;
        }
        _ => {}
    }

    Ok(())
}

pub(super) fn handle_git_commit(
    app: &mut App,
    key: KeyEvent,
    mut draft: GitCommitDraft,
) -> io::Result<()> {
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
            app.mode = Mode::Normal;
            return Ok(());
        }
        (KeyCode::Char('p'), KeyModifiers::CONTROL) => {
            draft.auto_push = !draft.auto_push;
            let mut config = Config::load();
            config.git_auto_push = draft.auto_push;
            config.save();
        }
        (KeyCode::Enter, _) => {
            if !draft.message.is_empty() {
                app.git_commit(draft);
            }
            app.mode = Mode::Normal;
            return Ok(());
        }
        (KeyCode::Backspace, _) => {
            draft.message.pop();
        }
        (KeyCode::Char(c), _) => draft.message.push(c),
        _ => return Ok(()),
    }

    app.mode = Mode::GitCommit(draft);
    Ok(())
}
