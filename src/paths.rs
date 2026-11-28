//! Shared product names and on-disk path components.

use std::path::PathBuf;

pub const PRODUCT_NAME: &str = "Peak File Manager";
pub const APP_DIR_NAME: &str = "peak-fm";
pub const SETTINGS_FILE_NAME: &str = "settings";
pub const THEMES_DIR_NAME: &str = "themes";
pub const LAST_DIR_FILE_NAME: &str = "peak-fm-lastdir";
pub const TRASH_INDEX_FILE_NAME: &str = ".peak-fm-origins.json";
pub const TRASH_LOCK_FILE_NAME: &str = ".peak-fm-origins.lock";
pub const IGNORE_FILE_NAME: &str = ".pkignore";
pub const COPY_STAGING_PREFIX: &str = ".peak-fm-copy-";
pub const MOVE_STAGING_PREFIX: &str = ".peak-fm-move-";

/// Directory containing user-editable Peak File Manager configuration.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        dirs::data_local_dir().map(|path| path.join(APP_DIR_NAME))
    }
    #[cfg(not(windows))]
    {
        dirs::home_dir().map(|path| path.join(".config").join(APP_DIR_NAME))
    }
}

pub fn themes_dir() -> Option<PathBuf> {
    config_dir().map(|path| path.join(THEMES_DIR_NAME))
}

/// Scratch file for the FFmpeg editor, unique per process so concurrent
/// instances don't overwrite each other's recipe.
pub fn ffmpeg_edit_file() -> PathBuf {
    std::env::temp_dir().join(format!("peak-fm-ffmpeg-{}.yaml", std::process::id()))
}
