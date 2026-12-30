use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Stylize},
    text::Line,
    widgets::{Block, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::core::buffer::Buffer;
use crate::input::mode::RenameDraft;

pub(super) fn render(frame: &mut Frame, buffer: &Buffer, draft: &mut RenameDraft) {
    let area = frame.area();
    let skipped = if draft.skipped == 0 {
        String::new()
    } else {
        format!(" · {} skipped", draft.skipped)
    };
    let block = Block::bordered()
        .title(format!(
            " Batch rename · {} files{skipped} · extensions preserved ",
            draft.files.len()
        ))
        .border_style(Color::Cyan);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 9 || inner.width < 28 {
        frame.render_widget(Paragraph::new("Enlarge terminal or Esc to cancel"), inner);
        return;
    }
    let [fields, case, status, preview, keys] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(2),
        Constraint::Length(1),
    ])
    .areas(inner);

    for (i, label) in ["Trim start", "Trim end", "Find", "Replace"]
        .into_iter()
        .enumerate()
    {
        let active = i == draft.focus;
        let row = Rect::new(fields.x, fields.y + i as u16, fields.width, 1);
        let [title, value] =
            Layout::horizontal([Constraint::Length(14), Constraint::Min(1)]).areas(row);
        let label = if active {
            format!(" › {label}").yellow().bold()
        } else {
            format!("   {label}").cyan()
        };
        frame.render_widget(label, title);
        let text = &draft.fields[i];
        let width = text.width();
        let offset = width.saturating_sub(value.width as usize - 1);
        if text.is_empty() && i < 2 {
            frame.render_widget("0".dark_gray(), value);
        } else {
            frame.render_widget(
                Paragraph::new(text.as_str()).scroll((0, offset as u16)),
                value,
            );
        }
        if active {
            frame.set_cursor_position((value.x + (width - offset) as u16, value.y));
        }
    }
    let toggle = if draft.match_case { "on" } else { "off" };
    frame.render_widget(
        Line::from(format!("   Match case {toggle}  Ctrl+t to toggle")).cyan(),
        case,
    );

    let changes = &draft.preview.changes;
    let count = changes.len();
    draft.page_size = preview.height as usize - 1;
    draft.scroll = draft.scroll.min(count.saturating_sub(draft.page_size));
    let end = (draft.scroll + draft.page_size).min(count);
    let error = draft
        .preview
        .error
        .as_ref()
        .or(draft.validation_error.as_ref());
    let message = if let Some(error) = error {
        format!(" {error}").red()
    } else if count == 0 {
        " No changes".to_owned().dark_gray()
    } else if count > draft.page_size {
        format!(" {}–{end} of {count} changes", draft.scroll + 1).green()
    } else {
        format!(" {count} of {} files will change", draft.files.len()).green()
    };
    frame.render_widget(message, status);

    let rows = &changes[draft.scroll..end];
    let columns = Layout::horizontal([Constraint::Ratio(1, 2); 2])
        .spacing(2)
        .split(preview);
    let max_width = rows
        .iter()
        .map(|(i, name)| buffer.lines[*i].text.width().max(name.width()))
        .max()
        .unwrap_or_default();
    let overflow = max_width.saturating_sub(columns[0].width as usize) as u16;
    draft.horizontal = draft.horizontal.min(overflow);
    for (col, title) in ["Before", "After"].iter().enumerate() {
        let [header, names] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(columns[col]);
        let hint = if overflow > 0 { "  ←/→ scroll" } else { "" };
        frame.render_widget(format!("{title}{hint}").bold(), header);
        for (row, (i, name)) in rows.iter().enumerate() {
            let name = if col == 0 {
                &buffer.lines[*i].text
            } else {
                name
            };
            let offset = draft
                .horizontal
                .min(name.width().saturating_sub(names.width as usize) as u16);
            let line = Paragraph::new(name.as_str()).scroll((0, offset));
            let rect = Rect::new(names.x, names.y + row as u16, names.width, 1);
            let line = if error.is_some() {
                line.dark_gray()
            } else if col == 0 {
                line
            } else {
                line.green()
            };
            frame.render_widget(line, rect);
        }
    }
    frame.render_widget(
        Line::from(" Tab fields  Enter stage  Esc cancel  Ctrl+u clear  PgUp/PgDn preview").cyan(),
        keys,
    );
}
