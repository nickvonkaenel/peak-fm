use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::core::{SortOption, DEFAULT_THEME};
use crate::paths::{config_dir, PRODUCT_NAME, SETTINGS_FILE_NAME};

/// Bumped when the on-disk settings format changes in a way that needs
/// migration. Files without a `version=` line are treated as legacy (v0) and
/// still parse, since every setting is keyed by name.
const CONFIG_VERSION: u32 = 2;

#[derive(Debug, Clone)]
pub struct Config {
    pub show_hidden: bool,
    pub wrap_preview: bool,
    pub line_numbers: bool,
    pub show_icons: bool,
    pub colored_icons: bool,
    pub theme_icons: bool, // When true, map icon colors to theme palette
    pub theme: String,
    /// When true, opening a file from search/grep navigates to the file's directory.
    /// When false (legacy), returns to search/grep mode after closing the file.
    pub search_navigate_on_open: bool,
    pub sort_option: SortOption,
    pub dir_sort_cache: HashMap<PathBuf, SortOption>,
    pub git_auto_push: bool,
    // Audio mode settings
    pub audio_autoplay: bool,
    pub audio_loop: bool,
    pub audio_normalize: bool,
    pub audio_skip_silence: bool,
    pub audio_volume: f32,
    pub audio_analyzer_gradient: bool,
    /// External editor command line. `None` falls back to `$VISUAL`, then
    /// `$EDITOR`, then `nvim`.
    pub editor: Option<String>,
    /// CSV viewer command line. `None` falls back to `csvlens --ignore-case`.
    pub csv_viewer: Option<String>,
    /// Git TUI command line. `None` falls back to `lazygit`.
    pub git_tui: Option<String>,
}

/// Split a configured command line into program + arguments. Double- or
/// single-quoted segments keep their whitespace; quote characters themselves
/// are dropped. Backslash is NOT an escape character, so Windows paths pass
/// through unchanged.
pub fn split_command_line(input: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;

    for c in input.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                in_token = true;
            }
            None if c.is_whitespace() => {
                if in_token {
                    parts.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            None => {
                current.push(c);
                in_token = true;
            }
        }
    }
    if in_token {
        parts.push(current);
    }
    parts
}

impl Default for Config {
    fn default() -> Self {
        Self {
            show_hidden: true,
            wrap_preview: false,
            line_numbers: false,
            show_icons: true,
            colored_icons: true,
            theme_icons: true,
            theme: DEFAULT_THEME.to_string(),
            search_navigate_on_open: true,
            sort_option: SortOption::Name,
            dir_sort_cache: HashMap::new(),
            git_auto_push: false,
            audio_autoplay: true,
            audio_loop: false,
            audio_normalize: false,
            audio_skip_silence: false,
            audio_volume: 1.0,
            audio_analyzer_gradient: false,
            editor: None,
            csv_viewer: None,
            git_tui: None,
        }
    }
}

/// Parse a sort option from its on-disk token.
fn sort_from_str(value: &str) -> Option<SortOption> {
    Some(match value {
        "name" => SortOption::Name,
        "name_desc" => SortOption::NameDesc,
        "date" => SortOption::DateModified,
        "date_asc" => SortOption::DateModifiedAsc,
        "size" => SortOption::Size,
        "size_asc" => SortOption::SizeAsc,
        "ext" => SortOption::Extension,
        "ext_desc" => SortOption::ExtensionDesc,
        _ => return None,
    })
}

/// Serialize a sort option to its on-disk token.
fn sort_to_str(sort: SortOption) -> &'static str {
    match sort {
        SortOption::Name => "name",
        SortOption::NameDesc => "name_desc",
        SortOption::DateModified => "date",
        SortOption::DateModifiedAsc => "date_asc",
        SortOption::Size => "size",
        SortOption::SizeAsc => "size_asc",
        SortOption::Extension => "ext",
        SortOption::ExtensionDesc => "ext_desc",
    }
}

