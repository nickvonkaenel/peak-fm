use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::highlight::{HighlightedLine, Highlighter};
use super::image::{is_image, ImagePreview};
use super::pane::Pane;

const MAX_PREVIEW_LINES: usize = 100;
const MAX_LINE_LENGTH: usize = 500;

/// Check if a file is an audio file by extension
pub fn is_audio_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    matches!(
        ext.as_str(),
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" | "aiff" | "wma"
    )
}

#[derive(Debug, Clone)]
pub enum Preview {
    Directory(Pane),
    File(FilePreview),
    Image(ImagePreview),
    Error(String),
    None,
}

#[derive(Debug, Clone)]
pub struct FilePreview {
    pub path: PathBuf,
    pub lines: Vec<HighlightedLine>,
    pub is_binary: bool,
    pub error: Option<String>,
    pub scroll_offset: usize,
    pub highlight_line: Option<usize>, // Line to highlight (1-indexed)
    pub first_line_num: usize,         // First line number in the preview (1-indexed)
    pub fully_loaded: bool,            // True if entire file has been loaded
    next_offset: u64,
    skip_tail: bool,
}

// Each page has a fixed I/O budget even when a physical line has no newline.
const PAGE_BYTES: u64 = 256 * 1024;
const PREFIX_BYTES: usize = 4 * (MAX_LINE_LENGTH + 1);

impl FilePreview {
    fn empty(path: PathBuf) -> Self {
        Self {
            path,
            lines: Vec::new(),
            is_binary: false,
            error: None,
            scroll_offset: 0,
            highlight_line: None,
            first_line_num: 1,
            fully_loaded: false,
            next_offset: 0,
            skip_tail: false,
        }
    }

    pub fn load(path: PathBuf, max_lines: usize) -> Self {
        let mut preview = Self::empty(path);
        preview.load_more(max_lines);
        preview
    }

    /// Locate up to a quarter-page of preceding lines using rg's line-start offset.
    pub fn load_around_line(
        path: PathBuf,
        target_line: usize,
        offset: u64,
        max_lines: usize,
    ) -> Self {
        let mut preview = Self::empty(path);
        preview.highlight_line = Some(target_line);
        let result = (|| -> io::Result<()> {
            let mut file = File::open(&preview.path)?;
            // Leave at least half the page budget for the match and following lines.
            let start = offset.saturating_sub(PAGE_BYTES / 2);
            file.seek(SeekFrom::Start(start))?;
            let mut prefix = Vec::new();
            (&mut file).take(offset - start).read_to_end(&mut prefix)?;
            if offset >= file.metadata()?.len()
                || prefix.len() as u64 != offset - start
                || (offset != 0 && prefix.last() != Some(&b'\n'))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "File changed since the search. Run the search again.",
                ));
            }
            let mut begin = prefix.len();
            let mut before = 0;
            while begin > 0 && before < max_lines / 4 && before + 1 < target_line {
                let previous = prefix[..begin - 1].iter().rposition(|b| *b == b'\n');
                if previous.is_none() && start > 0 {
                    break;
                }
                begin = previous.map_or(0, |i| i + 1);
                before += 1;
            }
            preview.first_line_num = target_line.saturating_sub(before);
            preview.next_offset = start + begin as u64;
            preview.read_page(file, max_lines)
        })();
        if let Err(error) = result {
            preview.error = Some(error.to_string());
        }
        preview.fully_loaded = true;
        preview
    }

    pub fn load_more(&mut self, additional_lines: usize) {
        if self.fully_loaded {
            return;
        }
        let result = File::open(&self.path).and_then(|file| self.read_page(file, additional_lines));
        if let Err(error) = result {
            self.error = Some(error.to_string());
            self.fully_loaded = true;
        }
    }

    fn read_page(&mut self, mut file: File, max_lines: usize) -> io::Result<()> {
        file.seek(SeekFrom::Start(self.next_offset))?;
        let mut reader = BufReader::new(file);
        let limit = self.next_offset.saturating_add(PAGE_BYTES);
        let mut lines = Vec::new();
        let mut prefix = Vec::new();
        while lines.len() < max_lines && self.next_offset < limit {
            if self.skip_tail {
                let chunk = reader.fill_buf()?;
                if chunk.is_empty() {
                    self.fully_loaded = true;
                    break;
                }
                let newline = chunk.iter().position(|b| *b == b'\n');
                let consumed = newline.map_or(chunk.len(), |i| i + 1);
                reader.consume(consumed);
                self.next_offset += consumed as u64;
                self.skip_tail = newline.is_none();
                continue;
            }
            prefix.clear();
            let read = (&mut reader)
                .take(PREFIX_BYTES as u64)
                .read_until(b'\n', &mut prefix)?;
            if read == 0 {
                self.fully_loaded = true;
                break;
            }
            self.next_offset += read as u64;
            let has_newline = prefix.last() == Some(&b'\n');
            if has_newline {
                prefix.pop();
                if prefix.last() == Some(&b'\r') {
                    prefix.pop();
                }
            }
            self.skip_tail = !has_newline && read == PREFIX_BYTES;
            let text = match std::str::from_utf8(&prefix) {
                Ok(text) if !prefix.contains(&0) => text,
                Err(error)
                    if self.skip_tail && error.error_len().is_none() && !prefix.contains(&0) =>
                {
                    std::str::from_utf8(&prefix[..error.valid_up_to()]).unwrap()
                }
                _ => {
                    self.is_binary = true;
                    self.fully_loaded = true;
                    self.lines.clear();
                    return Ok(());
                }
            };
            let mut line = String::new();
            let mut chars = 0;
            for ch in text.chars() {
                let width = if ch == '\t' { 4 } else { 1 };
                if ch.is_control() {
                    line.extend(std::iter::repeat_n(' ', width.min(MAX_LINE_LENGTH - chars)));
                } else if chars < MAX_LINE_LENGTH {
                    line.push(ch);
                }
                chars += width;
                if chars > MAX_LINE_LENGTH {
                    break;
                }
            }
            if self.skip_tail || chars > MAX_LINE_LENGTH {
                line.push_str("...");
            }
            line.push('\n');
            lines.push(line);
        }
        self.append_lines(&lines);
        Ok(())
    }

    fn append_lines(&mut self, lines: &[String]) {
        if !lines.is_empty() {
            self.lines
                .extend(Highlighter::for_path(&self.path).highlight_lines(lines));
        }
    }
}

