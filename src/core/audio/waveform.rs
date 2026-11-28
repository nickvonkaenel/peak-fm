use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, SystemTime};

use crate::paths::APP_DIR_NAME;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

// Version 1: 200 peaks
// Version 2: 400 peaks
// Version 3: 400 peaks + accurate duration + sample rate
const WAVEFORM_CACHE_VERSION: u32 = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WaveformData {
    pub version: u32,
    pub peaks: Vec<(f32, f32)>,        // (min, max) for each bucket
    pub duration: Option<StdDuration>, // Accurate duration from decoded samples
    pub sample_rate: Option<u32>,
}

impl WaveformData {
    pub fn is_empty(&self) -> bool {
        self.peaks.is_empty()
    }

    /// Get the maximum absolute peak value in the waveform
    pub fn get_max_peak(&self) -> f32 {
        self.peaks
            .iter()
            .map(|(min, max)| max.abs().max(min.abs()))
            .fold(0.0f32, f32::max)
    }

    /// Calculate normalization gain to bring peaks to target level
    /// Typical usage: target_level = 10^(-1/20) ≈ 0.8913 for -1 dB
    pub fn calculate_normalize_gain(&self, target_level: f32) -> f32 {
        let max_peak = self.get_max_peak();
        if max_peak > 0.0001 {
            // Avoid division by near-zero
            target_level / max_peak
        } else {
            1.0 // No gain if essentially silent
        }
    }

    /// Check if the given position ratio (0.0-1.0) is in a silent region
    pub fn is_silent_at(&self, pos_ratio: f32, silence_threshold: f32) -> bool {
        if self.peaks.is_empty() {
            return true;
        }

        // Convert position ratio to peak index
        let idx = ((pos_ratio * self.peaks.len() as f32) as usize)
            .min(self.peaks.len().saturating_sub(1));

        // Check current position and a few surrounding peaks for silence
        let check_range = 3; // Check +/-3 peaks around current position
        let start_idx = idx.saturating_sub(check_range);
        let end_idx = (idx + check_range).min(self.peaks.len());

        // If most peaks in this range are silent, consider it a silent region
        let mut silent_count = 0;
        let mut total_count = 0;

        for i in start_idx..end_idx {
            let (min, max) = self.peaks[i];
            let amplitude = max.abs().max(min.abs());

            if amplitude < silence_threshold {
                silent_count += 1;
            }
            total_count += 1;
        }

        // Consider it silent if >70% of checked peaks are silent
        silent_count as f32 / total_count as f32 > 0.7
    }

    /// Find the immediate next sound from current position (for auto-skip during playback)
    /// Returns the position ratio of the next non-silent sample, or None if not found
    pub fn find_immediate_next_sound(
        &self,
        current_pos_ratio: f32,
        silence_threshold: f32,
    ) -> Option<f32> {
        if self.peaks.is_empty() {
            return None;
        }

        // Convert position ratio to peak index
        let current_idx = ((current_pos_ratio * self.peaks.len() as f32) as usize)
            .min(self.peaks.len().saturating_sub(1));

        // Skip ahead beyond the silence detection window to avoid seek loops
        // is_silent_at checks +/- 3 peaks, so we need to skip at least 7 peaks ahead
        let min_skip_peaks = 7;
        let start_idx = (current_idx + min_skip_peaks).min(self.peaks.len().saturating_sub(1));

        // Search for the first non-silent peak
        for i in start_idx..self.peaks.len() {
            let (min, max) = self.peaks[i];
            let amplitude = max.abs().max(min.abs());

            if amplitude >= silence_threshold {
                // Found sound - return this position
                return Some(i as f32 / self.peaks.len() as f32);
            }
        }

        None
    }