/// Encode a path's platform-native representation for use in a single-line
/// settings record. URL-safe base64 without padding cannot contain the `=`
/// record delimiter or any line terminator.
fn encode_dir_sort_path(path: &Path) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };

    #[cfg(windows)]
    let bytes: Vec<u8> = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect()
    };

    #[cfg(not(any(unix, windows)))]
    let bytes = path.to_string_lossy().as_bytes().to_vec();

    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decode a path written by `encode_dir_sort_path`, rejecting malformed
/// records rather than reinterpreting attacker-controlled text as a path.
fn decode_dir_sort_path(encoded: &str) -> Result<PathBuf, String> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|error| error.to_string())?;

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(std::ffi::OsString::from_vec(bytes).into())
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        if bytes.len() % 2 != 0 {
            return Err("encoded Windows path has an odd byte length".to_string());
        }
        let units = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        Ok(std::ffi::OsString::from_wide(&units).into())
    }

    #[cfg(not(any(unix, windows)))]
    {
        String::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(|error| error.to_string())
    }
}

impl Config {
    fn config_path() -> Option<PathBuf> {
        config_dir().map(|path| path.join(SETTINGS_FILE_NAME))
    }

    /// Load the config, discarding any parse warnings. Used by the many
    /// read-modify-save call sites that only touch a single field.
    pub fn load() -> Self {
        Self::load_with_warnings().0
    }

    /// Load the config and return any non-fatal parse warnings (unknown keys,
    /// malformed values, a newer on-disk version). A missing or unreadable
    /// file is not a warning — it just yields defaults.
    pub fn load_with_warnings() -> (Self, Vec<String>) {
        let Some(path) = Self::config_path() else {
            return (Self::default(), Vec::new());
        };

        let Ok(contents) = fs::read_to_string(&path) else {
            return (Self::default(), Vec::new());
        };

        Self::parse(&contents)
    }

    /// Resolved editor command line: the `editor` setting, else `$VISUAL`,
    /// else `$EDITOR`, else `nvim`.
    pub fn editor_command(&self) -> Vec<String> {
        if let Some(parts) = self.editor.as_deref().map(split_command_line) {
            if !parts.is_empty() {
                return parts;
            }
        }
        for var in ["VISUAL", "EDITOR"] {
            if let Ok(value) = std::env::var(var) {
                let parts = split_command_line(&value);
                if !parts.is_empty() {
                    return parts;
                }
            }
        }
        vec!["nvim".to_string()]
    }

    /// Resolved CSV viewer command line.
    pub fn csv_viewer_command(&self) -> Vec<String> {
        if let Some(parts) = self.csv_viewer.as_deref().map(split_command_line) {
            if !parts.is_empty() {
                return parts;
            }
        }
        vec!["csvlens".to_string(), "--ignore-case".to_string()]
    }

    /// Resolved Git TUI command line.
    pub fn git_tui_command(&self) -> Vec<String> {
        if let Some(parts) = self.git_tui.as_deref().map(split_command_line) {
            if !parts.is_empty() {
                return parts;
            }
        }
        vec!["lazygit".to_string()]
    }

