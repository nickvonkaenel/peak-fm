//! Dialog rendering - settings, confirms, help screens

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
    Frame,
};

use crate::app::App;
use crate::input::{ConfirmAction, Mode};

pub(super) fn render_help(frame: &mut Frame, area: Rect, app: &mut App) {
    let Mode::Help(help) = &mut app.mode else {
        return;
    };
    let in_search_mode = app.find_state.is_some();
    let in_grep_mode = app.grep_state.is_some();

    // Different help content for search/grep modes vs normal mode
    let (help_text, title) = if in_search_mode || in_grep_mode {
        (
            vec![
                Line::from(Span::styled(
                    "Navigation",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  C-j/C-k  Move selection down/up"),
                Line::from("  ↓/↑      Move selection down/up"),
                Line::from("  C-d/C-u  Half page down/up"),
                Line::from("  C-f/C-b  Scroll preview down/up"),
                Line::from(""),
                Line::from(Span::styled(
                    "Actions",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  Enter    Open selected file"),
                Line::from("  C-n      Navigate to file location"),
                Line::from("  C-p      Play/pause audio (if audio file)"),
                Line::from("  C-x      Remove from zoxide (zoxide mode)"),
                Line::from("  C-a      Boost zoxide score (zoxide mode)"),
                Line::from("  C-r      Prune dead zoxide entries (zoxide mode)"),
                Line::from(""),
                Line::from(Span::styled(
                    "Editing Query",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  Type     Add characters to query"),
                Line::from("  Bksp     Delete last character"),
                Line::from("  C-w      Delete last word"),
                Line::from("  C-l      Clear query"),
                Line::from(""),
                Line::from(Span::styled(
                    "Other",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  C-g      Open settings"),
                Line::from("  Esc      Exit search mode"),
            ],
            if in_grep_mode {
                " Grep Help "
            } else {
                " Search Help "
            },
        )
    } else {
        (
            vec![
                Line::from(Span::styled(
                    "Clipboard",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  Shift+P  Copy path as text to clipboard"),
                Line::from("           Visual mode copies one per line"),
                Line::from("  Shift+C  Copy file to clipboard"),
                Line::from("  Shift+R  Copy file and open REAPER"),
                Line::from(""),
                Line::from(Span::styled(
                    "Navigation",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  j/k      Move cursor down/up"),
                Line::from("  h/l      Navigate out/in (parent/open)"),
                Line::from("  Enter    Open file / play audio"),
                Line::from("  t/b      Jump to top/bottom"),
                Line::from("  -        Toggle previous directory"),
                Line::from("  C-d/C-u  Half page down/up"),
                Line::from("  C-j/C-k  Half page down/up"),
                Line::from("  C-f/C-b  Scroll preview down/up"),
                Line::from(""),
                Line::from(Span::styled(
                    "Editing",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  i/a/A    Insert at start/before ext/end"),
                Line::from("  c        Clear name and edit"),
                Line::from("  o/O      New file/dir below/above"),
                Line::from("  d/D      Delete line / delete marked"),
                Line::from("  y/Y      Yank file / yank marked"),
                Line::from("  p        Paste yanked files"),
                Line::from("  u/C-r    Undo / redo"),
                Line::from("  C-y      Sync changes to disk"),
                Line::from(""),
                Line::from(Span::styled(
                    "Search",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  s/S      Search files (all / cwd)"),
                Line::from("  g/G      Grep content (all / cwd)"),
                Line::from("  r        Resume last search"),
                Line::from("  /        Filter current list"),
                Line::from("  n/N      Next/prev match"),
                Line::from(""),
                Line::from(Span::styled(
                    "Visual Mode",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  v        Enter visual mode"),
                Line::from("  j/k/g/G  Navigate (extends selection)"),
                Line::from("  Esc      Exit visual mode"),
                Line::from("  r        Batch rename selected files"),
                Line::from(""),
                Line::from(Span::styled(
                    "Other",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from("  .        Toggle hidden files"),
                Line::from("  w/#      Toggle wrap / line numbers"),
                Line::from("  ;        Mark/unmark file"),
                Line::from("  !        Shell command on selection (%f %d %n)"),
                Line::from("  space    Leader menu"),
                Line::from("  z        Zoxide jump"),
                Line::from("  e        Open in editor"),
                Line::from("  f        Open audio browser"),
                Line::from("  C-l      Toggle audio playback"),
                Line::from("  C-o      Reveal in Finder"),
                Line::from("  C-t      Set work dir / empty trash"),
                Line::from("  x/X      Restore from trash / restore marked"),
                Line::from("  C-g      Show this help"),
                Line::from("  Esc      Stop audio / clear marks / quit"),
                Line::from("  q        Quit"),
            ],
            " Help ",
        )
    };

    // Center the popup
    let popup_height = (help_text.len() as u16 + 2).min(area.height.saturating_sub(2));
    let popup_width = 54.min(area.width.saturating_sub(2));
    help.page_size = popup_height.saturating_sub(2) as usize;
    help.max_scroll = help_text.len().saturating_sub(help.page_size);
    help.scroll = help.scroll.min(help.max_scroll);
    let popup_x = (area.width.saturating_sub(popup_width)) / 2;
    let popup_y = (area.height.saturating_sub(popup_height)) / 2;
    let popup_area = Rect::new(popup_x, popup_y, popup_width, popup_height);

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    let mut block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    if help.max_scroll > 0 {
        block = block.title_bottom(" j/k or wheel to scroll · Esc to close ");
    }
    let paragraph = Paragraph::new(help_text)
        .scroll((help.scroll as u16, 0))
        .block(block);
    frame.render_widget(paragraph, popup_area);
}

pub(super) fn render_settings(frame: &mut Frame, area: Rect, app: &App) {
    let in_find_mode = app.find_state.is_some();
    let in_grep_mode = app.grep_state.is_some();

    // Build settings text with current state indicators
    let wrap_state = if app.wrap_preview { "on" } else { "off" };
    let line_num_state = if app.line_numbers { "on" } else { "off" };
    let navigate_state = if app.search_navigate_on_open {
        "on"
    } else {
        "off"
    };

    // Different settings for grep mode vs search mode
    let (settings_text, title) = if in_grep_mode {
        // Grep mode: only preview and navigate settings work
        (
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    " Behavior",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled("  n  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Navigate on open   [{}]", navigate_state)),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    " Preview",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled("  w  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Word wrap          [{}]", wrap_state)),
                ]),
                Line::from(vec![
                    Span::styled("  l  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Line numbers       [{}]", line_num_state)),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("  h  ", Style::default().fg(Color::Yellow)),
                    Span::raw("Help"),
                ]),
            ],
            " Grep Settings ",
        )
    } else {
        // Search mode: full settings
        let hidden_state = if in_find_mode {
            if app.find_show_hidden {
                "on"
            } else {
                "off"
            }
        } else if app.show_hidden {
            "on"
        } else {
            "off"
        };
        let gitignore_state = if app.find_use_gitignore { "on" } else { "off" };
        let directories_state = if app.find_show_directories {
            "on"
        } else {
            "off"
        };

        (
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    " Search",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled("  .  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Include hidden     [{}]", hidden_state)),
                ]),
                Line::from(vec![
                    Span::styled("  i  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Use .gitignore     [{}]", gitignore_state)),
                ]),
                Line::from(vec![
                    Span::styled("  d  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Show directories   [{}]", directories_state)),
                ]),
                Line::from(vec![
                    Span::styled("  n  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Navigate on open   [{}]", navigate_state)),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    " Preview",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled("  w  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Word wrap          [{}]", wrap_state)),
                ]),
                Line::from(vec![
                    Span::styled("  l  ", Style::default().fg(Color::Yellow)),
                    Span::raw(format!("Line numbers       [{}]", line_num_state)),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("  h  ", Style::default().fg(Color::Yellow)),
                    Span::raw("Help"),
                ]),
            ],
            " Search Settings ",
        )
    };

    // Calculate popup size based on content
    let popup_width = 36.min(area.width.saturating_sub(4));
    let popup_height = (settings_text.len() as u16 + 2).min(area.height.saturating_sub(4));
    let popup_x = (area.width.saturating_sub(popup_width)) / 2;
    let popup_y = (area.height.saturating_sub(popup_height)) / 2;
    let popup_area = Rect::new(popup_x, popup_y, popup_width, popup_height);

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let paragraph = Paragraph::new(settings_text).block(block);
    frame.render_widget(paragraph, popup_area);
}

fn confirmation_rows(app: &App) -> Vec<(String, Color)> {
    use crate::core::FsOperation;
    let display = |path: &std::path::Path| {
        path.strip_prefix(&app.cwd)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    app.global_operations
        .all_operations()
        .iter()
        .map(|op| match op {
            FsOperation::Create { path, is_dir } => (
                format!(
                    "+ Create {} {}",
                    if *is_dir { "dir" } else { "file" },
                    display(path)
                ),
                Color::Green,
            ),
            FsOperation::Delete { path } => (format!("- Delete {}", display(path)), Color::Red),
            FsOperation::Rename { from, to } => (
                format!("~ Move {} → {}", display(from), display(to)),
                Color::Yellow,
            ),
            FsOperation::Copy { from, to, .. } => (
                format!("c Copy {} → {}", display(from), display(to)),
                Color::Cyan,
            ),
        })
        .collect()
}

pub(super) fn render_sync_confirm(frame: &mut Frame, area: Rect, app: &App, scroll: usize) {
    let op_strings = confirmation_rows(app);
    let header = format!("{} operation(s):", op_strings.len());
    let footer = "Apply changes? y/n";

    // Calculate required width based on content
    let mut max_content_width = header.len();
    max_content_width = max_content_width.max(footer.len());
    for (s, _) in &op_strings {
        max_content_width = max_content_width.max(s.len());
    }

    // Add padding for borders (2) and some internal margin (4)
    let popup_width = ((max_content_width + 6) as u16).min(area.width.saturating_sub(8));

    // Calculate available height for ops (total - header - footer - spacing - borders)
    let max_popup_height = area.height.saturating_sub(4);
    // Fixed lines: header(1) + spacing(1) + spacing(1) + footer(1) + borders(2) = 6
    // When scrolling: add 2 for scroll indicators (up/down)
    let base_fixed = 6; // header + 2 spacing + footer + 2 borders
    let scroll_indicator_lines = 2; // reserve for both up and down indicators
    let max_ops_visible =
        (max_popup_height as usize).saturating_sub(base_fixed + scroll_indicator_lines);

    let needs_scroll = op_strings.len() > max_ops_visible;
    let ops_to_show = if needs_scroll {
        max_ops_visible
    } else {
        op_strings.len()
    };

    // Calculate actual content lines used
    let scroll_lines_used = if needs_scroll { 2 } else { 0 };
    let content_lines = 4 + ops_to_show + scroll_lines_used; // header + 2 spacing + footer + ops + scroll
    let popup_height = (content_lines as u16 + 2).min(max_popup_height);

    let popup_x = (area.width.saturating_sub(popup_width)) / 2;
    let popup_y = (area.height.saturating_sub(popup_height)) / 2;
    let popup_area = Rect::new(popup_x, popup_y, popup_width, popup_height);

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    // Build the content lines
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        header,
        Style::default().add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    // Always reserve space for scroll indicators when scrolling is possible (prevents shift)
    if needs_scroll {
        if scroll > 0 {
            lines.push(Line::from(Span::styled(
                format!("  ↑ {} more above", scroll),
                Style::default().fg(Color::DarkGray),
            )));
        } else {
            lines.push(Line::from("")); // Reserve space
        }
    }

    // Show visible ops with scroll offset
    for (text, color) in op_strings.iter().skip(scroll).take(ops_to_show) {
        if text.is_empty() {
            // Empty line separator
            lines.push(Line::from(""));
        } else {
            let icon_end = text.find(' ').unwrap_or(text.len()).min(text.len());
            lines.push(Line::from(vec![
                Span::styled(&text[..icon_end], Style::default().fg(*color)),
                Span::raw(&text[icon_end..]),
            ]));
        }
    }

    // Always reserve space for scroll indicators when scrolling is possible (prevents shift)
    let remaining = op_strings.len().saturating_sub(scroll + ops_to_show);
    if needs_scroll {
        if remaining > 0 {
            lines.push(Line::from(Span::styled(
                format!("  ↓ {} more below (j/k to scroll)", remaining),
                Style::default().fg(Color::DarkGray),
            )));
        } else {
            lines.push(Line::from("")); // Reserve space
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::raw("Apply changes? "),
        Span::styled(
            "y",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("/"),
        Span::styled(
            "n",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
    ]));

    let block = Block::default()
        .title(" Sync Changes ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(paragraph, popup_area);
}

pub(super) fn render_quit_confirm(frame: &mut Frame, area: Rect, app: &App, scroll: usize) {
    let op_strings = confirmation_rows(app);
    let header = format!("You have {} unsaved change(s):", op_strings.len());
    let footer1 = "Discard and quit? y/n";
    let footer2 = "Save and quit? S";

    // Calculate required width based on content
    let mut max_content_width = header.len();
    max_content_width = max_content_width.max(footer1.len());
    max_content_width = max_content_width.max(footer2.len());
    for (s, _) in &op_strings {
        max_content_width = max_content_width.max(s.len());
    }

    // Add padding for borders (2) and some internal margin (4)
    let popup_width = ((max_content_width + 6) as u16).min(area.width.saturating_sub(8));

    // Calculate available height for ops (total - header - footer - spacing - borders)
    let max_popup_height = area.height.saturating_sub(4);
    // Fixed lines: header(1) + spacing(1) + spacing(1) + 2 footers(2) + borders(2) = 7
    // When scrolling: add 2 for scroll indicators (up/down)
    let base_fixed = 7; // header + 2 spacing + 2 footers + 2 borders
    let scroll_indicator_lines = 2; // reserve for both up and down indicators
    let max_ops_visible =
        (max_popup_height as usize).saturating_sub(base_fixed + scroll_indicator_lines);

    let needs_scroll = op_strings.len() > max_ops_visible;
    let ops_to_show = if needs_scroll {
        max_ops_visible
    } else {
        op_strings.len()
    };

    // Calculate actual content lines used
    let scroll_lines_used = if needs_scroll { 2 } else { 0 };
    let content_lines = 5 + ops_to_show + scroll_lines_used; // header + 2 spacing + 2 footers + ops + scroll
    let popup_height = (content_lines as u16 + 2).min(max_popup_height);

    let popup_x = (area.width.saturating_sub(popup_width)) / 2;
    let popup_y = (area.height.saturating_sub(popup_height)) / 2;
    let popup_area = Rect::new(popup_x, popup_y, popup_width, popup_height);

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    // Build the content lines
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        header,
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    // Always reserve space for scroll indicators when scrolling is possible (prevents shift)
    if needs_scroll {
        if scroll > 0 {
            lines.push(Line::from(Span::styled(
                format!("  ↑ {} more above", scroll),
                Style::default().fg(Color::DarkGray),
            )));
        } else {
            lines.push(Line::from("")); // Reserve space
        }
    }

    // Show visible ops with scroll offset
    for (text, color) in op_strings.iter().skip(scroll).take(ops_to_show) {
        if text.is_empty() {
            // Empty line separator
            lines.push(Line::from(""));
        } else {
            let icon_end = text.find(' ').unwrap_or(text.len()).min(text.len());
            lines.push(Line::from(vec![
                Span::styled(&text[..icon_end], Style::default().fg(*color)),
                Span::raw(&text[icon_end..]),
            ]));
        }
    }

    // Always reserve space for scroll indicators when scrolling is possible (prevents shift)
    let remaining = op_strings.len().saturating_sub(scroll + ops_to_show);
    if needs_scroll {
        if remaining > 0 {
            lines.push(Line::from(Span::styled(
                format!("  ↓ {} more below (j/k to scroll)", remaining),
                Style::default().fg(Color::DarkGray),
            )));
        } else {
            lines.push(Line::from("")); // Reserve space
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::raw("Discard and quit? "),
        Span::styled(
            "y",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        Span::raw("/"),
        Span::styled(
            "n",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::raw("Save and quit? "),
        Span::styled(
            "S",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    let block = Block::default()
        .title(" Unsaved Changes ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Red));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(paragraph, popup_area);
}

pub(super) fn render_confirm(frame: &mut Frame, area: Rect, action: &ConfirmAction) {
    let (title, message) = match action {
        ConfirmAction::EmptyTrash => (
            " Empty Trash ",
            "All items in trash will be permanently deleted.\n\nThis action cannot be undone.",
        ),
    };

    // Calculate popup dimensions
    let popup_width = 48.min(area.width.saturating_sub(4));
    let popup_height = 9.min(area.height.saturating_sub(4));
    let popup_x = (area.width.saturating_sub(popup_width)) / 2;
    let popup_y = (area.height.saturating_sub(popup_height)) / 2;
    let popup_area = Rect::new(popup_x, popup_y, popup_width, popup_height);

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    let lines = vec![
        Line::from(""),
        Line::from(message.lines().next().unwrap_or("")),
        Line::from(""),
        Line::from(message.lines().nth(2).unwrap_or("")),
        Line::from(""),
        Line::from(vec![
            Span::raw("Confirm? "),
            Span::styled(
                "y",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw("/"),
            Span::styled(
                "n",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ];

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Red));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(paragraph, popup_area);
}
