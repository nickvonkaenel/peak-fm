# Changelog

Notable changes to Peak File Manager. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

### Added

- Visual-mode `r` previews batch renames with start and end trimming,
  case-sensitive or case-insensitive literal replacement, and collision checks.
- `editor`, `csv_viewer`, and `git_tui` settings: each takes a full command
  line (quotes supported for paths with spaces). The editor falls back to
  `$VISUAL`, then `$EDITOR`, then `nvim`; the CSV viewer to
  `csvlens --ignore-case`; the Git TUI to `lazygit`. Vim-family editors keep
  the `--cmd "cd <work dir>"` and `+<line>` behavior; other editors receive
  just the file path.
- A panic hook that restores the terminal (raw mode, alternate screen,
  cursor) before the panic message prints, so a crash no longer leaves the
  shell unusable.
- Tests for CLI argument parsing, the `--nvim` output format, the ripgrep
  output parser, command-line splitting, and time/size formatting.

### Changed

- **Breaking (`--nvim` integration):** the selection output is now five
  tab-separated fields (`action`, `path`, `line`, `col`, `cwd`) instead of
  colon-separated. The old format was ambiguous for any path containing a
  colon. Update wrappers to split on tabs.
- Audio indexes moved from the platform config directory to the platform
  cache directory (`~/.cache/peak-fm/audio` on Linux,
  `%LOCALAPPDATA%\peak-fm\audio` on Windows — previously Roaming AppData).
  A cleanly-closed index is moved automatically on first use.
- Every external-program handoff (editor, CSV viewer, Git TUI, shell
  command) now uses the same terminal suspend/restore sequence.
- The FFmpeg editor scratch file is named per process, so concurrent
  instances no longer overwrite each other's recipe.
- The two audio player implementations were consolidated into one (the
  waveform/analyzer-capable player now also backs normal-mode playback).

### Fixed

- A malformed or hostile WAV file can no longer request a multi-gigabyte
  allocation through the `bext` chunk size field.
- The spectrum analyzer degrades to silence instead of aborting the process
  if its parameters are ever uninitialized.
- On Unix, the exit-directory file in the shared temp directory is no longer
  written through a pre-existing symlink.
- The exit path restores the cursor style and visibility along with the
  screen.

### Removed

- **Breaking:** the compatibility fallbacks for the previous private `fm`
  build. Settings are read only from the `peak-fm` location (copy an old
  `fm/settings` file there manually if one still exists), and `.fmignore`
  files are no longer recognized — rename them to `.pkignore`.
- Dead code: the unused simple audio player, `WaveformData::generate`,
  `FsOperation::description`, unused `ConfirmAction` variants, and several
  never-read struct fields and helper methods.

## 0.1.0

- Initial public source release.
