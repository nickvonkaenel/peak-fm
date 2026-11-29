use rodio::{Decoder, OutputStream, OutputStreamHandle, Sample, Sink, Source};
use std::fs::File;
use std::io::{BufReader, Seek};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

use parking_lot::Mutex;
use std::time::Duration;

use super::tapped_source::TappedSource;
use super::worker::LatestWorker;

/// Temporarily suppress stderr output (for rodio/cpal errors when audio device is lost)
#[cfg(unix)]
fn suppress_stderr<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    use std::os::unix::io::AsRawFd;
    unsafe {
        let stderr_fd = std::io::stderr().as_raw_fd();
        let saved_fd = libc::dup(stderr_fd);
        let dev_null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
        libc::dup2(dev_null, stderr_fd);
        libc::close(dev_null);

        let result = f();

        if saved_fd >= 0 {
            libc::dup2(saved_fd, stderr_fd);
            libc::close(saved_fd);
        }
        result
    }
}

#[cfg(windows)]
fn suppress_stderr<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    unsafe {
        // Get the current stderr handle
        const STD_ERROR_HANDLE: u32 = 0xFFFFFFF4_u32; // -12 in u32
        let get_std_handle = |n: u32| -> HANDLE {
            extern "system" {
                fn GetStdHandle(nStdHandle: u32) -> HANDLE;
            }
            GetStdHandle(n)
        };
        let set_std_handle = |n: u32, h: HANDLE| -> bool {
            extern "system" {
                fn SetStdHandle(nStdHandle: u32, hHandle: HANDLE) -> i32;
            }
            SetStdHandle(n, h) != 0
        };

        let original_stderr = get_std_handle(STD_ERROR_HANDLE);

        // Redirect stderr to NUL
        let nul_path: Vec<u16> = "NUL\0".encode_utf16().collect();
        let nul_handle = CreateFileW(
            PCWSTR(nul_path.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE(std::ptr::null_mut()),
        );

        if let Ok(nul) = nul_handle {
            let _ = set_std_handle(STD_ERROR_HANDLE, nul);
        }

        let result = f();

        // Restore stderr
        if original_stderr != INVALID_HANDLE_VALUE {
            let _ = set_std_handle(STD_ERROR_HANDLE, original_stderr);
        }

        result
    }
}

#[cfg(not(any(unix, windows)))]
fn suppress_stderr<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    f()
}

/// Wrapper that converts 5-channel audio to 6-channel by adding a silent LFE channel
struct FiveToSixChannel<S>
where
    S: Source,
    S::Item: rodio::Sample,
{
    source: S,
    buffer: Vec<S::Item>,
    buffer_pos: usize,
}

impl<S> FiveToSixChannel<S>
where
    S: Source,
    S::Item: rodio::Sample,
{
    fn new(source: S) -> Self {
        Self {
            source,
            buffer: Vec::new(),
            buffer_pos: 0,
        }
    }
}

impl<S> Iterator for FiveToSixChannel<S>
where
    S: Source,
    S::Item: rodio::Sample,
{
    type Item = S::Item;

    fn next(&mut self) -> Option<Self::Item> {
        // If we have buffered samples, return them first
        if self.buffer_pos < self.buffer.len() {
            let sample = self.buffer[self.buffer_pos];
            self.buffer_pos += 1;
            return Some(sample);
        }

        // Read 5 samples from source and add a silent 6th
        self.buffer.clear();
        self.buffer_pos = 0;

        for _ in 0..5 {
            if let Some(sample) = self.source.next() {
                self.buffer.push(sample);
            } else {
                // Source exhausted
                if self.buffer.is_empty() {
                    return None;
                }
                break;
            }
        }

        // Add silent LFE channel
        if !self.buffer.is_empty() {
            self.buffer.push(S::Item::zero_value());
        }

        // Return first sample from buffer
        if !self.buffer.is_empty() {
            self.buffer_pos = 1;
            Some(self.buffer[0])
        } else {
            None
        }
    }
}

