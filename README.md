https://github.com/user-attachments/assets/c5ceecbb-f55b-4d7e-b420-1ead1c1a45d0

https://github.com/user-attachments/assets/7501eeb4-d414-4c74-9ff8-988207e0e594
# Peak File Manager

Peak File Manager (`pk`, also available as `peak-fm`) is a fast, keyboard-first
terminal file manager written in Rust. It combines Miller columns with a
staged, text-editing-inspired workflow: edit directory entries in memory,
review the resulting filesystem operations, then apply them together.

This is an early `0.1.0` release. The core file manager is usable. The
editor, CSV viewer, and Git TUI commands are configurable (see
Configuration); the remaining tool integrations are documented below and are
still intentionally opinionated and hard-coded.

## Highlights

- Parent, current, and preview Miller columns
- Vim-style navigation, inline filename editing, visual selection, and marks
- Staged create, rename, delete, copy, and move operations with global review
- Syntax-highlighted text previews and Kitty-protocol image previews
- Built-in fuzzy file finding plus ripgrep-powered content search
- Built-in audio browser, playback, waveform, metadata, and spectrum views
- Git actions, lazygit, shell commands, zoxide, CSV, FFmpeg, and REAPER workflows

## Current requirements and integrations

### Build requirements

- Rust 1.88 or newer and Cargo
- On Debian/Ubuntu Linux: `libasound2-dev`
- On Fedora Linux: `alsa-lib-devel`

The ALSA development package is needed because audio support is currently built
unconditionally on Linux.

### Terminal recommendations

- A true-color terminal is recommended.
- A Nerd Font is recommended for file icons. Icons can be disabled in the
  display options.
- Inline images require a terminal that implements the Kitty graphics
  protocol. The rest of the application works without it.

### External commands

Basic navigation and filesystem editing do not require the tools below. Each
command enables a specific integration:

| Command or application | Current use |
|---|---|
| `nvim` (configurable) | Default editor for text files, directories, and the FFmpeg job template; override with the `editor` setting or `$VISUAL`/`$EDITOR` |
| `csvlens` (configurable) | Default `.csv` viewer (`csvlens --ignore-case`); override with the `csv_viewer` setting |
| `rg` | Powers content grep (`g`, `G`, and `--grep`) |
| `zoxide` | Powers directory jumping with `z`; browsing also trains its frecency database |
| `git` | Built-in status, pull, push, and commit actions |
| `lazygit` (configurable) | Default Git TUI on `Space`, then `l`; override with the `git_tui` setting |
| `ffprobe` and `ffmpeg` | Media inspection and the FFmpeg editor |
| `open`, `xdg-open`, or `cmd` | Opens non-text files with the platform default |
| `explorer` or the platform opener | Reveals a selected file |
| `xclip` or `wl-copy` | File clipboard support on Linux |
| REAPER | Optional copy-and-focus workflow; Linux focus uses `wmctrl` or `xdotool` |

Audio browsing and playback are built in. They do not require FastSoundFinder
or FFmpeg.

## Themes

Press `Space`, then `c` to open the syntax-theme picker. Use `j`/`k` or the
arrow keys for live preview, `Page Up`/`Page Down` for larger jumps, `Enter` to
save the selection, or `Esc` to cancel.

