pub mod analyzer;
pub mod db;
pub mod metadata;
pub mod player;
pub mod tapped_source;
pub mod waveform;

pub use analyzer::{AnalyzerConfig, AnalyzerFrame, SpectrumAnalyzer};
pub use db::{AudioFileRecord, Database};
pub use metadata::{Metadata, MinimalMetadata};
pub use player::AudioPlayer;
pub use waveform::WaveformData;
pub(crate) mod worker;

#[cfg(test)]
pub(crate) fn write_test_wave(path: &std::path::Path) -> Vec<i16> {
    let samples: Vec<i16> = (0..10_010)
        .map(|i| ((i * 127) % 30_000 - 15_000) as i16)
        .collect();
    let data_len = (samples.len() * 2) as u32;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + data_len).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(8000u32.to_le_bytes());
    wav.extend(32000u32.to_le_bytes());
    wav.extend(4u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(data_len.to_le_bytes());
    for sample in &samples {
        wav.extend(sample.to_le_bytes());
    }
    std::fs::write(path, wav).unwrap();
    samples
}