    /// Find the next region after a silent section, starting from the given position ratio (0.0-1.0)
    /// Returns the position ratio of the next non-silent region, or None if not found
    pub fn find_next_region(&self, current_pos_ratio: f32, silence_threshold: f32) -> Option<f32> {
        if self.peaks.is_empty() {
            return None;
        }

        // Convert position ratio to peak index, clamping to valid range
        let current_idx = ((current_pos_ratio * self.peaks.len() as f32) as usize)
            .min(self.peaks.len().saturating_sub(1));

        // Skip at least 5% forward to avoid finding the current region
        let min_skip = (self.peaks.len() as f32 * 0.05) as usize;
        let start_idx = (current_idx + min_skip).min(self.peaks.len() - 1);

        // Don't search in the last 10% of the file to avoid detecting tail silence as a region
        let max_search_idx = (self.peaks.len() as f32 * 0.90) as usize;

        // Require at least 10 consecutive silent peaks to consider it real silence (hysteresis)
        let min_silence_peaks = 10;
        let mut silence_count = 0;

        for i in start_idx..max_search_idx.min(self.peaks.len()) {
            let (min, max) = self.peaks[i];
            let amplitude = max.abs().max(min.abs());

            if amplitude < silence_threshold {
                silence_count += 1;
            } else {
                // Sound detected
                if silence_count >= min_silence_peaks {
                    // We had sustained silence and now found sound - this is the start of next region
                    return Some(i as f32 / self.peaks.len() as f32);
                }
                // Reset if we didn't have enough sustained silence
                silence_count = 0;
            }
        }

        None
    }

    /// Find the previous region before a silent section, starting from the given position ratio (0.0-1.0)
    /// Returns the position ratio of the previous non-silent region, or None if not found
    pub fn find_previous_region(
        &self,
        current_pos_ratio: f32,
        silence_threshold: f32,
    ) -> Option<f32> {
        if self.peaks.is_empty() {
            return None;
        }

        // Convert position ratio to peak index, clamping to valid range
        let current_idx = ((current_pos_ratio * self.peaks.len() as f32) as usize)
            .min(self.peaks.len().saturating_sub(1));

        if current_idx == 0 {
            return Some(0.0);
        }

        // Require at least 10 consecutive silent peaks to consider it real silence (hysteresis)
        let min_silence_peaks = 10;

        // Phase 1: Skip backwards through current sound region (if we're in one)
        let mut i = current_idx;
        let mut silence_count = 0;

        while i > 0 {
            let (min, max) = self.peaks[i];
            let amplitude = max.abs().max(min.abs());
            if amplitude < silence_threshold {
                silence_count += 1;
                if silence_count >= min_silence_peaks {
                    // Found sustained silence, move to phase 2
                    break;
                }
            } else {
                silence_count = 0;
            }
            i -= 1;
        }

        if i == 0 {
            // We're in the first region
            return Some(0.0);
        }

        // Phase 2: Continue skipping backwards through silence
        while i > 0 {
            let (min, max) = self.peaks[i];
            let amplitude = max.abs().max(min.abs());
            if amplitude >= silence_threshold {
                // Found sound again - this is the previous region, now find its start
                break;
            }
            i -= 1;
        }

        if i == 0 {
            return Some(0.0);
        }

        // Phase 3: Find the start of this previous region
        let mut region_start = i;
        silence_count = 0;

        while region_start > 0 {
            let (min, max) = self.peaks[region_start - 1];
            let amplitude = max.abs().max(min.abs());
            if amplitude < silence_threshold {
                silence_count += 1;
                if silence_count >= min_silence_peaks {
                    // Found sustained silence before this region
                    break;
                }
            } else {
                silence_count = 0;
            }
            region_start -= 1;
        }

        Some(region_start as f32 / self.peaks.len() as f32)
    }