impl<S> Source for FiveToSixChannel<S>
where
    S: Source,
    S::Item: rodio::Sample,
{
    fn current_frame_len(&self) -> Option<usize> {
        self.source.current_frame_len().map(|len| (len / 5) * 6)
    }

    fn channels(&self) -> u16 {
        6 // Always output 6 channels
    }

    fn sample_rate(&self) -> u32 {
        self.source.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.source.total_duration()
    }
}

type FileDecoder = Decoder<BufReader<File>>;

// Keep a handle to the original file so every pass can start a fresh decoder. A rename during playback must not change which sound repeats.
struct OpenSound {
    file: File,
    decoder: FileDecoder,
}

impl OpenSound {
    fn open(path: &std::path::Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| format!("Failed to open audio file: {e}"))?;
        let decoder = Self::decoder_from_start(&mut file)?;
        Ok(Self { file, decoder })
    }

    fn decoder_from_start(file: &mut File) -> Result<FileDecoder, String> {
        file.rewind().map_err(|e| e.to_string())?;
        let reader = BufReader::new(file.try_clone().map_err(|e| e.to_string())?);
        Decoder::new(reader).map_err(|e| format!("Failed to decode audio file: {e}"))
    }
}

fn prepare_seek(
    (path, position): (PathBuf, Duration),
    cancelled: &dyn Fn() -> bool,
) -> Result<OpenSound, String> {
    let mut sound = OpenSound::open(&path)?;
    if position.is_zero() {
        return Ok(sound);
    }
    match sound.decoder.try_seek(position) {
        Ok(()) => return Ok(sound),
        Err(err) if !err.source_intact() => {
            sound.decoder = OpenSound::decoder_from_start(&mut sound.file)?
        }
        Err(_) => {}
    }
    // Fall back to decoding for formats without native seeks. Check for a
    // replacement request between chunks even during long-distance seeks.
    let frames = (position.as_nanos() * sound.decoder.sample_rate() as u128) / 1_000_000_000;
    let mut remaining = frames * sound.decoder.channels() as u128;
    while remaining > 0 {
        if cancelled() {
            return Err("Seek cancelled".into());
        }
        let chunk = remaining.min(4096) as usize;
        if sound.decoder.nth(chunk - 1).is_none() {
            break;
        }
        remaining -= chunk as u128;
    }
    Ok(sound)
}

#[derive(Default)]
struct PlaybackProgress {
    position_us: AtomicU64,
    loop_error: Mutex<Option<String>>,
}

/// Stream the next pass in the same sink, before pitch conversion and analysis.
struct PlaybackSource {
    file: File,
    decoder: rodio::source::TrackPosition<FileDecoder>,
    looping: Arc<AtomicBool>,
    offset: Duration,
    progress: Arc<PlaybackProgress>,
    finished: bool,
}

impl PlaybackSource {
    fn new(sound: OpenSound, looping: Arc<AtomicBool>, offset: Duration) -> Self {
        Self {
            file: sound.file,
            decoder: sound.decoder.track_position(),
            looping,
            offset,
            progress: Arc::new(PlaybackProgress {
                position_us: AtomicU64::new(offset.as_micros() as u64),
                ..Default::default()
            }),
            finished: false,
        }
    }

    fn publish_position(&self) {
        let position = self.offset + self.decoder.get_pos();
        self.progress
            .position_us
            .store(position.as_micros() as u64, Ordering::Relaxed);
    }

    fn restart(&mut self) -> Result<Option<i16>, String> {
        // Recreate codec state as well as rewinding the file. Some container
        // decoders cannot seek after EOF or retain samples from the last pass.
        self.decoder = OpenSound::decoder_from_start(&mut self.file)?.track_position();
        self.offset = Duration::ZERO;
        self.publish_position();
        Ok(self.decoder.next())
    }
}

