//! Produce staged filename edits without touching the filesystem.

use std::collections::HashSet;
use std::path::Path;

use regex::{NoExpand, RegexBuilder};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

use super::buffer::Buffer;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenamePreview {
    pub changes: Vec<(usize, String)>,
    pub error: Option<String>,
}

impl RenamePreview {
    pub fn build(
        buffer: &Buffer,
        files: &[usize],
        trim_start: usize,
        trim_end: usize,
        find: &str,
        replace: &str,
        match_case: bool,
        case_sensitive_dir: bool,
    ) -> Self {
        let mut preview = Self::default();
        let pattern = if find.is_empty() {
            None
        } else {
            let Ok(pattern) = RegexBuilder::new(&regex::escape(find))
                .case_insensitive(!match_case)
                .build()
            else {
                preview.error = Some("Find text is too long".into());
                return preview;
            };
            Some(pattern)
        };

        for &index in files {
            let name = &buffer.lines[index].text;
            // Keep the separator as well, including the trailing dot in "file.".
            let split = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
            let (stem, suffix) = name.split_at(split);
            let mut chars = stem.graphemes(true);
            if trim_start > 0 {
                chars.nth(trim_start - 1);
            }
            if trim_end > 0 {
                chars.nth_back(trim_end - 1);
            }
            let stem = chars.as_str();
            let mut new_name = match &pattern {
                Some(re) => re.replace_all(stem, NoExpand(replace)).into_owned(),
                None => stem.to_owned(),
            };
            if new_name.trim().is_empty() {
                preview.error = Some(format!("Empty name for '{name}'"));
                return preview;
            }
            new_name.push_str(suffix);
            if new_name == *name {
                continue;
            }
            if !valid_filename(&new_name) {
                preview.error = Some(format!("Invalid filename '{new_name}'"));
                return preview;
            }
            preview.changes.push((index, new_name));
        }

        if preview.changes.is_empty() {
            return preview;
        }

        // Only reserve the final names. A chain such as aa -> a, aaa -> aa
        // is safe when sync orders it by dependency.
        // Compare canonically equivalent Unicode spellings even on volumes
        // that permit both. Never normalize the actual filename.
        let name_key = |name: &str| {
            let normalized: String = name.nfc().collect();
            if case_sensitive_dir {
                normalized
            } else {
                normalized.to_uppercase()
            }
        };
        let mut targets = HashSet::new();
        for (_, name) in &preview.changes {
            if !targets.insert(name_key(name)) {
                preview.error = Some(format!("Multiple files would become '{name}'"));
                return preview;
            }
        }
        let changing: HashSet<_> = preview.changes.iter().map(|(i, _)| *i).collect();
        for (i, line) in buffer.lines.iter().enumerate() {
            if !changing.contains(&i)
                && targets.contains(&name_key(line.text.trim_end_matches('/')))
            {
                preview.error = Some(format!("'{}' already exists in the buffer", line.text));
                break;
            }
        }
        preview
    }
}

pub fn valid_filename(name: &str) -> bool {
    if matches!(
        name,
        crate::paths::TRASH_INDEX_FILE_NAME | crate::paths::TRASH_LOCK_FILE_NAME
    ) || Path::new(name).file_name() != Some(name.as_ref())
        || name.chars().any(char::is_control)
    {
        return false;
    }
    #[cfg(windows)]
    {
        let base = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        if name.contains(['<', '>', ':', '"', '|', '?', '*'])
            || name.ends_with([' ', '.'])
            || matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (base.starts_with("COM") || base.starts_with("LPT"))
                && matches!(
                    base.get(3..),
                    Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
                )
        {
            return false;
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    return name.encode_utf16().count() <= 255;
    #[cfg(not(any(windows, target_os = "macos")))]
    return name.len() <= 255;
}
