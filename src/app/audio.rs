//! Audio browser mode (fsf integration)

use std::path::PathBuf;
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender};
use std::sync::Arc;

mod preview;
use preview::{PreviewLoader, SoundPreview};
use std::time::{Duration, Instant};

use crate::core::audio::{
    AnalyzerConfig, AnalyzerFrame, AudioPlayer, Database, Metadata, SpectrumAnalyzer, WaveformData,
};
use crate::paths::APP_DIR_NAME;

/// Get the database path for a specific scan root
/// Uses blake3 hash of the canonical path to create unique DB per directory
///
/// The index is a regenerable cache, so it lives in the platform cache
/// directory (`%LOCALAPPDATA%` on Windows, `~/.cache` on Linux). It used to
/// live under `dirs::config_dir()`, which on Windows is *Roaming* AppData —
/// the wrong place to sync a multi-hundred-MB cache.
fn get_db_path(scan_root: &std::path::Path) -> Option<PathBuf> {
    let canonical = scan_root.canonicalize().ok()?;
    let hash = blake3::hash(canonical.to_string_lossy().as_bytes());
    let hash_str = &hash.to_hex()[..16]; // First 16 chars for shorter filename
    let file_name = format!("{}.db", hash_str);

    let new_dir = dirs::cache_dir()?.join(APP_DIR_NAME).join("audio");
    let new_path = new_dir.join(&file_name);

    // One-time migration from the legacy config-dir location. Only move a
    // cleanly closed database: if WAL/SHM sidecars exist, leave it behind
    // and let the new location rebuild from scratch.
    if !new_path.exists() {
        if let Some(old_dir) = dirs::config_dir().map(|p| p.join(APP_DIR_NAME).join("audio")) {
            let old_path = old_dir.join(&file_name);
            let has_sidecars = old_dir.join(format!("{}-wal", file_name)).exists()
                || old_dir.join(format!("{}-shm", file_name)).exists();
            if old_path.exists() && !has_sidecars {
                let _ = std::fs::create_dir_all(&new_dir);
                let _ = std::fs::rename(&old_path, &new_path);
            }
        }
    }

    Some(new_path)
}

/// A single audio file entry
#[derive(Clone, Debug)]
pub struct AudioFile {
    pub path: PathBuf,
    pub filename: String,
    pub description: Option<String>,
}

/// Parsed search query with boolean operators
struct ParsedQuery {
    /// OR groups - each group is a vec of AND terms
    or_groups: Vec<Vec<String>>,
    /// Exclusion terms (prefixed with -)
    exclusions: Vec<String>,
}

impl ParsedQuery {
    fn matches(&self, file: &AudioFile, searchable: &mut String) -> bool {
        searchable.clear();
        searchable.push_str(&file.filename);
        searchable.push(' ');
        searchable.push_str(file.description.as_deref().unwrap_or_default());
        if searchable.is_ascii() {
            searchable.make_ascii_lowercase();
        } else {
            *searchable = searchable.to_lowercase();
        }

        // Check exclusions first - if any exclusion matches, reject
        for excl in &self.exclusions {
            if searchable.contains(excl.as_str()) {
                return false;
            }
        }

        // If no OR groups, match everything (after exclusions)
        if self.or_groups.is_empty() {
            return true;
        }

        // Check OR groups - at least one group must match
        // Within each group, ALL terms must match (AND)
        self.or_groups
            .iter()
            .any(|group| group.iter().all(|term| searchable.contains(term.as_str())))
    }
}

/// State for audio browser mode
pub struct AudioModeState {
    pub files: Vec<AudioFile>,
    pub filtered_indices: Vec<usize>,
    pub selected: usize,
    pub scroll_offset: usize,
    pub search_query: String,
    filter: Option<ParsedQuery>,
    filter_cursor: usize,
    restore_selection: Option<usize>,
    pub browse_mode: bool,
    is_shuffled: bool,

    // Playback
    pub player: Option<AudioPlayer>,
    current_preview: Option<Arc<SoundPreview>>,
    info_index: Option<usize>,
    pub displayed_position: Duration,
    pub selected_metadata: Option<Metadata>, // Metadata for selected file (not necessarily playing)
    pub autoplay: bool,
    pub looping: bool,
    autoplay_due: Option<Instant>,
    pub show_waveform: bool,
    pub show_info: bool,
    pub normalize_waveform: bool,
    pub skip_silence: bool,
    last_silence_check: Option<Instant>,

    // Volume/pitch in dB/semitones
    pub volume_db: f32,
    pub pitch_semitones: f32,
    pub normalize_gain: f32, // Calculated gain for normalization

    // Waveform background generation
    preview: PreviewLoader,
    selection_info: PreviewLoader,

    // Status
    pub status_message: Option<String>,
    pub status_time: Option<Instant>,

    // Scan state
    pub scan_root: PathBuf,
    pub scan_complete: bool,
    scan_receiver: Option<Receiver<AudioFile>>,

    // Database
    pub db_loaded: bool,
    pub db_file_count: usize,
    pub db_building: bool,
    db_status_receiver: Option<Receiver<String>>,

    // Frequency analyzer
    pub show_analyzer: bool,
    pub analyzer_gradient: bool,
    pub current_analyzer_frame: Option<AnalyzerFrame>,
    analyzer_receiver: Option<Receiver<AnalyzerFrame>>,
    analyzer_fft_sender: Option<SyncSender<(Vec<f32>, u16, u32)>>,
    analyzer_fade_start: Option<Instant>,
}

impl AudioModeState {
    pub fn new(
        scan_root: PathBuf,
        autoplay: bool,
        looping: bool,
        normalize: bool,
        skip_silence: bool,
        volume: f32,
        analyzer_gradient: bool,
    ) -> Self {
        let player = AudioPlayer::new();
        if let Some(player) = &player {
            player.set_looping(looping);
        }

        // Convert linear amplitude to dB: dB = 20 * log10(amplitude)
        let volume_db = if volume > 0.0 {
            20.0 * volume.log10()
        } else {
            -60.0 // Minimum volume
        };

        Self {
            files: Vec::new(),
            filtered_indices: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            search_query: String::new(),
            filter: None,
            filter_cursor: 0,
            restore_selection: None,
            browse_mode: false,
            is_shuffled: false,
            player,
            current_preview: None,
            info_index: None,
            displayed_position: Duration::ZERO,
            selected_metadata: None,
            autoplay,
            looping,
            autoplay_due: None,
            show_waveform: true,
            show_info: true,
            normalize_waveform: normalize,
            skip_silence,
            last_silence_check: None,
            volume_db,
            pitch_semitones: 0.0,
            normalize_gain: 1.0,
            preview: PreviewLoader::default(),
            selection_info: PreviewLoader::default(),
            status_message: None,
            status_time: None,
            scan_root,
            scan_complete: false,
            scan_receiver: None,
            db_loaded: false,
            db_file_count: 0,
            db_building: false,
            db_status_receiver: None,
            show_analyzer: true,
            analyzer_gradient,
            current_analyzer_frame: None,
            analyzer_receiver: None,
            analyzer_fft_sender: None,
            analyzer_fade_start: None,
        }
    }