    /// Parse settings from the file contents. Pure (no I/O) so it can be
    /// tested directly. Unknown keys and malformed values are reported as
    /// warnings rather than silently dropped; the affected setting keeps its
    /// default so a single bad line never wipes out the rest.
    fn parse(contents: &str) -> (Self, Vec<String>) {
        let mut config = Self::default();
        let mut warnings = Vec::new();

        // Parse a boolean, warning (and keeping the default) on anything that
        // isn't exactly "true"/"false" instead of treating it as false.
        fn parse_bool(value: &str, key: &str, warnings: &mut Vec<String>) -> Option<bool> {
            match value {
                "true" => Some(true),
                "false" => Some(false),
                other => {
                    warnings.push(format!(
                        "invalid value '{}' for '{}' (expected true or false)",
                        other, key
                    ));
                    None
                }
            }
        }

        for line in contents.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if let Some(value) = line.strip_prefix("version=") {
                match value.parse::<u32>() {
                    Ok(v) if v > CONFIG_VERSION => warnings.push(format!(
                        "settings were written by a newer version of {} (v{} > v{}); \
                         some values may be ignored",
                        PRODUCT_NAME, v, CONFIG_VERSION
                    )),
                    Ok(_) => {}
                    Err(_) => warnings.push(format!("invalid version '{}'", value)),
                }
            } else if let Some(value) = line.strip_prefix("show_hidden=") {
                if let Some(v) = parse_bool(value, "show_hidden", &mut warnings) {
                    config.show_hidden = v;
                }
            } else if let Some(value) = line.strip_prefix("wrap_preview=") {
                if let Some(v) = parse_bool(value, "wrap_preview", &mut warnings) {
                    config.wrap_preview = v;
                }
            } else if let Some(value) = line.strip_prefix("line_numbers=") {
                if let Some(v) = parse_bool(value, "line_numbers", &mut warnings) {
                    config.line_numbers = v;
                }
            } else if let Some(value) = line.strip_prefix("show_icons=") {
                if let Some(v) = parse_bool(value, "show_icons", &mut warnings) {
                    config.show_icons = v;
                }
            } else if let Some(value) = line.strip_prefix("colored_icons=") {
                if let Some(v) = parse_bool(value, "colored_icons", &mut warnings) {
                    config.colored_icons = v;
                }
            } else if let Some(value) = line.strip_prefix("theme_icons=") {
                if let Some(v) = parse_bool(value, "theme_icons", &mut warnings) {
                    config.theme_icons = v;
                }
            } else if let Some(value) = line.strip_prefix("theme=") {
                config.theme = value.to_string();
            } else if let Some(value) = line.strip_prefix("search_navigate_on_open=") {
                if let Some(v) = parse_bool(value, "search_navigate_on_open", &mut warnings) {
                    config.search_navigate_on_open = v;
                }
            } else if let Some(value) = line.strip_prefix("sort_option=") {
                match sort_from_str(value) {
                    Some(s) => config.sort_option = s,
                    None => warnings.push(format!("unknown sort_option '{}'", value)),
                }
            } else if let Some(value) = line.strip_prefix("git_auto_push=") {
                if let Some(v) = parse_bool(value, "git_auto_push", &mut warnings) {
                    config.git_auto_push = v;
                }
            } else if let Some(value) = line.strip_prefix("audio_autoplay=") {
                if let Some(v) = parse_bool(value, "audio_autoplay", &mut warnings) {
                    config.audio_autoplay = v;
                }
            } else if let Some(value) = line.strip_prefix("audio_loop=") {
                if let Some(v) = parse_bool(value, "audio_loop", &mut warnings) {
                    config.audio_loop = v;
                }
            } else if let Some(value) = line.strip_prefix("audio_normalize=") {
                if let Some(v) = parse_bool(value, "audio_normalize", &mut warnings) {
                    config.audio_normalize = v;
                }
            } else if let Some(value) = line.strip_prefix("audio_skip_silence=") {
                if let Some(v) = parse_bool(value, "audio_skip_silence", &mut warnings) {
                    config.audio_skip_silence = v;
                }
            } else if let Some(value) = line.strip_prefix("audio_volume=") {
                match value.parse::<f32>() {
                    Ok(vol) => config.audio_volume = vol.clamp(0.0, 4.0),
                    Err(_) => warnings.push(format!("invalid audio_volume '{}'", value)),
                }
            } else if let Some(value) = line.strip_prefix("audio_analyzer_gradient=") {
                if let Some(v) = parse_bool(value, "audio_analyzer_gradient", &mut warnings) {
                    config.audio_analyzer_gradient = v;
                }
            } else if let Some(value) = line.strip_prefix("editor=") {
                config.editor = (!value.is_empty()).then(|| value.to_string());
            } else if let Some(value) = line.strip_prefix("csv_viewer=") {
                config.csv_viewer = (!value.is_empty()).then(|| value.to_string());
            } else if let Some(value) = line.strip_prefix("git_tui=") {
                config.git_tui = (!value.is_empty()).then(|| value.to_string());
            } else if let Some(value) = line.strip_prefix("dir_sort_b64:") {
                // Format: dir_sort_b64:<base64-native-path>=<sort_option>
                if let Some((encoded_path, sort_str)) = value.split_once('=') {
                    match (decode_dir_sort_path(encoded_path), sort_from_str(sort_str)) {
                        (Ok(path), Some(sort)) => {
                            config.dir_sort_cache.insert(path, sort);
                        }
                        (Err(error), _) => warnings.push(format!(
                            "invalid encoded directory path '{}': {}",
                            encoded_path, error
                        )),
                        (_, None) => warnings.push(format!(
                            "unknown sort '{}' for encoded directory",
                            sort_str
                        )),
                    }
                } else {
                    warnings.push(format!("malformed dir_sort_b64 entry: '{}'", line));
                }
            } else if let Some(value) = line.strip_prefix("dir_sort:") {
                // Format: dir_sort:<path>=<sort_option>
                // Retained for settings written before version 2.
                if let Some((path_str, sort_str)) = value.split_once('=') {
                    match sort_from_str(sort_str) {
                        Some(sort) => {
                            config.dir_sort_cache.insert(PathBuf::from(path_str), sort);
                        }
                        None => warnings.push(format!(
                            "unknown sort '{}' for directory '{}'",
                            sort_str, path_str
                        )),
                    }
                } else {
                    warnings.push(format!("malformed dir_sort entry: '{}'", line));
                }
            } else {
                warnings.push(format!("unknown setting: '{}'", line));
            }
        }

