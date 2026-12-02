use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::paths::{COPY_STAGING_PREFIX, IGNORE_FILE_NAME, MOVE_STAGING_PREFIX};

/// Encoding selected by ripgrep's default BOM detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrepEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

impl GrepEncoding {
    pub fn bom_len(self) -> u64 {
        match self {
            Self::Utf8 => 0,
            Self::Utf8Bom => 3,
            Self::Utf16Le | Self::Utf16Be => 2,
        }
    }

    pub fn newline(self) -> &'static [u8] {
        match self {
            Self::Utf8 | Self::Utf8Bom => b"\n",
            Self::Utf16Le => b"\n\0",
            Self::Utf16Be => b"\0\n",
        }
    }
}

// Ripgrep reports offsets in its transcoded UTF-8 stream. Resolve UTF-16
// line starts incrementally on the search worker, away from the UI thread.
struct MatchFile {
    path: PathBuf,
    encoding: Option<GrepEncoding>,
    reader: Option<BufReader<File>>,
    line: usize,
    offset: u64,
}

impl MatchFile {
    fn open(root: &Path, path: &Path) -> Self {
        let detected = File::open(root.join(path)).and_then(Self::detect);
        let (encoding, reader) = match detected {
            Ok((encoding, reader)) => (Some(encoding), reader),
            Err(_) => (None, None),
        };
        Self {
            path: path.to_owned(),
            encoding,
            reader,
            line: 1,
            offset: encoding.map_or(0, GrepEncoding::bom_len),
        }
    }

    fn detect(mut file: File) -> io::Result<(GrepEncoding, Option<BufReader<File>>)> {
        let mut bom = [0; 3];
        let encoding = match file.read_exact(&mut bom) {
            Ok(()) => match bom {
                [0xff, 0xfe, _] => GrepEncoding::Utf16Le,
                [0xfe, 0xff, _] => GrepEncoding::Utf16Be,
                [0xef, 0xbb, 0xbf] => GrepEncoding::Utf8Bom,
                _ => GrepEncoding::Utf8,
            },
            // A file shorter than the probe can only yield a plain UTF-8 match.
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => GrepEncoding::Utf8,
            Err(error) => return Err(error),
        };
        let reader = if encoding.newline().len() == 2 {
            file.seek(SeekFrom::Start(encoding.bom_len()))?;
            Some(BufReader::new(file))
        } else {
            None
        };
        Ok((encoding, reader))
    }

    fn locate(&mut self, result: &mut GrepMatch, process: &Mutex<Process>) -> io::Result<()> {
        let encoding = self
            .encoding
            .ok_or_else(|| io::Error::other("could not read the match file encoding"))?;
        result.encoding = encoding;
        let Some(reader) = &mut self.reader else {
            result.byte_offset = result.byte_offset.saturating_add(encoding.bom_len());
            return Ok(());
        };
        let newline = encoding.newline();
        while self.line < result.line_num {
            if process.lock().unwrap().cancelled {
                return Err(io::ErrorKind::Interrupted.into());
            }
            // Keep alignment even if a short OS read splits a code unit.
            let mut unit = [0; 2];
            reader.read_exact(&mut unit)?;
            self.offset += 2;
            self.line += usize::from(unit == newline);
            let bytes = reader.buffer();
            let mut consumed = 0;
            for pair in bytes.chunks_exact(2) {
                if self.line == result.line_num {
                    break;
                }
                consumed += 2;
                self.line += usize::from(pair == newline);
            }
            reader.consume(consumed);
            self.offset += consumed as u64;
        }
        result.byte_offset = self.offset;
        Ok(())
    }
}

/// A single grep match result
#[derive(Debug, Clone)]
pub struct GrepMatch {
    /// File path where match was found
    pub path: PathBuf,
    /// Line number (1-indexed)
    pub line_num: usize,
    /// Column number (1-indexed)
    pub col_num: usize,
    /// Raw on-disk start of the line once resolved by the search worker.
    pub byte_offset: u64,
    pub encoding: GrepEncoding,
    /// The matching line content
    pub line: String,
}

pub(crate) const RESULT_LIMIT: usize = 5000;

#[derive(Default)]
struct Process {
    child: Option<Child>,
    cancelled: bool,
}

struct SearchJob {
    receiver: Receiver<Result<GrepMatch, String>>,
    process: Arc<Mutex<Process>>,
}