    /// Start scanning for audio files in the background
    /// First tries to load from database, falls back to filesystem scan
    pub fn start_scan(&mut self) {
        // Try to load from database first
        if let Some(db_path) = get_db_path(&self.scan_root) {
            if db_path.exists() {
                if let Ok(db) = Database::open(&db_path) {
                    if db.is_complete().unwrap_or(false) {
                        let (sender, receiver) = sync_channel(8192);
                        self.scan_receiver = Some(receiver);
                        std::thread::spawn(move || {
                            let mut after = String::new();
                            while let Ok(batch) = db.get_files_batch(4096, &after) {
                                let Some(last) = batch.last() else {
                                    break;
                                };
                                after.clone_from(&last.file_path);
                                for record in batch {
                                    let file = AudioFile {
                                        path: PathBuf::from(record.file_path),
                                        filename: record.file_name,
                                        description: record.description,
                                    };
                                    if sender.send(file).is_err() {
                                        return;
                                    }
                                }
                            }
                        });

                        self.db_loaded = true;
                        self.set_status("Loading from database...".to_string());
                        return;
                    }
                }
            }
        }

        // Fall back to filesystem scan
        let (sender, receiver) = sync_channel(8192);
        self.scan_receiver = Some(receiver);

        let root = self.scan_root.clone();
        std::thread::spawn(move || {
            scan_audio_files(&root, sender);
        });
    }

    /// Rebuild the database by rescanning all files
    pub fn rebuild_database(&mut self) {
        self.info_index = None;
        self.selected_metadata = None;
        self.files.clear();
        self.update_filter();
        self.scan_complete = false;
        self.db_loaded = false;
        self.db_building = true; // Mark DB building as in progress

        // Thread 1: Stream path-ordered results without metadata or DB access
        let (ui_sender, ui_receiver) = sync_channel(8192);
        self.scan_receiver = Some(ui_receiver);

        let root_for_ui = self.scan_root.clone();
        std::thread::spawn(move || {
            scan_audio_files(&root_for_ui, ui_sender);
        });

        // Thread 2: Silent database building (separate, doesn't block UI)
        let (db_status_sender, db_status_receiver) = channel();
        self.db_status_receiver = Some(db_status_receiver);

        let root_for_db = self.scan_root.clone();
        let progress_sender = db_status_sender.clone();
        std::thread::spawn(
            move || match build_database_silent(&root_for_db, progress_sender) {
                Ok((duration, file_count, updated_count)) => {
                    let message = format!(
                        "COMPLETE:Database synced in {:.2}s ({} files, {} updated)",
                        duration.as_secs_f64(),
                        file_count,
                        updated_count
                    );
                    let _ = db_status_sender.send(message);
                }
                Err(e) => {
                    let _ = db_status_sender.send(format!("ERROR:{}", e));
                }
            },
        );

        self.set_status("Scanning files...".to_string());
    }