impl Iterator for PlaybackSource {
    type Item = i16;

    fn next(&mut self) -> Option<i16> {
        if self.finished {
            return None;
        }
        if let Some(sample) = self.decoder.next() {
            return Some(sample);
        }
        self.publish_position();
        if self.looping.load(Ordering::Relaxed) {
            match self.restart() {
                Ok(Some(first)) => return Some(first),
                Ok(None) => (),
                Err(err) => *self.progress.loop_error.lock() = Some(err),
            }
        }
        self.finished = true;
        None
    }
}

impl Source for PlaybackSource {
    fn current_frame_len(&self) -> Option<usize> {
        self.decoder.current_frame_len().filter(|&len| len != 0)
    }
    fn channels(&self) -> u16 {
        self.decoder.channels()
    }
    fn sample_rate(&self) -> u32 {
        self.decoder.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[derive(Clone, Copy)]
struct PendingSeek {
    position: Duration,
    paused: bool,
}

pub struct AudioPlayer {
    seeks: LatestWorker<(PathBuf, Duration), Result<OpenSound, String>>,
    pending_seek: Mutex<Option<PendingSeek>>,
    _stream: OutputStream,
    stream_handle: OutputStreamHandle,
    current_sink: Arc<Mutex<Option<Sink>>>,
    current_file: Arc<Mutex<Option<PathBuf>>>,
    volume: Arc<Mutex<f32>>,
    pitch: Arc<Mutex<f32>>,
    looping: Arc<AtomicBool>,
    progress: Mutex<Arc<PlaybackProgress>>,
    /// Total duration reported by the decoder for the current file, if known.
    duration: Mutex<Option<Duration>>,
    analyzer_sender: Option<SyncSender<(Vec<f32>, u16, u32)>>,
}

impl AudioPlayer {
    pub fn new() -> Option<Self> {
        let (stream, stream_handle) = OutputStream::try_default().ok()?;

        Some(Self {
            seeks: LatestWorker::new(prepare_seek),
            pending_seek: Mutex::new(None),
            _stream: stream,
            stream_handle,
            current_sink: Arc::new(Mutex::new(None)),
            current_file: Arc::new(Mutex::new(None)),
            volume: Arc::new(Mutex::new(1.0)),
            pitch: Arc::new(Mutex::new(1.0)),
            looping: Arc::new(AtomicBool::new(false)),
            progress: Mutex::default(),
            duration: Mutex::new(None),
            analyzer_sender: None,
        })
    }

    /// Enable analyzer - store the sender for tapping audio samples
    pub fn enable_analyzer(&mut self, sender: SyncSender<(Vec<f32>, u16, u32)>) {
        self.analyzer_sender = Some(sender);
    }

    /// Disable analyzer
    pub fn disable_analyzer(&mut self) {
        self.analyzer_sender = None;
    }

    pub fn play(&self, path: PathBuf) -> Result<(), String> {
        let decoded = OpenSound::open(&path)?;
        let total_duration = decoded.decoder.total_duration();
        self.replace_source(decoded, Duration::ZERO, false)?;
        self.seeks.replace(None);
        *self.pending_seek.lock() = None;
        *self.current_file.lock() = Some(path);
        *self.duration.lock() = total_duration;
        Ok(())
    }

    fn replace_source(
        &self,
        decoded: OpenSound,
        position: Duration,
        paused: bool,
    ) -> Result<(), String> {
        let volume = *self.volume.lock();
        let pitch = *self.pitch.lock();
        let source = PlaybackSource::new(decoded, self.looping.clone(), position);
        let progress = source.progress.clone();
        let channels = source.channels();
        let converted = source
            .periodic_access(Duration::from_millis(4), |s| s.publish_position())
            .convert_samples::<f32>();

        // Create new sink - suppress stderr from rodio/cpal when device is unavailable
        let sink = suppress_stderr(|| Sink::try_new(&self.stream_handle))
            .map_err(|_| "Audio device unavailable".to_string())?;

        sink.set_volume(volume);

        // Wrap with TappedSource if analyzer is enabled
        let source: Box<dyn Source<Item = f32> + Send> =
            if let Some(ref sender) = self.analyzer_sender {
                // Analyzer enabled - apply pitch first, then tap the audio stream
                // This ensures the analyzer sees the actual pitched audio being played
                if channels == 5 {
                    let pitched = FiveToSixChannel::new(converted).speed(pitch);
                    let tapped = TappedSource::new(pitched, sender.clone(), 6);
                    Box::new(tapped)
                } else {
                    let pitched = converted.speed(pitch);
                    let tapped = TappedSource::new(pitched, sender.clone(), channels);
                    Box::new(tapped)
                }
            } else {
                // No analyzer - use original flow
                if channels == 5 {
                    Box::new(FiveToSixChannel::new(converted).speed(pitch))
                } else {
                    Box::new(converted.speed(pitch))
                }
            };

        if paused {
            sink.pause();
        }
        if let Some(old) = self.current_sink.lock().take() {
            old.stop();
        }
        sink.append(source);
        *self.current_sink.lock() = Some(sink);
        *self.progress.lock() = progress;

        Ok(())
    }

    pub fn pause(&self) {
        if let Some(pending) = self.pending_seek.lock().as_mut() {
            pending.paused = true;
        }
        if let Some(sink) = self.current_sink.lock().as_ref() {
            sink.pause();
        }
    }

    pub fn resume(&self) {
        if let Some(pending) = self.pending_seek.lock().as_mut() {
            pending.paused = false;
            return;
        }
        if let Some(sink) = self.current_sink.lock().as_ref() {
            sink.play();
        }
    }

    pub fn toggle_pause(&self) {
        if self.is_paused() {
            self.resume();
        } else if self.is_playing() {
            self.pause();
        }
    }

    pub fn stop(&self) {
        self.seeks.replace(None);
        *self.pending_seek.lock() = None;
        let mut sink_lock = self.current_sink.lock();
        if let Some(sink) = sink_lock.take() {
            sink.stop();
        }
        drop(sink_lock);

        *self.current_file.lock() = None;
        *self.progress.lock() = Arc::default();
        *self.duration.lock() = None;
    }

    /// Total duration of the current file as reported by the decoder.
    pub fn duration(&self) -> Option<Duration> {
        *self.duration.lock()
    }

    pub fn is_playing(&self) -> bool {
        if let Some(pending) = *self.pending_seek.lock() {
            return !pending.paused;
        }
        self.current_sink
            .lock()
            .as_ref()
            .map(|sink| !sink.is_paused() && !sink.empty())
            .unwrap_or(false)
    }

    pub fn is_paused(&self) -> bool {
        if let Some(pending) = *self.pending_seek.lock() {
            return pending.paused;
        }
        self.current_sink
            .lock()
            .as_ref()
            .map(|sink| sink.is_paused())
            .unwrap_or(false)
    }

    pub fn is_stopped(&self) -> bool {
        if self.pending_seek.lock().is_some() {
            return false;
        }
        self.current_sink
            .lock()
            .as_ref()
            .map(|sink| sink.empty())
            .unwrap_or(true)
    }

    pub fn set_volume(&self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        *self.volume.lock() = volume;

        if let Some(sink) = self.current_sink.lock().as_ref() {
            sink.set_volume(volume);
        }
    }

    pub fn set_pitch(&self, pitch: f32) {
        *self.pitch.lock() = pitch;
        // Note: Pitch change requires restarting playback with new source
        // The app will handle this by calling play() again when pitch changes
    }

    pub fn current_file(&self) -> Option<PathBuf> {
        self.current_file.lock().clone()
    }

    pub fn get_position(&self) -> Duration {
        if let Some(pending) = *self.pending_seek.lock() {
            return pending.position;
        }
        Duration::from_micros(self.progress.lock().position_us.load(Ordering::Relaxed))
    }

    pub fn take_loop_error(&self) -> Option<String> {
        self.progress.lock().loop_error.lock().take()
    }

    pub fn set_looping(&self, enabled: bool) {
        self.looping.store(enabled, Ordering::Relaxed);
    }

    pub fn seek(&self, position: Duration) {
        let Some(path) = self.current_file() else {
            return;
        };
        let paused = !self.is_playing();
        if !paused && !self.is_seeking() {
            self.pause();
        }
        *self.pending_seek.lock() = Some(PendingSeek { position, paused });
        self.seeks.replace(Some((path, position)));
    }

    pub fn is_seeking(&self) -> bool {
        self.pending_seek.lock().is_some()
    }

    pub fn poll_seek(&self) -> Result<(), String> {
        if let Some(result) = self.seeks.take() {
            let pending = self.pending_seek.lock().take();
            if let Some(pending) = pending {
                let replace = result.and_then(|decoder| {
                    self.replace_source(decoder, pending.position, pending.paused)
                });
                if replace.is_err() && !pending.paused {
                    self.resume();
                }
                return replace;
            }
        }
        Ok(())
    }

    /// Get elapsed playback time (alias for get_position for compatibility)
    pub fn elapsed(&self) -> Duration {
        self.get_position()
    }

    /// Get progress as a fraction (0.0 to 1.0) given a duration
    pub fn progress(&self, duration: Duration) -> f32 {
        if duration.is_zero() {
            0.0
        } else {
            (self.get_position().as_secs_f32() / duration.as_secs_f32()).min(1.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabling_loop_after_a_seek_repeats_the_whole_sound_until_disabled() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("loop.wav");
        let samples = crate::core::audio::write_test_wave(&path);
        let offset = Duration::from_millis(200);
        let sound = prepare_seek((path, offset), &|| false).unwrap();
        let looping = Arc::new(AtomicBool::new(false));
        let mut source = PlaybackSource::new(sound, looping.clone(), offset);
        let remaining = &samples[1600 * 2..];
        assert!(source
            .by_ref()
            .take(remaining.len())
            .eq(remaining.iter().copied()));
        looping.store(true, Ordering::Relaxed);
        assert!(source
            .by_ref()
            .take(samples.len())
            .eq(samples.iter().copied()));
        assert_eq!(source.next(), Some(samples[0]));
        source.publish_position();
        assert!(source.progress.position_us.load(Ordering::Relaxed) < 100);
        looping.store(false, Ordering::Relaxed);
        assert!(source.by_ref().eq(samples[1..].iter().copied()));
        looping.store(true, Ordering::Relaxed);
        assert_eq!(source.next(), None);
    }

    #[test]
    fn looping_an_empty_wav_reaches_eof() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("empty.wav");
        crate::core::audio::write_test_wave(&path);
        let mut header = std::fs::read(&path).unwrap();
        header.truncate(44);
        header[4..8].copy_from_slice(&36_u32.to_le_bytes());
        header[40..44].copy_from_slice(&0_u32.to_le_bytes());
        std::fs::write(&path, header).unwrap();
        let sound = OpenSound::open(&path).unwrap();
        let mut source =
            PlaybackSource::new(sound, Arc::new(AtomicBool::new(true)), Duration::ZERO);
        assert_eq!(source.next(), None);
        assert!(source.finished);
    }

    #[test]
    fn seek_preparation_positions_decoder_on_stereo_frame_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("seek.wav");
        let samples = crate::core::audio::write_test_wave(&path);
        let mut decoder = prepare_seek((path, Duration::from_millis(200)), &|| false).unwrap();
        let sample = 1600 * 2;
        assert_eq!(decoder.decoder.next(), Some(samples[sample]));
        assert_eq!(decoder.decoder.next(), Some(samples[sample + 1]));
    }
}