impl Drop for SearchJob {
    fn drop(&mut self) {
        let mut process = self.process.lock().unwrap();
        process.cancelled = true;
        if let Some(child) = &mut process.child {
            let _ = child.kill();
        }
    }
}

/// State for grep search mode
pub struct GrepModeState {
    /// The search query
    pub query: String,
    /// All matches found
    pub matches: Vec<GrepMatch>,
    /// Currently selected match index
    pub selected: usize,
    /// Scroll offset for results list
    pub scroll_offset: usize,
    /// Height of results pane
    pub results_height: usize,
    /// Root directory being searched
    pub search_root: PathBuf,
    /// Receiver for background grep results
    grep_receiver: Option<SearchJob>,
    pub error: Option<String>,
    /// Whether grep is still running
    pub searching: bool,
    /// Whether to show hidden files
    pub show_hidden: bool,
    /// Whether to clear old results when first new result arrives
    pending_clear: bool,
}

impl GrepModeState {
    /// Create a new grep mode state
    pub fn new(search_root: PathBuf, show_hidden: bool) -> Self {
        Self {
            query: String::new(),
            matches: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            results_height: 10,
            search_root,
            grep_receiver: None,
            error: None,
            searching: false,
            show_hidden,
            pending_clear: false,
        }
    }

    /// Create a grep mode state with restored results (for resume)
    pub fn with_results(
        search_root: PathBuf,
        query: String,
        matches: Vec<GrepMatch>,
        selected: usize,
        scroll_offset: usize,
        show_hidden: bool,
    ) -> Self {
        Self {
            query,
            matches,
            selected,
            scroll_offset,
            results_height: 10,
            search_root,
            grep_receiver: None,
            error: None,
            searching: false,
            show_hidden,
            pending_clear: false,
        }
    }

    /// Start a new grep search with the current query
    pub fn execute_search(&mut self) {
        self.error = None;
        if self.query.is_empty() {
            self.matches.clear();
            self.searching = false;
            self.grep_receiver = None;
            self.pending_clear = false;
            return;
        }

        // Don't clear matches immediately - wait for first result to reduce flicker.
        // Drop stale lines the new query no longer matches so they don't linger
        // until ripgrep reports back.
        self.retain_query_matches();
        self.pending_clear = true;

        let (tx, rx) = mpsc::sync_channel(256);
        let process = Arc::new(Mutex::new(Process::default()));
        self.grep_receiver = Some(SearchJob {
            receiver: rx,
            process: process.clone(),
        });
        self.searching = true;

        let query = self.query.clone();
        let root = self.search_root.clone();
        let show_hidden = self.show_hidden;

        thread::spawn(move || {
            if let Err(error) = run_ripgrep(&query, &root, show_hidden, &tx, process) {
                let _ = tx.send(Err(error.to_string()));
            }
        });
    }

    /// Regex mirroring ripgrep's --smart-case: case insensitive unless the
    /// query contains an uppercase letter. None if the query is not a valid regex.
    pub fn query_regex(&self) -> Option<regex::Regex> {
        let has_uppercase = self.query.chars().any(|c| c.is_uppercase());
        regex::RegexBuilder::new(&self.query)
            .case_insensitive(!has_uppercase)
            .build()
            .ok()
    }

    /// Keep only existing matches whose line still matches the current query
    fn retain_query_matches(&mut self) {
        match self.query_regex() {
            Some(re) => self.matches.retain(|m| re.is_match(&m.line)),
            None => self.matches.clear(),
        }
        self.selected = 0;
        self.scroll_offset = 0;
    }

    /// Poll for new grep results
    pub fn poll_results(&mut self) -> bool {
        let receiver = match &self.grep_receiver {
            Some(r) => r,
            None => {
                // No active search - if pending_clear with no receiver, clear now
                if self.pending_clear {
                    self.matches.clear();
                    self.selected = 0;
                    self.scroll_offset = 0;
                    self.pending_clear = false;
                }
                return false;
            }
        };

        let mut added = 0;
        let batch_size = 1000;

        loop {
            if added >= batch_size {
                break;
            }

            match receiver.receiver.try_recv() {
                Ok(Err(error)) => self.error = Some(error),
                Ok(Ok(result)) => {
                    // Clear old results on first new result to reduce flicker
                    if self.pending_clear {
                        self.matches.clear();
                        self.selected = 0;
                        self.scroll_offset = 0;
                        self.pending_clear = false;
                    }
                    self.matches.push(result);
                    added += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.searching = false;
                    self.grep_receiver = None;
                    // If search finished with no results, clear now
                    if self.pending_clear {
                        self.matches.clear();
                        self.selected = 0;
                        self.scroll_offset = 0;
                        self.pending_clear = false;
                    }
                    break;
                }
            }
        }

        added > 0
    }