    /// Poll for scan results
    pub fn poll_scan(&mut self) {
        // Check for database build status messages FIRST (before early return)
        // Collect all messages first to avoid borrow checker issues
        let mut messages = Vec::new();
        if let Some(ref receiver) = self.db_status_receiver {
            while let Ok(message) = receiver.try_recv() {
                messages.push(message);
            }
        }

        // Process collected messages
        for message in messages {
            if let Some(progress) = message.strip_prefix("PROGRESS:") {
                // Progress update - just update status
                if let Ok(count) = progress.parse::<usize>() {
                    self.set_status(format!("Building database... {} files", count));
                }
            } else if let Some(completion) = message.strip_prefix("COMPLETE:") {
                // Completion message - reload database
                self.db_building = false;

                // Reload database and update files with descriptions
                if let Some(db_path) = get_db_path(&self.scan_root) {
                    if let Ok(db) = Database::open(&db_path) {
                        if db.is_complete().unwrap_or(false) {
                            // Get descriptions from database
                            if let Ok(files_with_desc) = db.get_all_files_with_descriptions() {
                                // Create a map of path -> description for quick lookup
                                let desc_map: std::collections::HashMap<_, _> = files_with_desc
                                    .into_iter()
                                    .map(|(record, desc)| (record.file_path, desc))
                                    .collect();

                                // Update existing files with descriptions
                                for file in &mut self.files {
                                    if let Some(desc) =
                                        desc_map.get(file.path.to_string_lossy().as_ref())
                                    {
                                        file.description = desc.clone();
                                    }
                                }

                                if self.filter.is_some() {
                                    let selected =
                                        self.filtered_indices.get(self.selected).copied();
                                    self.update_filter();
                                    self.restore_selection = selected;
                                }
                                self.db_loaded = true;
                                self.db_file_count = desc_map.len();
                            }
                        }
                    }
                }

                self.set_status(completion.to_string());
            } else if let Some(error) = message.strip_prefix("ERROR:") {
                // Error message
                self.db_building = false;
                self.set_status(format!("Database build failed: {}", error));
            }
        }

        let start = Instant::now();
        if let Some(receiver) = &self.scan_receiver {
            let mut added = 0;
            while added < 20_000 {
                match receiver.try_recv() {
                    Ok(file) => {
                        self.files.push(file);
                        added += 1;
                        if added % 256 == 0 && start.elapsed() >= Duration::from_millis(3) {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.scan_complete = true;
                        self.scan_receiver = None;
                        if self.db_loaded {
                            self.set_status(format!(
                                "Loaded {} files from database",
                                self.files.len()
                            ));
                        }
                        break;
                    }
                }
            }
        }
        self.advance_filter();
    }

    pub fn filter_pending(&self) -> bool {
        self.filter_cursor < self.files.len()
    }

    fn advance_filter(&mut self) {
        let start = Instant::now();
        let mut searchable = String::new();
        let initially_empty = self.filtered_indices.is_empty();
        while self.filter_cursor < self.files.len() {
            let end = (self.filter_cursor + 256).min(self.files.len());
            let range = self.filter_cursor..end;
            if let Some(query) = &self.filter {
                self.filtered_indices
                    .extend(range.filter(|&i| query.matches(&self.files[i], &mut searchable)));
            } else {
                self.filtered_indices.extend(range);
            }
            self.filter_cursor = end;
            if start.elapsed() >= Duration::from_millis(4) {
                break;
            }
        }
        let mut selection_restored = false;
        if let Some(target) = self.restore_selection {
            if target < self.filter_cursor {
                if let Ok(position) = self.filtered_indices.binary_search(&target) {
                    self.selected = position;
                    selection_restored = true;
                }
                self.restore_selection = None;
            }
        }
        if selection_restored || (initially_empty && !self.filtered_indices.is_empty()) {
            self.generate_waveform_for_selected();
        }
    }

    /// Poll for waveform generation results
    pub fn poll_waveform(&mut self) {
        if let Some(player) = &self.player {
            if let Err(err) = player.poll_seek() {
                self.set_status(format!("Seek failed: {err}"));
            } else if let Some(err) = player.take_loop_error() {
                self.set_status(format!("Loop stopped: {err}"));
            }
        }
        if self.autoplay_due.is_some_and(|due| Instant::now() >= due) {
            self.play_selected();
        }
        // Keep the displayed pair intact while the autoplay cursor is settling.
        if self.autoplay_due.is_some() {
            self.update_displayed_position();
            return;
        }
        let selected = self.filtered_indices.get(self.selected).copied();
        let neighbors = [self.selected.checked_add(1), self.selected.checked_sub(1)]
            .into_iter()
            .flatten()
            .filter(|_| self.show_waveform && selected.is_some())
            .filter_map(|row| self.filtered_indices.get(row))
            .map(|&idx| self.files[idx].path.as_path());
        if let Some(ready) = self.preview.poll(neighbors) {
            if selected.is_some_and(|i| self.files[i].path == ready.path) {
                self.info_index = selected;
                self.selected_metadata.clone_from(&ready.metadata);
            }
            if let Some(err) = &ready.error {
                self.set_status(format!("Waveform unavailable: {err}"));
            }
            self.normalize_gain = ready.waveform.as_ref().map_or(1.0, |w| {
                w.calculate_normalize_gain(10.0_f32.powf(-1.0 / 20.0))
            });
            self.displayed_position = Duration::ZERO;
            self.current_preview = Some(ready);
            self.update_volume();
        }
        self.update_displayed_position();
        if let Some(ready) = self.selection_info.poll([]) {
            if selected.is_some_and(|i| self.files[i].path == ready.path) {
                self.info_index = selected;
                self.selected_metadata.clone_from(&ready.metadata);
            }
        }
        if selected.is_none() && !self.filter_pending() && self.scan_complete {
            self.info_index = None;
            self.selected_metadata = None;
            if self.preview.target.is_none() {
                self.current_preview = None;
            }
        }
    }

    fn update_displayed_position(&mut self) {
        if let Some(player) = &self.player {
            if self.displayed_path().is_some()
                && player.current_file().as_deref() == self.displayed_path()
            {
                self.displayed_position = if player.is_stopped() {
                    Duration::ZERO
                } else {
                    player.elapsed()
                };
            }
        }
    }

    pub fn info_file(&self) -> Option<&AudioFile> {
        self.info_index.and_then(|idx| self.files.get(idx))
    }

    pub fn displayed_path(&self) -> Option<&std::path::Path> {
        self.current_preview.as_ref().map(|p| p.path.as_path())
    }

    pub fn displayed_waveform(&self) -> Option<&WaveformData> {
        self.current_preview.as_ref()?.waveform.as_ref()
    }

    pub fn displayed_metadata(&self) -> Option<&Metadata> {
        self.current_preview.as_ref()?.metadata.as_ref()
    }

    fn playback_data(&self) -> Option<(&WaveformData, &Metadata, &AudioPlayer)> {
        let player = self.player.as_ref()?;
        let preview = self.current_preview.as_ref()?;
        if self.preview.pending
            || self.preview.target.as_ref() != Some(&preview.path)
            || player.current_file().as_ref() != Some(&preview.path)
        {
            return None;
        }
        Some((
            preview.waveform.as_ref()?,
            preview.metadata.as_ref()?,
            player,
        ))
    }

    /// Poll for analyzer frames (called from main event loop)
    pub fn poll_analyzer(&mut self) {
        let is_playing = self.is_playing();

        if let Some(ref receiver) = self.analyzer_receiver {
            // Get latest frame (discard old ones to stay current)
            let mut received_frame = false;
            while let Ok(frame) = receiver.try_recv() {
                self.current_analyzer_frame = Some(frame);
                received_frame = true;
            }

            // Reset fade timer if we received a new frame while playing
            if received_frame && is_playing {
                self.analyzer_fade_start = None;
            }
        }

        // Implement fade-to-zero when playback is stopped
        if !is_playing && !self.is_paused() {
            // Start fade timer if not already started
            if self.analyzer_fade_start.is_none() && self.current_analyzer_frame.is_some() {
                self.analyzer_fade_start = Some(Instant::now());
            }

            // Apply exponential decay to current frame
            if let (Some(fade_start), Some(frame)) =
                (self.analyzer_fade_start, &mut self.current_analyzer_frame)
            {
                let fade_elapsed = fade_start.elapsed().as_secs_f32();

                // Decay factor: exponential decay matching the analyzer's smoothing factor (0.7)
                // After ~0.5 seconds, the amplitude should be near zero
                // Using decay_rate that gives us ~0.3 per frame at 30 Hz
                const DECAY_PER_SECOND: f32 = 0.05; // 5% remaining after 1 second
                let decay_factor = DECAY_PER_SECOND.powf(fade_elapsed);

                // Apply decay to all bands
                for magnitude in &mut frame.bands {
                    *magnitude *= decay_factor;
                }

                // Clear frame if it's essentially zero
                if fade_elapsed > 1.5 {
                    self.current_analyzer_frame = None;
                    self.analyzer_fade_start = None;
                }
            }
        } else {
            // Reset fade timer when playing or paused
            self.analyzer_fade_start = None;
        }
    }

    /// Start the FFT analyzer thread
    pub fn start_analyzer(&mut self, _terminal_width: usize) {
        if self.analyzer_receiver.is_some() {
            return; // Already running
        }

        // Use a fixed high-resolution number of bands (200 bands covers 20Hz-20kHz nicely)
        // This gives ~10 bands per octave (20-20000 Hz is ~10 octaves)
        // The rendering function will map these to the display width
        let num_bands = 200;

        // Create channel from audio thread to FFT thread
        let (audio_sender, audio_receiver) = sync_channel::<(Vec<f32>, u16, u32)>(8);

        // Create channel from FFT thread to UI thread
        let (analyzer_sender, analyzer_receiver) = channel::<AnalyzerFrame>();

        // Store receivers and senders
        self.analyzer_receiver = Some(analyzer_receiver);
        self.analyzer_fft_sender = Some(audio_sender.clone());

        // Enable analyzer in player (this makes TappedSource send samples)
        if let Some(player) = &mut self.player {
            player.enable_analyzer(audio_sender);
        }

        // Spawn FFT processing thread
        std::thread::spawn(move || {
            let config = AnalyzerConfig {
                fft_size: 8192,     // Increased for better low-frequency resolution
                sample_rate: 48000, // Default, updated dynamically
                update_rate_hz: 30,
                min_freq: 20.0,
                max_freq: 20000.0,
                slope_db_per_octave: 4.5,
                reference_magnitude: 0.001, // Adjusted for constant-Q power averaging
            };

            let mut analyzer = SpectrumAnalyzer::new(config);

            // Process samples as they arrive
            while let Ok((samples, channels, sample_rate)) = audio_receiver.recv() {
                // Update sample rate if changed
                analyzer.set_sample_rate(sample_rate);

                // Mixdown to mono
                let mono_samples = SpectrumAnalyzer::mixdown_to_mono(&samples, channels);

                // Push samples and get frame if ready
                if let Some(frame) = analyzer.push_samples(&mono_samples, num_bands) {
                    // Try to send to UI (non-blocking)
                    let _ = analyzer_sender.send(frame);
                }
            }
        });
    }

    /// Stop analyzer thread
    pub fn stop_analyzer(&mut self) {
        self.analyzer_receiver = None;
        self.analyzer_fft_sender = None;
        self.current_analyzer_frame = None;

        if let Some(player) = &mut self.player {
            player.disable_analyzer();
        }
    }

    /// Toggle analyzer gradient mode
    pub fn toggle_analyzer_gradient(&mut self) {
        self.analyzer_gradient = !self.analyzer_gradient;
        self.set_status(format!(
            "Gradient Mode: {}",
            if self.analyzer_gradient { "ON" } else { "OFF" }
        ));
    }

    pub fn toggle_analyzer(&mut self, terminal_width: usize) {
        self.show_analyzer = !self.show_analyzer;

        if self.show_analyzer && self.analyzer_receiver.is_none() {
            self.start_analyzer(terminal_width);
        }
    }

    /// Update pitch semitones (called when pitch changes)
    /// Get the currently selected file
    pub fn selected_file(&self) -> Option<&AudioFile> {
        self.filtered_indices
            .get(self.selected)
            .and_then(|&idx| self.files.get(idx))
    }

    /// Move selection up
    pub fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
            self.selection_moved();
        }
    }

    /// Move selection down
    pub fn move_down(&mut self) {
        if self.selected < self.filtered_indices.len().saturating_sub(1) {
            self.selected += 1;
            self.selection_moved();
        }
    }

    /// Move half page up
    pub fn move_half_page_up(&mut self, visible_height: usize) {
        let half = (visible_height / 2).max(1);
        self.selected = self.selected.saturating_sub(half);
        self.selection_moved();
    }

    /// Move half page down
    pub fn move_half_page_down(&mut self, visible_height: usize) {
        let half = (visible_height / 2).max(1);
        let max = self.filtered_indices.len().saturating_sub(1);
        self.selected = (self.selected + half).min(max);
        self.selection_moved();
    }

    /// Jump to top
    pub fn move_to_top(&mut self) {
        if !self.filtered_indices.is_empty() {
            self.selected = 0;
            self.selection_moved();
        }
    }

    /// Jump to bottom
    pub fn move_to_bottom(&mut self) {
        if !self.filtered_indices.is_empty() {
            self.selected = self.filtered_indices.len().saturating_sub(1);
            self.selection_moved();
        }
    }

    /// Shuffle the filtered results
    pub fn shuffle(&mut self) {
        use rand::seq::SliceRandom;
        let mut rng = rand::thread_rng();
        self.filtered_indices.shuffle(&mut rng);
        self.is_shuffled = true;
        self.selected = 0;
        self.scroll_offset = 0;
        self.selection_moved();
    }

    /// Jump to a random result, or unshuffle if currently shuffled
    pub fn jump_to_random(&mut self) {
        if self.filtered_indices.is_empty() {
            return;
        }

        // If shuffled, unshuffle and keep current selection
        if self.is_shuffled {
            // Get currently selected file index
            let current_file_idx = self.filtered_indices.get(self.selected).copied();

            // Sort filtered indices back to natural order
            self.filtered_indices.sort_unstable();
            self.is_shuffled = false;

            // Find where the current file ended up after unshuffling
            if let Some(file_idx) = current_file_idx {
                if let Some(new_position) = self
                    .filtered_indices
                    .iter()
                    .position(|&idx| idx == file_idx)
                {
                    self.selected = new_position;
                }
            }

            self.scroll_offset = 0;
            self.selection_moved();
        } else {
            // Not shuffled, jump to random
            use rand::Rng;
            let mut rng = rand::thread_rng();
            self.selected = rng.gen_range(0..self.filtered_indices.len());
            self.selection_moved();
        }
    }

    fn selection_moved(&mut self) {
        self.restore_selection = None;
        if self.autoplay && self.player.is_some() {
            self.selection_info.request(None, false);
            self.autoplay_due = Some(Instant::now() + Duration::from_millis(65));
        } else {
            self.generate_waveform_for_selected();
        }
    }

    /// Play the selected file
    pub fn play_selected(&mut self) {
        self.autoplay_due = None;
        if let Some(file) = self.selected_file() {
            let path = file.path.clone();

            if let Some(player) = &self.player {
                if let Err(e) = player.play(path.clone()) {
                    self.generate_waveform_for_selected();
                    self.set_status(format!("Failed to play: {}", e));
                    return;
                }

                self.request_preview(Some(path), true);
            }
        }
    }

    /// Toggle play/pause
    pub fn toggle_play_pause(&mut self) {
        self.autoplay_due = None;
        // If a different file is selected, play it
        if !self.is_selected_file_playing() {
            self.play_selected();
            return;
        }

        if let Some(player) = &self.player {
            if player.is_playing() || player.is_paused() {
                player.toggle_pause();
            } else if player.is_stopped() {
                self.play_selected();
            }
        }
    }

    /// Check if the selected file is the one currently playing
    fn is_selected_file_playing(&self) -> bool {
        if let Some(player) = &self.player {
            if let Some(current_file) = player.current_file() {
                if let Some(selected_file) = self.selected_file() {
                    return current_file == selected_file.path;
                }
            }
        }
        false
    }

    /// Stop playback
    pub fn stop(&mut self) {
        if let Some(player) = &self.player {
            player.stop();
        }
        self.displayed_position = Duration::ZERO;
        self.generate_waveform_for_selected();
        // Fade-to-zero is now handled by poll_analyzer()
    }

    /// Volume up (1 dB)
    pub fn volume_up(&mut self) {
        self.volume_db = (self.volume_db + 1.0).min(12.0);
        self.update_volume();
    }

    /// Volume down (1 dB)
    pub fn volume_down(&mut self) {
        self.volume_db = (self.volume_db - 1.0).max(-60.0);
        self.update_volume();
    }

    /// Reset volume to 0 dB
    pub fn reset_volume(&mut self) {
        self.volume_db = 0.0;
        self.update_volume();
    }

    fn update_volume(&self) {
        if let Some(player) = &self.player {
            // Convert dB to linear: amplitude = 10^(dB/20)
            let mut amplitude = 10.0_f32.powf(self.volume_db / 20.0);

            // Apply normalization gain if enabled
            if self.normalize_waveform {
                amplitude *= self.normalize_gain;
            }

            player.set_volume(amplitude);
        }
    }

    /// Pitch up (1 semitone)
    pub fn pitch_up(&mut self) {
        self.pitch_semitones += 1.0;
        self.update_pitch();
    }

    /// Pitch down (1 semitone)
    pub fn pitch_down(&mut self) {
        self.pitch_semitones -= 1.0;
        self.update_pitch();
    }

    /// Pitch up (1 octave)
    pub fn pitch_up_octave(&mut self) {
        self.pitch_semitones += 12.0;
        self.update_pitch();
    }

    /// Pitch down (1 octave)
    pub fn pitch_down_octave(&mut self) {
        self.pitch_semitones -= 12.0;
        self.update_pitch();
    }

    /// Reset pitch to 0
    pub fn reset_pitch(&mut self) {
        self.pitch_semitones = 0.0;
        self.update_pitch();
    }

    fn update_pitch(&mut self) {
        if let Some(player) = &self.player {
            // Convert semitones to ratio: 2^(semitones/12)
            let ratio = 2.0_f32.powf(self.pitch_semitones / 12.0);

            let active = player.is_playing() || player.is_paused();
            let position = player.get_position();
            if active {
                player.seek(position);
            }
            player.set_pitch(ratio);
        }
    }

    /// Seek to next region (skip past silence), loop to start if at end
    pub fn seek_next_region(&mut self) {
        // Check if stopped before extracting references
        let was_stopped = !self.is_playing() && !self.is_paused();

        // Start playback if not playing
        if was_stopped {
            self.play_selected();
            return;
        }

        let Some((waveform, metadata, player)) = self.playback_data() else {
            return;
        };

        let duration = match metadata.duration {
            Some(d) => d,
            None => return,
        };

        // Get current position as ratio (0.0 - 1.0)
        let current_pos = player.get_position();
        let current_ratio = current_pos.as_secs_f32() / duration.as_secs_f32();

        // Find next region
        let silence_threshold = 0.02;
        let next_ratio = waveform
            .find_next_region(current_ratio, silence_threshold)
            .unwrap_or(0.0); // Loop to beginning if no next region found

        let new_pos = std::time::Duration::from_secs_f32(next_ratio * duration.as_secs_f32());
        player.seek(new_pos);
    }

    /// Seek to previous region (skip back past silence), loop to end if at start
    pub fn seek_prev_region(&mut self) {
        // Check if stopped before extracting references
        let was_stopped = !self.is_playing() && !self.is_paused();

        // Start playback if not playing
        if was_stopped {
            self.play_selected();
            return;
        }

        let Some((waveform, metadata, player)) = self.playback_data() else {
            return;
        };

        let duration = match metadata.duration {
            Some(d) => d,
            None => return,
        };

        // Get current position as ratio (0.0 - 1.0)
        let current_pos = player.get_position();
        let current_ratio = current_pos.as_secs_f32() / duration.as_secs_f32();

        // Find previous region
        let silence_threshold = 0.02;
        let prev_ratio =
            if let Some(prev) = waveform.find_previous_region(current_ratio, silence_threshold) {
                // If we got 0.0 and we're already near the start, loop to the last region
                if prev == 0.0 && current_ratio < 0.05 {
                    waveform.find_last_region(silence_threshold).unwrap_or(0.0)
                } else {
                    prev
                }
            } else {
                // Shouldn't happen, but loop to last region as fallback
                waveform.find_last_region(silence_threshold).unwrap_or(0.0)
            };

        let new_pos = std::time::Duration::from_secs_f32(prev_ratio * duration.as_secs_f32());
        player.seek(new_pos);
    }

    /// Check for silence and skip if in auto-skip mode
    /// Called periodically during playback (every ~16ms from UI loop)
    pub fn check_and_skip_silence(&mut self) {
        // Only check if enabled and playing
        if !self.skip_silence {
            return;
        }

        // Get required components
        let Some((waveform, metadata, player)) = self.playback_data() else {
            return;
        };

        // Only check during active playback
        if !player.is_playing() || player.is_seeking() {
            return;
        }

        let duration = match metadata.duration {
            Some(d) => d,
            None => return,
        };

        // Throttle checks to every 100ms (avoid excessive seeking)
        if let Some(last_check) = self.last_silence_check {
            if last_check.elapsed() < std::time::Duration::from_millis(100) {
                return;
            }
        }
        // Get current position as ratio (0.0 - 1.0)
        let current_pos = player.get_position();
        let current_ratio = current_pos.as_secs_f32() / duration.as_secs_f32();

        // Check if current position is in silence
        let silence_threshold = 0.02;
        if waveform.is_silent_at(current_ratio, silence_threshold) {
            // Find next sound region immediately
            if let Some(next_ratio) =
                waveform.find_immediate_next_sound(current_ratio, silence_threshold)
            {
                // Don't seek past 99% to avoid end-of-file issues
                if next_ratio < 0.99 {
                    let new_pos =
                        std::time::Duration::from_secs_f32(next_ratio * duration.as_secs_f32());
                    player.seek(new_pos);
                }
            }
        }
        self.last_silence_check = Some(Instant::now());
    }

    pub fn toggle_loop(&mut self) {
        self.looping = !self.looping;
        if let Some(player) = &self.player {
            player.set_looping(self.looping);
        }
        self.set_status(if self.looping { "Loop on" } else { "Loop off" }.into());
    }

    /// Toggle autoplay mode
    pub fn toggle_autoplay(&mut self) {
        self.autoplay = !self.autoplay;
        if !self.autoplay {
            self.generate_waveform_for_selected();
        }
    }

    /// Toggle info panel display
    pub fn toggle_info(&mut self) {
        self.show_info = !self.show_info;
    }

    /// Toggle waveform normalization
    pub fn toggle_normalize(&mut self) {
        self.normalize_waveform = !self.normalize_waveform;
        // Update volume to apply or remove normalization gain
        self.update_volume();
    }

    /// Toggle skip silence mode
    pub fn toggle_skip_silence(&mut self) {
        self.skip_silence = !self.skip_silence;
        self.set_status(format!(
            "Skip Silence: {}",
            if self.skip_silence { "ON" } else { "OFF" }
        ));
    }

    /// Add a character to the search query
    pub fn search_push_char(&mut self, c: char) {
        if self.search_query.is_empty() {
            self.selected = 0;
        }
        self.search_query.push(c);
        self.update_filter();
    }

    /// Remove the last character from the search query
    pub fn search_pop_char(&mut self) {
        self.search_query.pop();
        self.update_filter();
    }

    /// Clear the search query
    pub fn clear_search(&mut self) {
        self.search_query.clear();
        self.update_filter();
    }

    /// Delete last word from search
    pub fn search_delete_word(&mut self) {
        let trimmed = self.search_query.trim_end();
        if let Some(last_space) = trimmed.rfind(char::is_whitespace) {
            self.search_query.truncate(last_space + 1);
        } else {
            self.search_query.clear();
        }
        self.update_filter();
    }

    /// Update the filtered file list based on search query
    /// Supports boolean search:
    /// - Commas for OR: bird,dog,cat matches bird OR dog OR cat
    /// - Hyphens for NOT: -pig excludes pig
    /// - Quotes for exact phrases: "big bird" matches exactly
    fn update_filter(&mut self) {
        self.restore_selection = None;
        self.filter = (!self.search_query.is_empty())
            .then(|| Self::parse_search_query(&self.search_query.to_lowercase()));
        self.filtered_indices.clear();
        self.filter_cursor = 0;
        self.selected = 0;
        self.scroll_offset = 0;
        self.is_shuffled = false;
        self.generate_waveform_for_selected();
    }

    /// Parse a search query into boolean terms
    /// - Commas separate OR groups
    /// - Spaces within groups are AND
    /// - Leading hyphen is exclusion
    /// - Quotes preserve spaces as exact phrase
    fn parse_search_query(query: &str) -> ParsedQuery {
        let mut or_groups: Vec<Vec<String>> = Vec::new();
        let mut exclusions: Vec<String> = Vec::new();

        // Split by comma for OR groups
        for group_str in query.split(',') {
            let group_str = group_str.trim();
            if group_str.is_empty() {
                continue;
            }

            let mut and_terms: Vec<String> = Vec::new();

            // Parse terms handling quotes
            let chars = group_str.chars().peekable();
            let mut current_term = String::new();
            let mut in_quotes = false;

            for c in chars {
                match c {
                    '"' => {
                        in_quotes = !in_quotes;
                    }
                    ' ' if !in_quotes => {
                        if !current_term.is_empty() {
                            // Check if exclusion
                            if current_term.starts_with('-') && current_term.len() > 1 {
                                exclusions.push(current_term[1..].to_string());
                            } else if !current_term.starts_with('-') {
                                and_terms.push(current_term.clone());
                            }
                            current_term.clear();
                        }
                    }
                    _ => {
                        current_term.push(c);
                    }
                }
            }

            // Handle last term
            if !current_term.is_empty() {
                if current_term.starts_with('-') && current_term.len() > 1 {
                    exclusions.push(current_term[1..].to_string());
                } else if !current_term.starts_with('-') {
                    and_terms.push(current_term);
                }
            }

            if !and_terms.is_empty() {
                or_groups.push(and_terms);
            }
        }

        ParsedQuery {
            or_groups,
            exclusions,
        }
    }

    /// Generate waveform and load metadata for the selected file
    fn generate_waveform_for_selected(&mut self) {
        self.autoplay_due = None;
        let path = self.selected_file().map(|file| file.path.clone());
        if (self.is_playing() || self.is_paused()) && path != self.preview.target {
            self.selection_info.request(path, false);
            return;
        }
        self.request_preview(
            path,
            self.show_waveform || self.is_playing() || self.is_paused(),
        );
    }

    fn request_preview(&mut self, path: Option<PathBuf>, waveform: bool) {
        self.selection_info.request(None, false);
        self.preview.request(path, waveform);
        if self.preview.pending || self.preview.target.is_none() {
            self.normalize_gain = 1.0;
            self.update_volume();
        } else if let Some(preview) = &self.current_preview {
            self.info_index = self.filtered_indices.get(self.selected).copied();
            self.selected_metadata.clone_from(&preview.metadata);
        }
    }

    /// Adjust scroll offset to keep selection visible
    pub fn adjust_scroll(&mut self, visible_height: usize) {
        if visible_height == 0 {
            return;
        }

        let threshold = (visible_height as f32 * 0.2).ceil() as usize;
        let relative_pos = self.selected.saturating_sub(self.scroll_offset);

        if relative_pos < threshold {
            self.scroll_offset = self.selected.saturating_sub(threshold);
        }

        if relative_pos >= visible_height.saturating_sub(threshold) {
            self.scroll_offset = self.selected.saturating_sub(visible_height - threshold - 1);
        }

        let max_offset = self.filtered_indices.len().saturating_sub(visible_height);
        self.scroll_offset = self.scroll_offset.min(max_offset);
    }

    /// Set a status message
    pub fn set_status(&mut self, message: String) {
        self.status_message = Some(message);
        self.status_time = Some(Instant::now());
    }

    /// Clear expired status message
    pub fn clear_expired_status(&mut self) {
        if let Some(time) = self.status_time {
            if time.elapsed() >= Duration::from_millis(2000) {
                self.status_message = None;
                self.status_time = None;
            }
        }
    }

    /// Check if currently playing
    pub fn is_playing(&self) -> bool {
        self.player
            .as_ref()
            .map(|p| p.is_playing())
            .unwrap_or(false)
    }

    /// Check if paused
    pub fn is_paused(&self) -> bool {
        self.player.as_ref().map(|p| p.is_paused()).unwrap_or(false)
    }
}

