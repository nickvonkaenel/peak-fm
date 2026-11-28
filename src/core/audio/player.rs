use rodio::{Decoder, OutputStream, OutputStreamHandle, Sample, Sink, Source};
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

use parking_lot::Mutex;
use std::time::{Duration, Instant};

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

fn open_decoder(path: &std::path::Path) -> Result<FileDecoder, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open audio file: {e}"))?;
    Decoder::new(BufReader::new(file)).map_err(|e| format!("Failed to decode audio file: {e}"))
}

fn prepare_seek(
    (path, position): (PathBuf, Duration),
    cancelled: &dyn Fn() -> bool,
) -> Result<FileDecoder, String> {
    let mut decoder = open_decoder(&path)?;
    if position.is_zero() {
        return Ok(decoder);
    }
    match decoder.try_seek(position) {
        Ok(()) => return Ok(decoder),
        Err(err) if !err.source_intact() => decoder = open_decoder(&path)?,
        Err(_) => {}
    }
    // Fall back to decoding for formats without native seeks. Check for a
    // replacement request between chunks even during long-distance seeks.
    let frames = (position.as_nanos() * decoder.sample_rate() as u128) / 1_000_000_000;
    let mut remaining = frames * decoder.channels() as u128;
    while remaining > 0 {
        if cancelled() {
            return Err("Seek cancelled".into());
        }
        let chunk = remaining.min(4096) as usize;
        if decoder.nth(chunk - 1).is_none() {
            break;
        }
        remaining -= chunk as u128;
    }
    Ok(decoder)
}

#[derive(Clone, Copy)]
struct PendingSeek {
    position: Duration,
    paused: bool,
}

pub struct AudioPlayer {
    seeks: LatestWorker<(PathBuf, Duration), Result<FileDecoder, String>>,
    pending_seek: Mutex<Option<PendingSeek>>,
    _stream: OutputStream,
    stream_handle: OutputStreamHandle,
    current_sink: Arc<Mutex<Option<Sink>>>,
    current_file: Arc<Mutex<Option<PathBuf>>>,
    volume: Arc<Mutex<f32>>,
    pitch: Arc<Mutex<f32>>,
    play_start_time: Arc<Mutex<Option<Instant>>>,
    paused_position: Arc<Mutex<Duration>>,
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
            play_start_time: Arc::new(Mutex::new(None)),
            paused_position: Arc::new(Mutex::new(Duration::from_secs(0))),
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
        let decoded = open_decoder(&path)?;
        let total_duration = decoded.total_duration();
        self.replace_source(decoded, Duration::ZERO, false)?;
        self.seeks.replace(None);
        *self.pending_seek.lock() = None;
        *self.current_file.lock() = Some(path);
        *self.duration.lock() = total_duration;
        Ok(())
    }

    fn replace_source(
        &self,
        decoded: FileDecoder,
        position: Duration,
        paused: bool,
    ) -> Result<(), String> {
        let volume = *self.volume.lock();
        let pitch = *self.pitch.lock();
        let channels = decoded.channels();
        let converted = decoded.convert_samples::<f32>();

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
        *self.play_start_time.lock() = (!paused).then(Instant::now);
        *self.paused_position.lock() = position;

        Ok(())
    }

    pub fn pause(&self) {
        if let Some(pending) = self.pending_seek.lock().as_mut() {
            pending.paused = true;
        }
        if let Some(sink) = self.current_sink.lock().as_ref() {
            // Save current position when pausing (convert real time to content time)
            if let Some(start_time) = *self.play_start_time.lock() {
                let elapsed = start_time.elapsed();
                let pitch = *self.pitch.lock();
                let current_paused = *self.paused_position.lock();
                // Convert real time to content time: content_time = real_time * pitch
                let content_elapsed = Duration::from_secs_f32(elapsed.as_secs_f32() * pitch);
                *self.paused_position.lock() = current_paused + content_elapsed;
            }
            *self.play_start_time.lock() = None;
            sink.pause();
        }
    }

    pub fn resume(&self) {
        if let Some(pending) = self.pending_seek.lock().as_mut() {
            pending.paused = false;
            return;
        }
        if let Some(sink) = self.current_sink.lock().as_ref() {
            // Restart timer when resuming
            *self.play_start_time.lock() = Some(Instant::now());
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
        *self.play_start_time.lock() = None;
        *self.paused_position.lock() = Duration::from_secs(0);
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
        // Check if the sink is empty (file finished)
        let sink_lock = self.current_sink.lock();
        let is_empty = sink_lock.as_ref().map(|sink| sink.empty()).unwrap_or(true);
        drop(sink_lock);

        // If sink is empty, reset the timer
        if is_empty {
            if self.play_start_time.lock().is_some() {
                // File just finished, save the final position
                let paused_pos = *self.paused_position.lock();
                if let Some(start_time) = self.play_start_time.lock().take() {
                    let elapsed = start_time.elapsed();
                    let pitch = *self.pitch.lock();
                    // Convert real time to content time
                    let content_elapsed = Duration::from_secs_f32(elapsed.as_secs_f32() * pitch);
                    *self.paused_position.lock() = paused_pos + content_elapsed;
                }
            }
            return *self.paused_position.lock();
        }

        let paused_pos = *self.paused_position.lock();

        if let Some(start_time) = *self.play_start_time.lock() {
            // Currently playing - calculate content position
            // Content position = paused_pos + (real_time_elapsed * pitch)
            let elapsed = start_time.elapsed();
            let pitch = *self.pitch.lock();
            let content_elapsed = Duration::from_secs_f32(elapsed.as_secs_f32() * pitch);
            paused_pos + content_elapsed
        } else {
            // Paused or stopped - return the paused position (content time)
            paused_pos
        }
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
    fn seek_preparation_positions_decoder_on_stereo_frame_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("seek.wav");
        let samples = crate::core::audio::write_test_wave(&path);
        let mut decoder = prepare_seek((path, Duration::from_millis(200)), &|| false).unwrap();
        let sample = 1600 * 2;
        assert_eq!(decoder.next(), Some(samples[sample]));
        assert_eq!(decoder.next(), Some(samples[sample + 1]));
    }
}