    /// Append a character to the query and auto-search
    pub fn push_char(&mut self, c: char) {
        self.query.push(c);
        self.auto_search();
    }

    /// Remove the last character from the query and auto-search
    pub fn pop_char(&mut self) {
        self.query.pop();
        self.auto_search();
    }

    /// Delete the last word from the query and auto-search
    pub fn delete_word(&mut self) {
        while self.query.ends_with(' ') {
            self.query.pop();
        }
        while !self.query.is_empty() && !self.query.ends_with(' ') {
            self.query.pop();
        }
        self.auto_search();
    }

    /// Clear the query and results
    pub fn clear(&mut self) {
        self.query.clear();
        self.error = None;
        self.matches.clear();
        self.selected = 0;
        self.scroll_offset = 0;
        self.searching = false;
        self.grep_receiver = None;
        self.pending_clear = false;
    }

    /// Auto-search if query is not empty
    fn auto_search(&mut self) {
        if !self.query.is_empty() {
            self.execute_search();
        } else {
            self.clear();
        }
    }

    /// Move selection by delta, optionally wrapping around at boundaries
    pub fn move_selection(&mut self, delta: isize, wrap: bool) {
        let count = self.matches.len();
        if count == 0 {
            return;
        }

        let new_selected = if wrap {
            if delta < 0 {
                let abs_delta = (-delta) as usize;
                if abs_delta > self.selected {
                    // Wrap to bottom
                    count - 1 - (abs_delta - self.selected - 1) % count
                } else {
                    self.selected - abs_delta
                }
            } else {
                let new_pos = self.selected + delta as usize;
                if new_pos >= count {
                    // Wrap to top
                    (new_pos - count) % count
                } else {
                    new_pos
                }
            }
        } else {
            // Clamp to bounds
            if delta < 0 {
                self.selected.saturating_sub((-delta) as usize)
            } else {
                (self.selected + delta as usize).min(count - 1)
            }
        };

        self.selected = new_selected;

        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + self.results_height {
            self.scroll_offset = self.selected - self.results_height + 1;
        }
    }

    /// Get the currently selected match
    pub fn selected_match(&self) -> Option<&GrepMatch> {
        self.matches.get(self.selected)
    }

    /// Get visible results for rendering
    pub fn visible_results(&self) -> Vec<(usize, &GrepMatch)> {
        let start = self.scroll_offset;
        let end = (start + self.results_height).min(self.matches.len());

        (start..end).map(|i| (i, &self.matches[i])).collect()
    }
}