    /// Find the last region in the waveform
    /// Returns the position ratio of the start of the last sound region
    pub fn find_last_region(&self, silence_threshold: f32) -> Option<f32> {
        if self.peaks.is_empty() {
            return None;
        }

        // Start from the end (90% to avoid tail silence) and search backwards
        let max_search_idx = (self.peaks.len() as f32 * 0.90) as usize;
        let min_silence_peaks = 10;
        let mut silence_count = 0;
        let mut i = max_search_idx;

        // Phase 1: Skip backwards through any trailing silence
        while i > 0 {
            let (min, max) = self.peaks[i];
            let amplitude = max.abs().max(min.abs());
            if amplitude >= silence_threshold {
                // Found sound, this is in the last region
                break;
            }
            i -= 1;
        }

        if i == 0 {
            return Some(0.0);
        }

        // Phase 2: Find the start of this last region
        let mut region_start = i;
        while region_start > 0 {
            let (min, max) = self.peaks[region_start];
            let amplitude = max.abs().max(min.abs());
            if amplitude < silence_threshold {
                silence_count += 1;
                if silence_count >= min_silence_peaks {
                    // Found sustained silence, the region starts after this
                    region_start += min_silence_peaks;
                    break;
                }
            } else {
                silence_count = 0;
            }
            region_start -= 1;
        }

        Some(region_start as f32 / self.peaks.len() as f32)
    }