/// Audio file extensions we support
const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "mp3", "flac", "ogg", "m4a", "aac", "aiff", "aif", "wma", "opus",
];

/// Check if a path is an audio file
fn is_audio_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| AUDIO_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// Emit files in path order so their indices and the browser's working order
/// stay stable from the first result through scan completion.
fn scan_audio_files(root: &std::path::Path, sender: SyncSender<AudioFile>) {
    let walker = ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .sort_by_file_name(std::ffi::OsStr::cmp)
        .build();

    for entry in walker.flatten() {
        if entry.file_type().is_some_and(|kind| kind.is_dir()) || !is_audio_file(entry.path()) {
            continue;
        }
        let Some(filename) = entry
            .file_name()
            .to_str()
            .filter(|name| !name.starts_with('.'))
        else {
            continue;
        };
        let file = AudioFile {
            filename: filename.to_owned(),
            path: entry.into_path(),
            description: None,
        };
        if sender.send(file).is_err() {
            break;
        }
    }
}

/// Sync the database with the filesystem in the background without sending to UI.
/// Sends progress updates every 100 files through the status_sender.
///
/// Incremental: files whose (size, mtime) match their cached row are reused
/// without being opened; only new or changed files pay for metadata
/// extraction, and rows for files that no longer exist are deleted. Returns
/// (elapsed, total files seen, files extracted).
fn build_database_silent(
    root: &PathBuf,
    status_sender: Sender<String>,
) -> Result<(std::time::Duration, usize, usize), String> {
    use std::fs;
    let db_path = get_db_path(root).ok_or_else(|| "No database path".to_string())?;
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let db = Database::open(&db_path)?;
    build_audio_index(root, status_sender, db)
}