Peak File Manager includes the legacy `noclownfiesta` TextMate adaptation
previously shipped by `fm`, based on
[No Clown Fiesta by Gustaf Rydholm](https://github.com/aktersnurra/no-clown-fiesta.nvim).
It is the default and retains the same settings key. The audited upstream
revision declares no license, so the bundled adaptation is not covered by
Peak's MIT license; see
[Syntax and Theme Licenses and Provenance Notices](SYNTAX_THEME_LICENSES.md).

Peak also includes Syntect's Base16, InspiredGitHub, and Solarized themes, plus
a curated set from `two-face`: Dracula, GitHub, Gruvbox dark and light, Monokai
Extended, Nord, and One Half dark and light.
[Upstream provenance for those assets is maintained by `two-face`](https://github.com/CosmicHorrorDev/two-face/blob/v0.4.5/generated/acknowledgements_full.md).

To add a personal TextMate theme:

1. Create the theme directory if it does not exist:
   - Unix and macOS: `~/.config/peak-fm/themes`
   - Windows: `%LOCALAPPDATA%\peak-fm\themes`
2. Copy one or more `.tmTheme` files into it. Subdirectories are also scanned.
3. Restart `pk`, then open `Space`, `c` and select the theme.

To author a theme, create a standard TextMate property-list file. This is a
minimal starting point:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>name</key>
  <string>My Theme</string>
  <key>settings</key>
  <array>
    <dict>
      <key>settings</key>
      <dict>
        <key>background</key><string>#101216</string>
        <key>foreground</key><string>#d8dee9</string>
      </dict>
    </dict>
    <dict>
      <key>scope</key><string>comment</string>
      <key>settings</key>
      <dict><key>foreground</key><string>#6b7280</string></dict>
    </dict>
  </array>
</dict>
</plist>
```

The filename without `.tmTheme` is the name stored in settings and shown in
the picker. A personal theme with the same filename as a bundled theme
overrides the bundled copy. Malformed files are skipped and reported in the
startup status.

Themes currently control syntax-preview colors and, when `theme_icons=true`,
the palette used to remap icon colors. They do not recolor the entire TUI or
terminal background, so dark variants are intended for dark terminals and
light variants for light terminals.

## Installation

Peak File Manager is currently installed from source:

```bash
cd path/to/peak-fm
cargo install --path . --locked
```

Cargo installs both commands:

```text
pk          # preferred short command
peak-fm     # full-name fallback if pk collides with another command
```

For a local build without installing:

```bash
cargo build --release --locked
```

## Usage

```text
pk [OPTIONS] [PATH]
peak-fm [OPTIONS] [PATH]
```

| Option | Description |
|---|---|
| `-s`, `--search` | Start in fuzzy file search |
| `-g`, `--grep` | Start in content grep |
| `-f`, `--audio` | Start in the audio browser |
| `-z`, `--zoxide` | Start in zoxide mode (directory jump list) |
| `-p`, `--pick` | Exit after opening a selection, or on `Esc` |
| `-n`, `--nvim` | Emit a selection action for a custom Neovim wrapper |
| `--select FILE` | Preselect a file by name |
| `--cwd DIR` | Lock the search/grep work root to a directory |
| `-h`, `--help` | Print command help |
| `-V`, `--version` | Print the version |

Passing a file as `PATH` opens its parent directory and selects that file.

The `--nvim` mode is an integration mode: it emits an edit, split, vertical
split, or tab action after the TUI exits instead of spawning Neovim itself.
The output is a single line of five tab-separated fields:

```text
action<TAB>path<TAB>line<TAB>col<TAB>cwd
```

`action` is `edit`, `split`, `vsplit`, or `tabedit`; `line` and `col` are
empty when no position is known. Tabs replaced the earlier `:` separator,
which was ambiguous for paths containing colons. Paths containing a tab are
not representable.

## Quick start

1. Run `pk` or `pk path/to/directory`.
2. Navigate with `j`, `k`, `h`, and `l`.
3. Edit names with `i`, `a`, or `A`; create entries with `o`; stage deletions
   with `d`.
4. Press `Ctrl+y` to review and apply all pending operations.
5. Press `Ctrl+g` for context-sensitive help or `Space` for the leader menu.

## Keybindings

### Navigation

| Key | Action |
|---|---|
| `j` / `k`, arrows | Move down / up |
| `h` / `l`, left / right | Parent directory / enter or open |
| `Enter` | Enter a directory, open a file, or play selected audio |
| `t` / `b`, Home / End | Jump to top / bottom |
| `Ctrl+d` / `Ctrl+u` | Half page down / up |
| `Ctrl+f` / `Ctrl+b` | Scroll the preview down / up |
| `-` | Toggle the previous directory |
| `.` | Toggle hidden files |
| `Ctrl+t` | Set the current directory as the work root |

### Editing and staged operations

| Key | Action |
|---|---|
| `i` / `I` | Edit the selected name from the start |
| `a` | Edit before the extension |
| `A` | Edit at the end |
| `c` | Clear the name and enter insert mode |
| `o` / `O` | Create an entry below / above; end with `/` for a directory |
| `d` / `D` | Stage deletion of the selection / all marked files |
| `y` / `Y` | Yank the selection / all marked files |
| `p` | Paste yanked or cut files |
| `u` / `Ctrl+r` | Undo / redo buffer edits |
| `v` | Enter visual selection mode |
| `r` in visual mode | Preview a batch rename |
| `;` | Toggle a mark on the selected file |
| `Ctrl+y` | Review and apply all pending operations |

### Batch rename

Press `v`, extend the selection with `j` or `k`, then press `r`. The preview
shows each eligible filename immediately. As you type, proposed names turn
green in the **After** column and unchanged names stay dim. Peak counts skipped
directories, new entries and unsupported names such as non-UTF-8 filenames.

Use `Tab` / `Shift+Tab` to switch fields and `Ctrl+l` to clear a field.
**Trim start** and **Trim end** remove character counts before **Find** and
**Replace** run. Matching is literal and case-sensitive by default. Press
`Ctrl+t` to toggle case sensitivity. Leave **Replace** blank to remove all
matches. The final extension stays intact, so trimming three characters from
the start of `01_Kick.take.wav` gives `Kick.take.wav`.

Scroll the preview with the mouse wheel or trackpad. Use
`Ctrl+d` / `Ctrl+u` for half a page down / up or
`Ctrl+j` / `Ctrl+k` for a full page down / up. `Page Down` / `Page Up` also
work. Use `←` / `→` for long names. `Esc` returns to the selection.
`Enter` checks for conflicts and stages the whole batch as
one undoable edit. Empty names, invalid filenames and conflicting destinations
block staging. Peak checks the directory for case sensitivity and treats
ambiguous names conservatively when it cannot determine the result. It also
rejects equivalent Unicode spellings. On case-insensitive volumes, sync
treats a case-only rename as an occupied destination.
Press `u` to undo or `Ctrl+y` to review and sync all pending changes.

### Search

| Key | Action |
|---|---|
| `/` | Filter the current directory list |
| `n` / `N` | Next / previous filter match |
| `s` / `S` | Fuzzy find from the work root / current directory |
| `g` / `G` | Content grep from the work root / current directory |
| `r` | Resume the previous find or grep |
| `z` | Jump with zoxide |

### Tools and other actions

| Key | Action |
|---|---|
| `f` | Open the built-in audio browser at the current directory |
| `Ctrl+l` | Play / pause audio in normal mode |
| `e` | Open the current directory in Neovim |
| `Ctrl+o` | Reveal the selected file with the platform file manager |
| `C` | Copy the selected file to the system file clipboard |
| `R` | Copy the selected file and focus REAPER |
| `Shift+P` | Copy the path to the clipboard as text, one per line in visual mode |
| `!` | Run a shell command against the selection or marked files |
| `w` / `#` | Toggle preview wrapping / line numbers |
| `Ctrl+g` | Open help and scroll with `j` / `k` or the mouse wheel |
| `q` | Quit, confirming if staged operations remain |

### Leader menu

Press `Space`, then:

| Key | Action |
|---|---|
| `.` | Toggle hidden files |
| `a` | Open the audio browser |
| `c` | Select a syntax theme |
| `f` | Open the FFmpeg editor for the selected media file |
| `g` | Open the Git menu |
| `i` | Choose file information shown in the list |
| `l` | Open lazygit |
| `p` | Commit all Git changes |
| `q` | Quit |
| `s` / `S` | Set directory / global sort order |
| `t` | Toggle the private trash directory |
| `T` | Permanently empty the trash while browsing it |
| `u` | Open display options |

The Git menu provides status (`s`), pull (`g`), push (`p`), commit staged (`c`),
and commit all (`a`). In the commit prompt, `Ctrl+p` toggles persistent
auto-push and `Enter` commits.

The audio browser renders its own control reference in the UI.

## Filesystem workflow

Directory edits are staged in memory. Peak File Manager compares the edited
buffer with its original snapshot and keeps pending operations when you move
between directories. `Ctrl+y` opens a global confirmation before anything is
applied.

Deleting an entry outside Peak File Manager's private trash moves it into that
trash when the operation is synced. While browsing the trash:

- `x` restores the selected entry.
- `X` restores all marked entries.
- `Ctrl+t` or `Space`, then `T` requests permanent deletion.

Emptying the trash is irreversible.

Cross-volume moves prepare a copy before publishing it at the destination.
If Peak exits after retiring the source name and before publishing the copy,
show hidden entries in the source folder and look for `.peak-fm-move-*`.
Its `recovery.json` records the intended paths and `entry` holds the original.
An interrupted copy can also leave a hidden `.peak-fm-copy-*` directory at the destination.

## Find, grep, and audio scan behavior

Fuzzy find is built in, scans at most ten directory levels, hides hidden files
and directories by default, and respects Git ignore rules. Both find and grep
also recognize `.pkignore` and `.ignore`.

`s` and `g` search from the work root; `S` and `G` search only from the current
directory. Content grep requires `rg`.

Audio mode recursively scans the current directory, skips hidden entries, and
does not apply Git ignore rules. Starting it at a very broad directory can
therefore produce a large scan. A hashed SQLite index is stored per canonical
audio scan root. In audio search or browse mode, press `Shift+L` to toggle
looping for the playing sound. Controls shows whether looping is on or off.

## Shell commands

Press `!` to enter a shell command. Marked files are used when marks exist;
otherwise the selected entry is used.

| Placeholder | Expansion |
|---|---|
| `%f` | All target paths, shell-quoted |
| `%n` | All target basenames, shell-quoted |
| `%d` | Current directory, shell-quoted |
| `%%` | A literal `%` |

Commands run through `sh -c` on Unix and `cmd /C` on Windows.
On Windows, a command is not run when a substituted `%f`, `%n`, or `%d` value
contains `%`, because `cmd.exe` expands percent expressions even inside double
quotes. Literal `%%` and commands that do not substitute the affected value
continue to work.

## Change directory on exit

The application writes its last directory to the system temporary directory as
`peak-fm-lastdir`.

For Bash or Zsh:

```bash
pk() {
    command pk "$@"
    local lastdir
    lastdir="$(cat "${TMPDIR:-/tmp}/peak-fm-lastdir" 2>/dev/null)" || return
    if [ -d "$lastdir" ] && [ "$lastdir" != "$PWD" ]; then
        builtin cd -- "$lastdir"
    fi
}
```

If `pk` already belongs to another program, give the function another name and
call `command peak-fm "$@"` inside it.

For PowerShell:

```powershell
function pk {
    & pk.exe @args
    $lastdir = Get-Content "$env:TEMP\peak-fm-lastdir" -ErrorAction SilentlyContinue
    if ($lastdir -and (Test-Path -LiteralPath $lastdir) -and ($lastdir -ne $PWD.Path)) {
        Set-Location -LiteralPath $lastdir
    }
}
```

## Configuration and state

Settings use a `key=value` file:

- Unix and macOS: `~/.config/peak-fm/settings`
- Windows: `%LOCALAPPDATA%\peak-fm\settings`

| Setting | Default | Description |
|---|---:|---|
| `show_hidden` | `true` | Show hidden entries |
| `wrap_preview` | `false` | Wrap text previews |
| `line_numbers` | `false` | Show preview line numbers |
| `show_icons` | `true` | Show file type icons |
| `colored_icons` | `true` | Color file type icons |
| `theme_icons` | `true` | Map icon colors to the syntax theme |
| `theme` | `noclownfiesta` | Syntax highlighting theme |
| `search_navigate_on_open` | `true` | Navigate to a search result's directory after opening |
| `sort_option` | `name` | Default sort order |
| `git_auto_push` | `false` | Push automatically after a commit |
| `audio_autoplay` | `true` | Start playback when an audio file is selected |
| `audio_loop` | `false` | Repeat the playing sound in the audio browser |
| `audio_normalize` | `false` | Normalize audio waveform playback gain |
| `audio_skip_silence` | `false` | Skip detected silence during playback |
| `audio_volume` | `1.0` | Linear volume, clamped from `0.0` to `4.0` (+12 dB) |
| `audio_analyzer_gradient` | `false` | Use a gradient in the spectrum analyzer |
| `editor` | unset | Editor command line; unset falls back to `$VISUAL`, then `$EDITOR`, then `nvim` |
| `csv_viewer` | unset | CSV viewer command line; unset falls back to `csvlens --ignore-case` |
| `git_tui` | unset | Git TUI command line; unset falls back to `lazygit` |

Tool command lines may contain arguments; quote a path that contains spaces
(`editor="C:\Program Files\Editor\ed.exe" -w`). Vim-family editors (a
program name containing `vim`, or `vi`) additionally receive `--cmd "cd
<work dir>"` and `+<line>` arguments where appropriate; other editors are
invoked with just the file path.

Per-directory sort overrides are stored as managed `dir_sort:<path>=<sort>`
entries.

Other state locations:

- Trash: `~/.local/share/peak-fm/trash` on Unix/macOS,
  `%LOCALAPPDATA%\peak-fm\trash` on Windows
- Personal themes: `~/.config/peak-fm/themes` on Unix/macOS,
  `%LOCALAPPDATA%\peak-fm\themes` on Windows
- Waveforms: `~/.cache/peak-fm/waveforms`
- Audio indexes: the platform cache directory under `peak-fm/audio`
  (`~/.cache` on Linux, `~/Library/Caches` on macOS, `%LOCALAPPDATA%` on
  Windows). An index left in the old config-directory location by a previous
  build is moved automatically.
- Last directory: the system temp directory's `peak-fm-lastdir`

## Current limitations and roadmap

- Media tools (`ffmpeg`/`ffprobe`), `rg`, `zoxide`, and the platform
  open/reveal commands are hard-coded. The editor, CSV viewer, and Git TUI
  are configurable.
- Keybindings are not remappable.
- Kitty is the only supported inline-image protocol.
- Additional image protocols, keybinding configuration, and less opinionated
  platform integrations are planned.

## Development

```bash
cargo fmt --check
cargo check --locked --all-targets
cargo test --locked --all-targets
cargo clippy --locked --all-targets -- -D warnings -D clippy::all
cargo build --locked --release --bins
```

There is currently no hosted CI; the commands above are the expected checks
before every change, and all of them must pass warning-free.

## License

Peak File Manager's original code is available under the [MIT License](LICENSE).
That license does not apply to `src/core/noclownfiesta.tmTheme`. Bundled
third-party syntax and theme assets—and their attribution or license
status—are documented in
[Syntax and Theme Licenses and Provenance Notices](SYNTAX_THEME_LICENSES.md).
Personal themes are loaded from the user's machine, are not distributed with
Peak File Manager, and remain subject to their own terms.