    fn decode_peaks(
        path: &Path,
        target_width: usize,
        exact_samples: Option<u64>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Self, u64, Option<u64>), String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let meta_opts: MetadataOptions = Default::default();
        let fmt_opts: FormatOptions = Default::default();

        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &fmt_opts, &meta_opts)
            .map_err(|e| format!("Failed to probe audio format: {}", e))?;

        let mut format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| "No suitable audio track found".to_string())?;

        let track_id = track.id;
        let sample_rate = track.codec_params.sample_rate;
        let channels = track.codec_params.channels.map(|c| c.count());

        let mut decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions { verify: false })
            .map_err(|e| format!("Failed to create decoder: {}", e))?;

        let expected =
            exact_samples.or_else(|| track.codec_params.n_frames?.checked_mul(channels? as u64));
        let mut total = 0u64;
        let mut peaks = Vec::with_capacity(target_width);
        let mut sample_buf: Option<SampleBuffer<f32>> = None;
        let mut bucket = 0u64;
        let width = target_width as u64;
        let mut extrema = (f32::INFINITY, f32::NEG_INFINITY);
        loop {
            if cancelled() {
                return Err("Waveform cancelled".into());
            }
            let packet = match format.next_packet() {
                Ok(packet) => packet,
                Err(symphonia::core::errors::Error::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break
                }
                Err(err) => return Err(err.to_string()),
            };
            if packet.track_id() != track_id {
                continue;
            }
            let decoded = match decoder.decode(&packet) {
                Ok(decoded) => decoded,
                Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
                Err(err) => return Err(err.to_string()),
            };
            let count = (decoded.frames() * decoded.spec().channels.count()) as u64;
            let start = total;
            total += count;
            let Some(expected) = expected.filter(|n| *n >= total) else {
                continue;
            };
            if width == 0 {
                continue;
            }
            let capacity = decoded.capacity() * decoded.spec().channels.count();
            if sample_buf
                .as_ref()
                .is_none_or(|buf| buf.capacity() < capacity)
            {
                sample_buf = Some(SampleBuffer::new(
                    decoded.capacity() as u64,
                    *decoded.spec(),
                ));
            }
            let buf = sample_buf.as_mut().unwrap();
            buf.copy_interleaved_ref(decoded);
            let mut pos = start;
            while pos < total {
                let end = ((bucket + 1) as u128 * expected as u128 / width as u128) as u64;
                let limit = end.min(total);
                for &sample in &buf.samples()[(pos - start) as usize..(limit - start) as usize] {
                    extrema = (extrema.0.min(sample), extrema.1.max(sample));
                }
                pos = limit;
                if pos == end {
                    if extrema.0 <= extrema.1 {
                        peaks.push(extrema);
                    }
                    extrema = (f32::INFINITY, f32::NEG_INFINITY);
                    bucket += 1;
                }
            }
        }
        let duration = match (sample_rate, channels) {
            (Some(rate), Some(ch)) if total > 0 && rate > 0 && ch > 0 => Some(
                StdDuration::from_secs_f64((total / ch as u64) as f64 / rate as f64),
            ),
            _ => None,
        };
        Ok((
            Self {
                version: WAVEFORM_CACHE_VERSION,
                peaks,
                duration,
                sample_rate,
            },
            total,
            expected,
        ))
    }

    fn get_cache_path(path: &Path, target_width: usize) -> Result<PathBuf, String> {
        // Get file metadata for modification time
        let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
        let modified = metadata.modified().map_err(|e| e.to_string())?;
        let modified_ns = modified
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or(StdDuration::from_secs(0))
            .as_nanos();

        // Create hash of file path + modification time
        let path_str = path.to_string_lossy();
        let key = format!(
            "{}:{}:{}:{target_width}",
            path_str,
            modified_ns,
            metadata.len()
        );
        let hash = blake3::hash(key.as_bytes());
        let hash_hex = hash.to_hex();

        // Get the Peak File Manager waveform cache directory.
        let cache_dir = if let Some(home) =
            std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        {
            PathBuf::from(home)
                .join(".cache")
                .join(APP_DIR_NAME)
                .join("waveforms")
        } else {
            PathBuf::from(".cache").join(APP_DIR_NAME).join("waveforms")
        };

        // Create cache directory if it doesn't exist
        fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;

        Ok(cache_dir.join(format!("{}.bin", &hash_hex[..16])))
    }

    fn load_from_cache(cache_path: &Path) -> Option<Self> {
        let cached_data = fs::read(cache_path).ok()?;
        let waveform: Self = bincode::deserialize(&cached_data).ok()?;

        // Check version - if it doesn't match, reject the cached data
        if waveform.version != WAVEFORM_CACHE_VERSION {
            return None;
        }

        Some(waveform)
    }

    fn save_to_cache(&self, cache_path: &Path) -> Result<(), String> {
        let encoded = bincode::serialize(self).map_err(|e| e.to_string())?;
        fs::write(cache_path, encoded).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn generate_with_cache(
        path: &Path,
        target_width: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, String> {
        // Try to load from cache first
        let cache_path = Self::get_cache_path(path, target_width).ok();
        if let Some(cached) = cache_path.as_deref().and_then(Self::load_from_cache) {
            return Ok(cached);
        }

        // Cache miss - generate waveform
        let (mut waveform, samples, expected) =
            Self::decode_peaks(path, target_width, None, cancelled)?;
        // Containers without a trustworthy frame count need a counting pass to
        // preserve the exact time boundaries used for region seeking.
        if samples > 0 && expected != Some(samples) {
            let (second, observed, _) =
                Self::decode_peaks(path, target_width, Some(samples), cancelled)?;
            if observed != samples {
                return Err("Audio changed during waveform generation".into());
            }
            waveform = second;
        }

        // Save to cache (ignore errors)
        if let Some(cache_path) = cache_path {
            let _ = waveform.save_to_cache(&cache_path);
        }

        Ok(waveform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_peaks_match_exact_sample_ranges_across_packets() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("signal.wav");
        let samples = crate::core::audio::write_test_wave(&path);
        for width in [400, samples.len() + 1] {
            let (waveform, total, _) =
                WaveformData::decode_peaks(&path, width, None, &|| false).unwrap();
            assert_eq!(total as usize, samples.len());
            assert_eq!(
                waveform.duration,
                Some(StdDuration::from_secs_f64(5005.0 / 8000.0))
            );
            let expected: Vec<_> = (0..width)
                .filter_map(|i| {
                    let range =
                        &samples[i * samples.len() / width..(i + 1) * samples.len() / width];
                    Some((
                        *range.iter().min()? as f32 / 32768.0,
                        *range.iter().max()? as f32 / 32768.0,
                    ))
                })
                .collect();
            assert_eq!(waveform.peaks, expected);
        }
    }
}
