// Allow stylistic clippy lints that don't affect correctness
#![allow(clippy::uninlined_format_args)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::ptr_arg)] // &PathBuf vs &Path - not worth changing everywhere

mod app;
mod config;
mod core;
mod fs;
mod input;
mod paths;
mod ui;

use std::io::{self, stdout};
use std::path::PathBuf;
use std::time::Duration;

use crossterm::cursor::SetCursorStyle;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use app::App;
use input::Mode;
use paths::{LAST_DIR_FILE_NAME, PRODUCT_NAME};

struct Args {
    path: PathBuf,
    search: bool,
    grep: bool,
    audio: bool,
    zoxide: bool,
    pick: bool,
    nvim: bool,
    select: Option<String>,
    cwd: Option<PathBuf>,
}

fn parse_args() -> io::Result<Args> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from(args: impl IntoIterator<Item = String>) -> io::Result<Args> {
    let mut args = args.into_iter();
    let mut path: Option<PathBuf> = None;
    let mut search = false;
    let mut grep = false;
    let mut audio = false;
    let mut zoxide = false;
    let mut pick = false;
    let mut nvim = false;
    let mut select: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-s" | "--search" => search = true,
            "-g" | "--grep" => grep = true,
            "-f" | "--audio" => audio = true,
            "-z" | "--zoxide" => zoxide = true,
            "-p" | "--pick" => pick = true,
            "-n" | "--nvim" => nvim = true,
            "--select" => {
                select = args.next();
            }
            "--cwd" => {
                cwd = args.next().map(|p| {
                    let path = PathBuf::from(p);
                    path.canonicalize().unwrap_or(path)
                });
            }
            "-h" | "--help" => {
                eprintln!("{} {}", PRODUCT_NAME, env!("CARGO_PKG_VERSION"));
                eprintln!();
                eprintln!("Usage: pk [OPTIONS] [PATH]");
                eprintln!("       peak-fm [OPTIONS] [PATH]");
                eprintln!();
                eprintln!("Options:");
                eprintln!("  -s, --search    Start in search mode (fuzzy file search)");
                eprintln!("  -g, --grep      Start in grep mode (content search)");
                eprintln!("  -f, --audio     Start in audio mode (audio file browser)");
                eprintln!("  -z, --zoxide    Start in zoxide mode (directory jump list)");
                eprintln!("  -p, --pick      Picker mode: quit on Esc or after opening");
                eprintln!("  -n, --nvim      Emit a selection for a Neovim wrapper");
                eprintln!(
                    "                  Keys: Enter=edit, Ctrl+s=split, Ctrl+v=vsplit, Ctrl+t=tab"
                );
                eprintln!("  --select FILE   Pre-select a file by name");
                eprintln!("  --cwd DIR       Lock search/grep to this directory");
                eprintln!("  -h, --help      Show this help message");
                eprintln!("  -V, --version   Show the version");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("peak-fm {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ if !arg.starts_with('-') => {
                path = Some(PathBuf::from(arg));
            }
            _ => {
                eprintln!("Unknown option: {}", arg);
                std::process::exit(1);
            }
        }
    }

    let path = match path {
        Some(p) => p.canonicalize().unwrap_or(p),
        None => std::env::current_dir()?,
    };

    // If path is a file, use its parent as the directory and select the file
    let (path, select) = if path.is_file() {
        let filename = path.file_name().map(|s| s.to_string_lossy().to_string());
        let parent = path.parent().map(|p| p.to_path_buf()).unwrap_or(path);
        (parent, select.or(filename))
    } else {
        (path, select)
    };

    Ok(Args {
        path,
        search,
        grep,
        audio,
        zoxide,
        pick,
        nvim,
        select,
        cwd,
    })
}

struct TerminalSession;

impl TerminalSession {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let session = Self;
        execute!(stdout(), EnterAlternateScreen)?;
        Ok(session)
    }

    fn restore() {
        // Release mouse reporting on errors and panics before restoring raw mode.
        let _ = execute!(stdout(), DisableMouseCapture);
        let _ = disable_raw_mode();
        let _ = execute!(
            stdout(),
            LeaveAlternateScreen,
            SetCursorStyle::DefaultUserShape,
            crossterm::cursor::Show
        );
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        Self::restore();
    }
}