        (config, warnings)
    }

    /// Render the config to its on-disk text form.
    fn serialize(&self) -> String {
        let mut contents = format!(
            "version={}\nshow_hidden={}\nwrap_preview={}\nline_numbers={}\nshow_icons={}\ncolored_icons={}\ntheme_icons={}\ntheme={}\nsearch_navigate_on_open={}\nsort_option={}\ngit_auto_push={}\naudio_autoplay={}\naudio_loop={}\naudio_normalize={}\naudio_skip_silence={}\naudio_volume={}\naudio_analyzer_gradient={}\n",
            CONFIG_VERSION,
            self.show_hidden,
            self.wrap_preview,
            self.line_numbers,
            self.show_icons,
            self.colored_icons,
            self.theme_icons,
            self.theme,
            self.search_navigate_on_open,
            sort_to_str(self.sort_option),
            self.git_auto_push,
            self.audio_autoplay,
            self.audio_loop,
            self.audio_normalize,
            self.audio_skip_silence,
            self.audio_volume,
            self.audio_analyzer_gradient,
        );

        // Tool overrides are only written when set, so the defaults (and
        // their env-var fallbacks) stay live for everyone else.
        for (key, value) in [
            ("editor", &self.editor),
            ("csv_viewer", &self.csv_viewer),
            ("git_tui", &self.git_tui),
        ] {
            if let Some(value) = value {
                contents.push_str(&format!("{}={}\n", key, value));
            }
        }

        // Append directory sort cache.
        for (path, sort) in &self.dir_sort_cache {
            contents.push_str(&format!(
                "dir_sort_b64:{}={}\n",
                encode_dir_sort_path(path),
                sort_to_str(*sort)
            ));
        }

        contents
    }

    pub fn save(&self) {
        let _ = self.save_checked();
    }

    pub fn save_checked(&self) -> io::Result<()> {
        let Some(path) = Self::config_path() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "could not determine the config directory",
            ));
        };
        self.save_to_path(&path)
    }

    fn save_to_path(&self, path: &Path) -> io::Result<()> {
        // Create config directory if needed.
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let contents = self.serialize();

        // Write atomically: write to a temp file then rename over the target,
        // so a crash mid-write can't truncate or corrupt the existing config
        // (which would silently reset every setting on the next load).
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, contents.as_bytes())?;
        if fs::rename(&tmp, path).is_err() {
            // Replacing an existing file via rename is unsupported on some
            // platforms. Fall back to a direct write and clean up the temp.
            let result = fs::write(path, contents.as_bytes());
            let _ = fs::remove_file(&tmp);
            result?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_roundtrips_serialized_config() {
        let mut cfg = Config {
            show_hidden: false,
            theme: "gruvbox".to_string(),
            sort_option: SortOption::Size,
            audio_volume: 3.5,
            audio_loop: true,
            ..Config::default()
        };
        cfg.dir_sort_cache
            .insert(PathBuf::from("/tmp/x"), SortOption::DateModified);

        let (parsed, warnings) = Config::parse(&cfg.serialize());
        assert!(
            warnings.is_empty(),
            "clean config should not warn: {:?}",
            warnings
        );
        assert!(!parsed.show_hidden);
        assert_eq!(parsed.theme, "gruvbox");
        assert_eq!(parsed.sort_option, SortOption::Size);
        assert_eq!(parsed.audio_volume, 3.5);
        assert!(parsed.audio_loop);
        assert_eq!(
            parsed.dir_sort_cache.get(&PathBuf::from("/tmp/x")),
            Some(&SortOption::DateModified)
        );
    }

    #[test]
    fn encoded_dir_sort_path_cannot_inject_tool_setting() {
        let path = PathBuf::from("/tmp/sample\neditor=plain-text\n#\r=:");
        let mut cfg = Config::default();
        cfg.dir_sort_cache.insert(path.clone(), SortOption::Size);

        let serialized = cfg.serialize();
        assert_eq!(
            serialized
                .lines()
                .filter(|line| line.starts_with("dir_sort_b64:"))
                .count(),
            1
        );
        assert!(!serialized.contains("\neditor="));
        assert!(!serialized.contains("\n#"));

        let (parsed, warnings) = Config::parse(&serialized);
        assert!(warnings.is_empty(), "unexpected warnings: {:?}", warnings);
        assert_eq!(parsed.editor, None);
        assert_eq!(parsed.dir_sort_cache.get(&path), Some(&SortOption::Size));
    }

    #[test]
    fn malformed_encoded_dir_sort_path_is_rejected() {
        let (cfg, warnings) = Config::parse("dir_sort_b64:not%base64=name\n");
        assert!(cfg.dir_sort_cache.is_empty());
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("invalid encoded directory path"))
        );
    }

    #[test]
    fn legacy_dir_sort_path_remains_compatible() {
        let path = PathBuf::from("/tmp/legacy");
        let (cfg, warnings) = Config::parse("version=1\ndir_sort:/tmp/legacy=date\n");
        assert!(warnings.is_empty(), "unexpected warnings: {:?}", warnings);
        assert_eq!(
            cfg.dir_sort_cache.get(&path),
            Some(&SortOption::DateModified)
        );
    }

    #[test]
    fn checked_save_reports_directory_errors() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        fs::write(&blocker, "file").unwrap();

        let error = Config::default()
            .save_to_path(&blocker.join("settings"))
            .unwrap_err();

        assert_ne!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn malformed_bool_warns_and_keeps_default() {
        let (cfg, warnings) = Config::parse("show_hidden=yes\nline_numbers=true\n");
        // The bad value is rejected (default true retained), the good one applies.
        assert!(cfg.show_hidden, "bad bool should keep the default (true)");
        assert!(cfg.line_numbers, "valid bool should still apply");
        assert!(warnings.iter().any(|w| w.contains("show_hidden")));
    }

    #[test]
    fn unknown_key_and_sort_warn() {
        let (cfg, warnings) = Config::parse("frobnicate=1\nsort_option=banana\n");
        assert_eq!(cfg.sort_option, SortOption::Name, "bad sort keeps default");
        assert!(warnings.iter().any(|w| w.contains("unknown setting")));
        assert!(warnings.iter().any(|w| w.contains("sort_option")));
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let (_cfg, warnings) = Config::parse("# a comment\n\n   \nshow_hidden=false\n");
        assert!(
            warnings.is_empty(),
            "comments/blanks must not warn: {:?}",
            warnings
        );
    }

    #[test]
    fn newer_version_warns() {
        let (_cfg, warnings) = Config::parse(&format!("version={}\n", CONFIG_VERSION + 1));
        assert!(warnings.iter().any(|w| w.contains("newer version")));
    }

    #[test]
    fn split_command_line_handles_plain_and_quoted_tokens() {
        assert_eq!(
            split_command_line("csvlens --ignore-case"),
            vec!["csvlens", "--ignore-case"]
        );
        assert_eq!(
            split_command_line(r#""C:\Program Files\Editor\ed.exe" -w"#),
            vec![r"C:\Program Files\Editor\ed.exe", "-w"]
        );
        assert_eq!(
            split_command_line("'/opt/my editor/bin/ed' --flag 'a b'"),
            vec!["/opt/my editor/bin/ed", "--flag", "a b"]
        );
        assert_eq!(split_command_line("   "), Vec::<String>::new());
        // Unterminated quote: rest of the string becomes one token.
        assert_eq!(split_command_line("ed \"a b"), vec!["ed", "a b"]);
        // Adjacent quoted/unquoted text stays one token; empty quotes make
        // an empty token only when standalone.
        assert_eq!(split_command_line("pre\"mid\"post"), vec!["premidpost"]);
        assert_eq!(split_command_line("\"\""), vec![""]);
    }

    #[test]
    fn tool_settings_roundtrip_and_default_to_none() {
        let cfg = Config {
            editor: Some("hx".to_string()),
            csv_viewer: Some("visidata --plain".to_string()),
            ..Config::default()
        };
        let (parsed, warnings) = Config::parse(&cfg.serialize());
        assert!(warnings.is_empty(), "unexpected warnings: {:?}", warnings);
        assert_eq!(parsed.editor.as_deref(), Some("hx"));
        assert_eq!(parsed.csv_viewer.as_deref(), Some("visidata --plain"));
        assert_eq!(parsed.git_tui, None);

        // Unset tools are not serialized at all.
        assert!(!Config::default().serialize().contains("editor="));
    }

    #[test]
    fn empty_tool_value_means_unset() {
        let (cfg, warnings) = Config::parse("editor=\ngit_tui=gitui\n");
        assert!(warnings.is_empty());
        assert_eq!(cfg.editor, None);
        assert_eq!(cfg.git_tui.as_deref(), Some("gitui"));
        assert_eq!(cfg.git_tui_command(), vec!["gitui"]);
    }

    #[test]
    fn configured_tools_override_defaults() {
        let cfg = Config {
            editor: Some("\"my ed\" --fast".to_string()),
            git_tui: Some("gitui".to_string()),
            ..Config::default()
        };
        assert_eq!(cfg.editor_command(), vec!["my ed", "--fast"]);
        assert_eq!(cfg.git_tui_command(), vec!["gitui"]);
        assert_eq!(
            Config::default().csv_viewer_command(),
            vec!["csvlens", "--ignore-case"]
        );
    }

    #[test]
    fn legacy_file_without_version_parses_clean() {
        let (cfg, warnings) = Config::parse("show_hidden=false\ntheme=dark\n");
        assert!(!cfg.show_hidden);
        assert_eq!(cfg.theme, "dark");
        assert!(warnings.is_empty());
    }
}