fn build_audio_index(
    root: &std::path::Path,
    status_sender: Sender<String>,
    db: Database,
) -> Result<(Duration, usize, usize), String> {
    use crate::core::audio::{AudioFileRecord, MinimalMetadata};
    use ignore::WalkBuilder;
    use std::collections::HashSet;
    use std::sync::Arc;
    let start_time = Instant::now();
    db.set_pragmas()?;
    db.mark_incomplete()?;
    db.begin_transaction()?;
    let existing = Arc::new(db.path_index()?);

    enum SyncMessage {
        /// File matches its cached row - nothing to write.
        Unchanged(String),
        WalkError(String),
        /// New or changed file with freshly extracted metadata.
        Extracted(AudioFileRecord),
    }

    // Use parallel walker for faster file discovery and metadata extraction
    let (record_sender, record_receiver) = sync_channel::<SyncMessage>(512);

    // Spawn walker thread that processes files in parallel
    let root_clone = root.to_owned();
    let existing_for_walker = Arc::clone(&existing);
    let walker_handle = std::thread::spawn(move || {
        let num_threads = std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4);
        let walker = WalkBuilder::new(&root_clone)
            .hidden(true)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false)
            .threads(num_threads)
            .build_parallel();

        walker.run(|| {
            let tx = record_sender.clone();
            let existing = Arc::clone(&existing_for_walker);
            Box::new(move |entry| {
                use ignore::WalkState;

                let entry = match entry {
                    Ok(e) => e,
                    Err(err) => {
                        let _ = tx.send(SyncMessage::WalkError(err.to_string()));
                        return WalkState::Quit;
                    }
                };

                let path = entry.path();

                // Skip directories
                if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    return WalkState::Continue;
                }

                // Get filename and skip hidden files
                let filename = match path.file_name().and_then(|n| n.to_str()) {
                    Some(name) if !name.starts_with('.') => name.to_string(),
                    _ => return WalkState::Continue,
                };

                // Skip non-audio files
                if !is_audio_file(path) {
                    return WalkState::Continue;
                }

                let path_str = path.to_string_lossy().to_string();

                // One stat replaces open+parse when the validity key matches.
                let stat = match entry.metadata() {
                    Ok(stat) => stat,
                    Err(err) => {
                        let _ = tx.send(SyncMessage::WalkError(err.to_string()));
                        return WalkState::Quit;
                    }
                };
                let size = Some(stat.len() as i64);
                let mtime_ns = stat
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as i64);

                if mtime_ns.is_some() && existing.get(&path_str) == Some(&(size, mtime_ns)) {
                    if tx.send(SyncMessage::Unchanged(path_str)).is_err() {
                        return WalkState::Quit;
                    }
                    return WalkState::Continue;
                }

                // Extract metadata (WITH our WAV fast path optimization!)
                let metadata = MinimalMetadata::from_file(path).ok();
                let description = metadata.as_ref().and_then(|m| m.bwf_description.clone());

                let record = AudioFileRecord {
                    file_path: path_str,
                    file_name: filename,
                    description,
                    sample_rate: metadata
                        .as_ref()
                        .and_then(|m| m.sample_rate)
                        .map(|s| s as i32),
                    channels: metadata.as_ref().and_then(|m| m.channels).map(|c| c as i32),
                    size,
                    mtime_ns,
                };

                // Send to database inserter
                if tx.send(SyncMessage::Extracted(record)).is_err() {
                    return WalkState::Quit;
                }

                WalkState::Continue
            })
        });
    });

    // Collect and batch upsert records; track seen paths for stale-row removal
    let mut file_count = 0usize;
    let mut updated_count = 0usize;
    let mut seen: HashSet<String> = HashSet::with_capacity(existing.len());
    let mut batch: Vec<AudioFileRecord> = Vec::with_capacity(500);

    while let Ok(message) = record_receiver.recv() {
        file_count += 1;
        match message {
            SyncMessage::WalkError(err) => return Err(err),
            SyncMessage::Unchanged(path) => {
                seen.insert(path);
            }
            SyncMessage::Extracted(record) => {
                updated_count += 1;
                seen.insert(record.file_path.clone());
                batch.push(record);
            }
        }

        // Send progress update every 100 files
        if file_count.is_multiple_of(100) {
            let _ = status_sender.send(format!("PROGRESS:{}", file_count));
        }

        // Flush records in batches inside the rebuild transaction
        if batch.len() >= 500 {
            db.upsert_files_batch(&batch)?;
            batch.clear();
        }
    }

    // Wait for walker to finish
    walker_handle
        .join()
        .map_err(|_| "Audio index walker panicked")?;

    // Insert remaining files
    if !batch.is_empty() {
        db.upsert_files_batch(&batch)?;
    }

    // Drop rows for files that disappeared since the last sync
    let stale: Vec<String> = existing
        .keys()
        .filter(|path| !seen.contains(*path))
        .cloned()
        .collect();
    db.delete_paths(&stale)?;

    db.mark_complete()?;
    db.commit_transaction()?;

    Ok((start_time.elapsed(), file_count, updated_count))
}