pub fn run_cli() -> io::Result<()> {
    let args = parse_args()?;
    let mut app = App::new(args.path, args.pick, args.nvim, args.select, args.cwd)?;

    // Restore the terminal before the default panic output runs. Without
    // this, any panic leaves the user's shell in raw mode inside the
    // alternate screen, with the panic message invisible.
    let default_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        TerminalSession::restore();
        default_panic_hook(info);
    }));

    // Enable raw mode and alternate screen with true color support
    let session = TerminalSession::enter()?;

    // Create terminal with crossterm backend
    let backend = CrosstermBackend::new(stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    // Start in requested mode
    if args.search {
        app.enter_find_mode();
    } else if args.grep {
        app.enter_grep_mode();
    } else if args.audio {
        app.enter_audio_mode();
    } else if args.zoxide {
        app.enter_zoxide_mode();
    }

    let result = run(&mut terminal, &mut app);

    drop(session);

    // Output nvim result if in nvim mode
    if let Some(action) = &app.nvim_result {
        // Include work_dir in output so neovim can update its working directory
        let cwd_str = clean_path_str(&app.work_dir);
        println!("{}", format_nvim_output(action, &cwd_str));
    }

    // Write last directory to temp file for shell wrapper
    let lastdir_path = std::env::temp_dir().join(LAST_DIR_FILE_NAME);
    let cwd_str = app.cwd.to_string_lossy().to_string();
    // Remove Windows extended-length path prefix for shell compatibility
    #[cfg(target_os = "windows")]
    let cwd_str = cwd_str
        .strip_prefix(r"\\?\")
        .map(str::to_string)
        .unwrap_or(cwd_str);
    write_last_dir(&lastdir_path, &cwd_str);

    result
}

/// Render a path for external consumers, stripping the Windows
/// extended-length prefix (`\\?\`).
fn clean_path_str(path: &std::path::Path) -> String {
    let path_str = path.display().to_string();
    #[cfg(target_os = "windows")]
    {
        if let Some(stripped) = path_str.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    path_str
}

/// Render the `--nvim` integration line for a picked action.
///
/// Output format (v1): five tab-separated fields
/// `action<TAB>path<TAB>line<TAB>col<TAB>cwd`, where `action` is one of
/// `edit`, `split`, `vsplit`, or `tabedit`, and `line`/`col` are empty when
/// no position is known. Tabs replaced the previous `:` separator because
/// paths routinely contain colons (Windows drive letters, timestamped
/// names); a path containing a tab is not representable.
fn format_nvim_output(action: &app::NvimAction, cwd: &str) -> String {
    use app::NvimAction;
    let (verb, path, pos) = match action {
        NvimAction::Edit(path, pos) => ("edit", path, pos),
        NvimAction::Split(path, pos) => ("split", path, pos),
        NvimAction::Vsplit(path, pos) => ("vsplit", path, pos),
        NvimAction::Tab(path, pos) => ("tabedit", path, pos),
    };
    let (line, col) = match pos {
        Some((line, col)) => (line.to_string(), col.to_string()),
        None => (String::new(), String::new()),
    };
    format!(
        "{}\t{}\t{}\t{}\t{}",
        verb,
        clean_path_str(path),
        line,
        col,
        cwd
    )
}

/// Write the exit directory for the shell-integration wrapper. On Unix the
/// file lives in the shared temp directory, so never follow a symlink that
/// another user may have planted at that path.
fn write_last_dir(path: &std::path::Path, contents: &str) {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .and_then(|mut file| file.write_all(contents.as_bytes()));
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::write(path, contents.as_bytes());
    }
}

fn run(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> io::Result<()> {
    let mut last_blinking_cursor = None;
    let mut mouse_captured = false;
    loop {
        // Check if terminal needs to be reinitialized (after opening editor)
        if app.needs_reinit {
            // Re-enter raw mode and alternate screen
            enable_raw_mode()?;
            execute!(io::stdout(), EnterAlternateScreen)?;
            terminal.clear()?;
            last_blinking_cursor = None;
            app.needs_reinit = false;
            // Refresh preview in case file was modified
            app.refresh_preview();
        }

        // Poll background scanner in find mode
        app.poll_find_scanner();

        // Poll grep results
        app.poll_grep_results();

        // Check for debounced image loading
        app.check_pending_image();

        // Check for background git operations
        app.check_pending_git();

        // Poll audio mode for scan/waveform updates
        app.poll_audio_mode();

        // Leave native terminal selection and scrolling alone outside these panels.
        let capture = matches!(app.mode, Mode::BatchRename(_) | Mode::Help(_));
        if capture != mouse_captured {
            if capture {
                execute!(stdout(), EnableMouseCapture)?;
            } else {
                execute!(stdout(), DisableMouseCapture)?;
            }
            mouse_captured = capture;
        }

        app.clear_expired_status();
        terminal.draw(|frame| ui::render(frame, app))?;

        // Render any pending images after the frame
        ui::render_pending_image();

        // Set cursor style based on mode (after frame is rendered to avoid flicker)
        let blinking_cursor = app.find_state.is_some()
            || app.grep_state.is_some()
            || app.audio_state.is_some()
            || matches!(
                app.mode,
                Mode::Insert
                    | Mode::Search(_)
                    | Mode::Command
                    | Mode::GitCommit(_)
                    | Mode::BatchRename(_)
            );
        if last_blinking_cursor != Some(blinking_cursor) {
            let cursor_style = if blinking_cursor {
                SetCursorStyle::BlinkingBar
            } else {
                SetCursorStyle::DefaultUserShape
            };
            execute!(stdout(), cursor_style)?;
            last_blinking_cursor = Some(blinking_cursor);
        }

        // Give streamed index pages and incremental searches another slice promptly.
        let audio = app.audio_state.as_ref();
        let poll_timeout =
            if audio.is_some_and(|s| s.filter_pending() || (s.db_loaded && !s.scan_complete)) {
                Duration::from_millis(4)
            } else if audio.is_some_and(|s| s.is_playing()) {
                Duration::from_millis(16) // ~60 FPS
            } else {
                Duration::from_millis(50) // ~20 FPS
            };

        if event::poll(poll_timeout)? {
            match event::read()? {
                // Only process key press events to avoid double input on Windows
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    app::handler::handle_key(app, key)?;
                }
                Event::Mouse(mouse) => app::handler::handle_mouse(app, mouse.kind),
                _ => {}
            }
        }

        if app.should_quit {
            break;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use app::NvimAction;

    fn args(list: &[&str]) -> Args {
        parse_args_from(list.iter().map(|s| s.to_string())).unwrap()
    }

    #[test]
    fn parse_args_defaults_to_current_dir_and_no_modes() {
        let parsed = args(&[]);
        assert_eq!(parsed.path, std::env::current_dir().unwrap());
        assert!(!parsed.search && !parsed.grep && !parsed.audio && !parsed.zoxide);
        assert!(!parsed.pick && !parsed.nvim);
        assert!(parsed.select.is_none());
        assert!(parsed.cwd.is_none());
    }

    #[test]
    fn parse_args_recognizes_short_and_long_flags() {
        let parsed = args(&["-s", "--grep", "-f", "--zoxide", "-p", "--nvim"]);
        assert!(parsed.search && parsed.grep && parsed.audio && parsed.zoxide);
        assert!(parsed.pick && parsed.nvim);
    }

    #[test]
    fn parse_args_takes_select_value() {
        let parsed = args(&["--select", "notes.txt"]);
        assert_eq!(parsed.select.as_deref(), Some("notes.txt"));
    }

    #[test]
    fn parse_args_keeps_noncanonicalizable_cwd_verbatim() {
        let parsed = args(&["--cwd", "definitely-not-a-real-dir-xyz"]);
        assert_eq!(
            parsed.cwd,
            Some(PathBuf::from("definitely-not-a-real-dir-xyz"))
        );
    }

    #[test]
    fn parse_args_file_path_selects_file_in_parent() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pick-me.txt");
        std::fs::write(&file, "x").unwrap();

        let parsed = args(&[file.to_str().unwrap()]);
        assert_eq!(parsed.path, dir.path().canonicalize().unwrap());
        assert_eq!(parsed.select.as_deref(), Some("pick-me.txt"));
    }

    #[test]
    fn parse_args_explicit_select_wins_over_file_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();

        let parsed = args(&["--select", "b.txt", file.to_str().unwrap()]);
        assert_eq!(parsed.select.as_deref(), Some("b.txt"));
    }

    #[test]
    fn nvim_output_is_tab_separated_with_position() {
        let action = NvimAction::Edit(PathBuf::from("a.rs"), Some((12, 3)));
        assert_eq!(
            format_nvim_output(&action, "/work"),
            "edit\ta.rs\t12\t3\t/work"
        );
    }

    #[test]
    fn nvim_output_leaves_position_fields_empty_without_position() {
        let action = NvimAction::Tab(PathBuf::from("b.rs"), None);
        assert_eq!(format_nvim_output(&action, "/w"), "tabedit\tb.rs\t\t\t/w");
    }

    #[test]
    fn nvim_output_survives_colons_in_paths() {
        // The old colon-separated format was ambiguous for exactly this input.
        let action = NvimAction::Split(PathBuf::from("take:2022-01-01:final.wav"), Some((1, 1)));
        let line = format_nvim_output(&action, "/w");
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(
            fields,
            ["split", "take:2022-01-01:final.wav", "1", "1", "/w"]
        );
    }

    #[test]
    fn nvim_output_verbs_match_documented_format() {
        let path = PathBuf::from("x");
        for (action, verb) in [
            (NvimAction::Edit(path.clone(), None), "edit"),
            (NvimAction::Split(path.clone(), None), "split"),
            (NvimAction::Vsplit(path.clone(), None), "vsplit"),
            (NvimAction::Tab(path.clone(), None), "tabedit"),
        ] {
            assert!(format_nvim_output(&action, "/w").starts_with(&format!("{}\t", verb)));
        }
    }
}