/// Run ripgrep and send results to channel
fn run_ripgrep(
    pattern: &str,
    root: &Path,
    show_hidden: bool,
    tx: &mpsc::SyncSender<Result<GrepMatch, String>>,
    process: Arc<Mutex<Process>>,
) -> io::Result<()> {
    let mut cmd = Command::new("rg");
    cmd.current_dir(root).args([
        "--no-config",
        "--null",
        "--line-number",
        "--column",
        "--byte-offset",
        "--with-filename",
        "--no-heading",
        "--color=never",
        "--smart-case",
        "--max-count=100",
        "--max-columns=500",
        "-e",
        pattern,
    ]);
    if show_hidden {
        cmd.arg("--hidden");
    }
    for prefix in [COPY_STAGING_PREFIX, MOVE_STAGING_PREFIX] {
        cmd.arg("--glob").arg(format!("!**/{prefix}*"));
    }
    for name in [IGNORE_FILE_NAME, ".ignore"] {
        if root.join(name).is_file() {
            cmd.arg("--ignore-file").arg(name);
        }
    }
    cmd.arg("--")
        .arg(".")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    {
        let mut state = process.lock().unwrap();
        if state.cancelled {
            drop(state);
            let _ = child.kill();
            child.wait()?;
            return Ok(());
        }
        state.child = Some(child);
    }

    let diagnostics = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut stderr = BufReader::new(stderr);
        let _ = stderr.by_ref().take(4096).read_to_end(&mut bytes);
        let _ = io::copy(&mut stderr, &mut io::sink());
        String::from_utf8_lossy(&bytes).trim().to_owned()
    });
    let mut reader = BufReader::new(stdout);
    let mut count = 0;
    let result: io::Result<()> = (|| {
        let mut path = Vec::new();
        let mut record = Vec::new();
        let mut current_file: Option<MatchFile> = None;
        while count < RESULT_LIMIT {
            path.clear();
            record.clear();
            if reader.read_until(0, &mut path)? == 0 {
                break;
            }
            if path.pop() != Some(0) {
                break;
            }
            if reader.read_until(b'\n', &mut record)? == 0 {
                break;
            }
            if let Some(mut result) = parse_match(&path, &record) {
                if current_file
                    .as_ref()
                    .is_none_or(|file| file.path != result.path)
                {
                    current_file = Some(MatchFile::open(root, &result.path));
                }
                if let Err(err) = current_file.as_mut().unwrap().locate(&mut result, &process) {
                    if err.kind() == io::ErrorKind::Interrupted {
                        break;
                    }
                    // Keep the match even if the source offset could not be determined.
                    result.byte_offset = u64::MAX;
                }
                if tx.send(Ok(result)).is_err() {
                    break;
                }
                count += 1;
            }
        }
        Ok(())
    })();
    drop(reader);
    let mut child = process.lock().unwrap().child.take().unwrap();
    if result.is_err() || count == RESULT_LIMIT || process.lock().unwrap().cancelled {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let message = diagnostics.join().unwrap_or_default();
    result?;
    if count < RESULT_LIMIT && !matches!(status.code(), Some(0 | 1)) {
        return Err(io::Error::other(if message.is_empty() {
            status.to_string()
        } else {
            message
        }));
    }
    Ok(())
}