#[cfg(test)]
mod browser_tests {
    use super::*;

    #[test]
    fn search_restarts_and_includes_later_scan_results() {
        let mut state = AudioModeState::new(PathBuf::new(), false, false, false, false, 1.0, false);
        let (tx, rx) = channel();
        state.scan_receiver = Some(rx);
        state.db_loaded = true;
        let send = |name: &str, description: &str| {
            tx.send(AudioFile {
                filename: name.into(),
                path: name.into(),
                description: Some(description.into()),
            })
            .unwrap()
        };
        send("wind.wav", "soft");
        send("rain.wav", "heavy");
        state.search_push_char('i');
        state.search_push_char('n');
        state.search_push_char('d');
        state.poll_scan();
        assert_eq!(state.filtered_indices, [0]);
        state.clear_search();
        for ch in "RAIN,soft -city".chars() {
            state.search_push_char(ch);
        }
        send("echo.wav", "soft");
        send("city.wav", "rain");
        drop(tx);
        state.poll_scan();
        assert_eq!(state.filtered_indices, [0, 1, 2]);
        state.move_down();
        assert_eq!(
            state.preview.target.as_deref(),
            Some(std::path::Path::new("rain.wav"))
        );
    }

    #[test]
    fn cold_browse_keeps_the_last_pair_and_warms_filtered_neighbors() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "1-hit.wav",
            "2-skip.wav",
            "3-hit.wav",
            "4-hit.wav",
            "5-hit.wav",
        ] {
            crate::core::audio::write_test_wave(&root.path().join(name));
        }
        let mut state = AudioModeState::new(
            root.path().to_owned(),
            false,
            false,
            false,
            false,
            1.0,
            false,
        );
        state.start_scan();
        state.search_push_char('h');
        let first = root.path().join("1-hit.wav");
        let middle = root.path().join("3-hit.wav");
        let last = root.path().join("5-hit.wav");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !state.preview.has_warm_waveform(&middle) {
            assert!(Instant::now() < deadline);
            state.poll_scan();
            state.poll_waveform();
            std::thread::yield_now();
        }
        assert!(!state.db_loaded);
        assert!(!state
            .preview
            .has_warm_waveform(&root.path().join("2-skip.wav")));
        assert_eq!(state.displayed_path(), Some(first.as_path()));
        state.move_down();
        state.poll_waveform();
        assert_eq!(state.displayed_path(), Some(middle.as_path()));
        assert!(state.displayed_waveform().is_some());
        assert_eq!(state.info_file().unwrap().path, middle);

        state.move_to_bottom();
        state.poll_waveform(); // the cold request has started
        assert_eq!(state.displayed_path(), Some(middle.as_path()));
        assert_eq!(state.info_file().unwrap().path, middle);
        assert!(state.selected_metadata.is_some());
        while state.displayed_path() != Some(last.as_path()) {
            assert!(Instant::now() < deadline);
            assert_eq!(state.info_file().unwrap().path, middle);
            assert!(state.displayed_waveform().is_some());
            state.poll_waveform();
        }
        assert!(state.displayed_waveform().is_some());
        assert_eq!(state.info_file().unwrap().path, last);
        state.search_push_char('z');
        state.poll_scan();
        state.poll_waveform();
        assert!(state.info_file().is_none() && state.displayed_waveform().is_none());
    }

    #[test]
    fn uncached_walk_streams_in_path_order() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "b.wav",
            "a.wav",
            "a/nested/z.wav",
            "a/e.mp3",
            "a/.ignored.wav",
            "a/readme",
        ] {
            let path = root.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, []).unwrap();
        }
        let (tx, rx) = sync_channel(8);
        scan_audio_files(root.path(), tx);
        let paths: Vec<_> = rx
            .into_iter()
            .map(|f| f.path.strip_prefix(root.path()).unwrap().to_owned())
            .collect();
        assert_eq!(
            paths,
            ["a/e.mp3", "a/nested/z.wav", "a.wav", "b.wav"].map(PathBuf::from)
        );
    }

    #[test]
    fn finishing_a_scan_keeps_browse_position_and_shuffled_results() {
        let mut state = AudioModeState::new(PathBuf::new(), false, false, false, false, 1.0, false);
        let (tx, rx) = channel();
        state.scan_receiver = Some(rx);
        let send = |name: &str| {
            tx.send(AudioFile {
                path: name.into(),
                filename: name.into(),
                description: None,
            })
            .unwrap()
        };
        for name in ["a.wav", "b.wav", "c.wav", "d.mp3", "e.wav"] {
            send(name);
        }
        state.search_push_char('w');
        state.poll_scan();
        state.shuffle();
        state.move_to_bottom();
        state.adjust_scroll(2);
        let order = state.filtered_indices.clone();
        let path = state.selected_file().unwrap().path.clone();
        let position = (state.selected, state.scroll_offset);
        send("f.wav");
        drop(tx);
        state.poll_scan();
        assert!(state.scan_complete && state.is_shuffled);
        assert_eq!(state.filtered_indices[..order.len()], order);
        assert_eq!(state.filtered_indices[order.len()..], [5]);
        assert_eq!(state.selected_file().unwrap().path, path);
        assert_eq!((state.selected, state.scroll_offset), position);
        state.jump_to_random();
        assert_eq!(state.filtered_indices, [0, 1, 2, 4, 5]);
        assert_eq!(state.selected_file().unwrap().path, path);
    }
}

#[cfg(test)]
mod index_tests {
    use super::*;

    #[test]
    fn failed_write_or_walk_preserves_rows_and_leaves_index_incomplete() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("recordings");
        std::fs::create_dir(&root).unwrap();
        let db_path = temp.path().join("index.db");
        let path = root.join("original.wav");
        std::fs::write(&path, b"one").unwrap();
        let sync = || build_audio_index(&root, channel().0, Database::open(&db_path).unwrap());
        sync().unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::write(root.join("replacement.wav"), b"two").unwrap();
        rusqlite::Connection::open(&db_path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_write BEFORE INSERT ON audio_files
             BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
            )
            .unwrap();
        assert!(sync().unwrap_err().contains("fixture write failure"));
        let db = Database::open(&db_path).unwrap();
        assert!(!db.is_complete().unwrap());
        assert_eq!(db.get_all_files().unwrap()[0].file_name, "original.wav");
        std::fs::rename(&root, temp.path().join("moved")).unwrap();
        assert!(sync().is_err());
        assert!(!db.is_complete().unwrap());
        assert_eq!(db.get_all_files().unwrap()[0].file_name, "original.wav");
    }
}