/// Load a preview, optionally skipping expensive image loading
pub fn load_preview(
    path: &PathBuf,
    height: usize,
    width: usize,
    show_hidden: bool,
    load_images: bool,
    sort_option: crate::core::SortOption,
) -> Preview {
    if path.is_dir() {
        match crate::fs::read_dir_filtered(path, show_hidden) {
            Ok(mut entries) => {
                sort_option.sort_entries(&mut entries);
                Preview::Directory(Pane::new(path.clone(), entries))
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                Preview::Error("Permission denied".to_string())
            }
            Err(_) => Preview::None,
        }
    } else if path.is_file() {
        // Check if it's an image
        if is_image(path) {
            if load_images {
                match ImagePreview::load(path, width as u16, height as u16) {
                    Ok(img) => return Preview::Image(img),
                    Err(_) => return Preview::None,
                }
            } else {
                // Return None - caller will load later after debounce
                return Preview::None;
            }
        }

        let max_lines = height.max(MAX_PREVIEW_LINES);
        Preview::File(FilePreview::load(path.clone(), max_lines))
    } else {
        Preview::None
    }
}

/// Check if a path is an image file
pub fn is_image_file(path: &PathBuf) -> bool {
    path.is_file() && is_image(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn line(preview: &FilePreview, row: usize) -> String {
        preview.lines[row]
            .spans
            .iter()
            .map(|(s, _)| s.as_str())
            .collect()
    }

    #[test]
    fn oversized_line_has_bounded_first_page_and_resumes_at_next_line() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![b'a'; PAGE_BYTES as usize * 3])
            .unwrap();
        file.write_all(b"\nnext\n").unwrap();
        let mut preview = FilePreview::load(file.path().to_owned(), 10);
        assert_eq!(preview.lines.len(), 1);
        assert!(line(&preview, 0).trim_end().ends_with("..."));
        assert!(preview.next_offset < PAGE_BYTES * 2);
        while !preview.fully_loaded {
            preview.load_more(10);
        }
        assert_eq!(preview.lines.len(), 2);
        assert_eq!(line(&preview, 1).trim_end(), "next");
    }

    #[test]
    fn grep_context_starts_from_matching_byte_offset() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"one\ntwo\nthree\nfour\nfive\n").unwrap();
        let preview = FilePreview::load_around_line(file.path().to_owned(), 4, 14, 4);
        assert_eq!(preview.first_line_num, 3);
        assert_eq!(line(&preview, 1).trim_end(), "four");
    }

    #[test]
    fn grep_context_rejects_offsets_that_no_longer_start_a_line() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"one\ntwo\n").unwrap();
        for offset in [1, 9, 100] {
            let preview = FilePreview::load_around_line(file.path().to_owned(), 2, offset, 4);
            assert!(preview.error.unwrap().contains("File changed"));
        }
    }
}