fn parse_match(path: &[u8], record: &[u8]) -> Option<GrepMatch> {
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(path))
    };
    #[cfg(not(unix))]
    let path = Path::new(std::str::from_utf8(path).ok()?);
    let mut parts = record.splitn(4, |b| *b == b':');
    let line_num = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
    let col_num = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
    let byte_offset = std::str::from_utf8(parts.next()?).ok()?.parse().ok()?;
    let content = parts.next()?;
    let content = content.strip_suffix(b"\n").unwrap_or(content);
    Some(GrepMatch {
        path: path.strip_prefix(".").unwrap_or(path).to_owned(),
        line_num,
        col_num,
        byte_offset,
        encoding: GrepEncoding::Utf8,
        line: String::from_utf8_lossy(content.strip_suffix(b"\r").unwrap_or(content)).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_separate_from_numeric_fields_and_content() {
        let result = parse_match(b"./a:b.rs", b"12:5:33:key: value\r\n").unwrap();
        assert_eq!(result.path, Path::new("a:b.rs"));
        assert_eq!((result.line_num, result.col_num), (12, 5));
        assert_eq!(result.line, "key: value");
        assert!(parse_match(b"a.rs", b"bad:2:x").is_none());
        assert_eq!(parse_match(b"a.rs", b"1:2:0:\n").unwrap().line, "");
    }

    #[test]
    fn short_utf8_and_missing_match_files_are_distinguished() {
        let root = tempfile::tempdir().unwrap();
        let path = Path::new("short.txt");
        std::fs::write(root.path().join(path), b"ab").unwrap();
        let process = Mutex::<Process>::default();
        let mut result = parse_match(b"short.txt", b"1:1:0:ab\n").unwrap();

        MatchFile::open(root.path(), path)
            .locate(&mut result, &process)
            .unwrap();
        assert_eq!(result.encoding, GrepEncoding::Utf8);
        assert_eq!(result.byte_offset, 0);

        std::fs::remove_file(root.path().join(path)).unwrap();
        assert!(MatchFile::open(root.path(), path)
            .locate(&mut result, &process)
            .is_err());
    }

    #[test]
    fn ripgrep_bom_matches_preview_the_numbered_source_lines() {
        use crate::core::preview::FilePreview;

        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        // U+010A and U+0A01 contain a newline byte without being a newline.
        let long_line = "Ċਁ🙂".repeat(25_000);
        let source = format!("find first🙂\r\n{long_line}\n前🙂\r\nfind deuxième\nfin");
        for encoding in [
            GrepEncoding::Utf16Le,
            GrepEncoding::Utf16Be,
            GrepEncoding::Utf8Bom,
        ] {
            let name = format!("{encoding:?}.txt");
            let raw = match encoding {
                GrepEncoding::Utf16Le => [0xfeff]
                    .into_iter()
                    .chain(source.encode_utf16())
                    .flat_map(u16::to_le_bytes)
                    .collect(),
                GrepEncoding::Utf16Be => [0xfeff]
                    .into_iter()
                    .chain(source.encode_utf16())
                    .flat_map(u16::to_be_bytes)
                    .collect(),
                _ => [b"\xef\xbb\xbf".as_slice(), source.as_bytes()].concat(),
            };
            std::fs::write(dir.path().join(name), raw).unwrap();
        }
        let (tx, rx) = mpsc::sync_channel(16);
        run_ripgrep("find", dir.path(), false, &tx, Default::default()).unwrap();
        drop(tx);
        let matches: Vec<_> = rx.into_iter().map(Result::unwrap).collect();
        assert_eq!(matches.len(), 6);
        for result in matches {
            let preview = FilePreview::load_around_line(
                dir.path().join(result.path),
                result.line_num,
                result.byte_offset,
                result.encoding,
                4,
            );
            assert_eq!(preview.error, None);
            assert!(!preview.is_binary);
            assert_eq!(preview.highlight_line, Some(result.line_num));
            let rows: Vec<String> = preview
                .lines
                .iter()
                .map(|line| line.spans.iter().map(|(s, _)| s.as_str()).collect())
                .collect();
            let index = result.line_num - preview.first_line_num;
            assert_eq!(rows[index].trim_end(), result.line);
            if result.line_num == 4 {
                assert_eq!(preview.first_line_num, 3);
                assert_eq!(rows[0].trim_end(), "前🙂");
                assert_eq!(rows[2].trim_end(), "fin");
            } else {
                assert_eq!(preview.first_line_num, 1);
                assert!(rows[1].trim_end().ends_with("..."));
            }
        }
    }

    #[test]
    fn ripgrep_reports_errors_and_enforces_both_limits() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for file in 0..51 {
            std::fs::write(dir.path().join(file.to_string()), "match\n".repeat(101)).unwrap();
        }
        let run = |pattern| {
            let (tx, rx) = mpsc::sync_channel(RESULT_LIMIT);
            let result = run_ripgrep(pattern, dir.path(), false, &tx, Default::default());
            drop(tx);
            (
                result,
                rx.into_iter().map(Result::unwrap).collect::<Vec<_>>(),
            )
        };
        let (result, matches) = run("match");
        result.unwrap();
        assert_eq!(matches.len(), RESULT_LIMIT);
        assert!(matches
            .iter()
            .all(|m| m.line_num <= 100 && m.byte_offset == (m.line_num as u64 - 1) * 6));
        let (result, matches) = run("absent");
        result.unwrap();
        assert!(matches.is_empty());
        assert!(run("(").0.is_err());
    }

    fn grep_match(line: &str) -> GrepMatch {
        GrepMatch {
            path: PathBuf::from("a.rs"),
            line_num: 1,
            col_num: 1,
            byte_offset: 0,
            encoding: GrepEncoding::Utf8,
            line: line.to_string(),
        }
    }

    #[test]
    fn narrowing_query_drops_stale_lines_immediately() {
        let mut state = GrepModeState::with_results(
            PathBuf::from("/proj"),
            "foo".to_string(),
            vec![
                grep_match("foo bar"),
                grep_match("food"),
                grep_match("Foo baz"),
            ],
            2,
            1,
            false,
        );
        state.query.push_str(" b");
        state.retain_query_matches();
        let lines: Vec<_> = state.matches.iter().map(|m| m.line.as_str()).collect();
        assert_eq!(lines, ["foo bar", "Foo baz"]);
        assert_eq!(state.selected, 0);
        assert_eq!(state.scroll_offset, 0);
    }

    #[test]
    fn invalid_regex_query_clears_stale_lines() {
        let mut state = GrepModeState::with_results(
            PathBuf::from("/proj"),
            "foo(".to_string(),
            vec![grep_match("foo(x)")],
            0,
            0,
            false,
        );
        state.retain_query_matches();
        assert!(state.matches.is_empty());
    }
}
