use crate::core::audio::{Metadata, WaveformData};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::SystemTime;

type FileStamp = (SystemTime, u64);

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let stat = std::fs::metadata(path).ok()?;
    Some((stat.modified().ok()?, stat.len()))
}

pub(super) struct SoundPreview {
    pub path: PathBuf,
    pub metadata: Option<Metadata>,
    pub waveform: Option<WaveformData>,
    pub error: Option<String>,
    stamp: Option<FileStamp>,
    requested_waveform: bool,
}

impl SoundPreview {
    fn failed(&self) -> bool {
        self.error.is_some() || (self.metadata.is_none() && self.waveform.is_none())
    }
}

struct Job {
    path: PathBuf,
    waveform: bool,
    cancelled: Arc<AtomicBool>,
    result: mpsc::Receiver<Arc<SoundPreview>>,
}

impl Job {
    fn start(path: &Path, waveform: bool) -> Self {
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let job = Self {
            path: path.to_owned(),
            waveform,
            cancelled: cancelled.clone(),
            result,
        };
        let path = path.to_owned();
        std::thread::spawn(move || {
            let stamp = file_stamp(&path);
            let metadata = Metadata::from_file(&path).ok();
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let result = waveform
                .then(|| {
                    WaveformData::generate_with_cache(&path, 400, &|| {
                        cancelled.load(Ordering::Relaxed)
                    })
                })
                .transpose();
            let (peaks, error) = match result {
                Ok(peaks) => (peaks, None),
                Err(err) => (None, Some(err)),
            };
            let _ = sender.send(Arc::new(SoundPreview {
                path,
                stamp,
                metadata,
                waveform: peaks,
                error,
                requested_waveform: waveform,
            }));
        });
        job
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

// Each lane runs one decoder. The waveform lane uses idle time for neighbors.
// A neighbor becoming the target can reuse either the result or the running job.
#[derive(Default)]
pub(super) struct PreviewLoader {
    pub target: Option<PathBuf>,
    waveform: bool,
    pub pending: bool,
    stamp: Option<FileStamp>,
    running: Option<Job>,
    recent: VecDeque<Arc<SoundPreview>>,
}

impl PreviewLoader {
    pub fn request(&mut self, target: Option<PathBuf>, waveform: bool) {
        if self.target == target
            && self.waveform == waveform
            && (self.pending
                || target.is_none()
                || (self.stamp.is_some() && target.as_deref().and_then(file_stamp) == self.stamp))
        {
            return;
        }
        self.pending = target.is_some();
        self.target = target;
        self.waveform = waveform;
        self.stamp = None;
        if let Some(job) = &self.running {
            if Some(&job.path) != self.target.as_ref() || job.waveform != waveform {
                job.cancelled.store(true, Ordering::Relaxed);
            }
        }
    }

    fn cached(&self, path: &Path, waveform: bool) -> Option<usize> {
        self.recent
            .iter()
            .position(|p| p.path == path && p.requested_waveform == waveform)
    }

    pub fn poll<'a>(
        &mut self,
        neighbors: impl IntoIterator<Item = &'a Path>,
    ) -> Option<Arc<SoundPreview>> {
        if let Some(job) = &self.running {
            let finished = match job.result.try_recv() {
                Ok(preview) => Some(preview),
                Err(mpsc::TryRecvError::Disconnected) => Some(Arc::new(SoundPreview {
                    path: job.path.clone(),
                    metadata: None,
                    waveform: None,
                    error: Some("Preview worker stopped".into()),
                    stamp: None,
                    requested_waveform: job.waveform,
                })),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(preview) = finished {
                let cancelled = job.cancelled.load(Ordering::Relaxed);
                self.running = None;
                if !cancelled {
                    // Remember failed look-ahead attempts so idle polling won't retry them.
                    // Surface foreground failures once and allow an explicit selection to retry.
                    if preview.failed()
                        && self.pending
                        && self.target.as_ref() == Some(&preview.path)
                    {
                        self.pending = false;
                        self.stamp = None;
                        return Some(preview);
                    }
                    self.recent.push_front(preview);
                    self.recent.truncate(6);
                }
            }
        }
        let target = self.target.as_deref();
        if let Some(path) = target.filter(|_| self.pending) {
            if let Some(i) = self.cached(path, self.waveform) {
                let preview = self.recent.remove(i).unwrap();
                if !preview.failed() && preview.stamp == file_stamp(path) {
                    self.pending = false;
                    self.stamp = preview.stamp;
                    self.recent.push_front(preview.clone());
                    return Some(preview);
                }
            }
        }
        let next = if self.pending {
            target.map(|path| (path, self.waveform))
        } else {
            neighbors
                .into_iter()
                .find(|path| Some(*path) != target && self.cached(path, true).is_none())
                .map(|path| (path, true))
        };
        if let Some(job) = &self.running {
            if next != Some((job.path.as_path(), job.waveform)) {
                job.cancelled.store(true, Ordering::Relaxed);
            }
        } else if let Some((path, waveform)) = next {
            self.running = Some(Job::start(path, waveform));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_job_cannot_publish_after_revisiting_its_path() {
        let mut loader = PreviewLoader::default();
        let path = PathBuf::from("a.wav");
        loader.request(Some(path.clone()), true);
        let (tx, rx) = mpsc::channel();
        loader.running = Some(Job {
            path: path.clone(),
            waveform: true,
            cancelled: Arc::new(AtomicBool::new(false)),
            result: rx,
        });
        loader.request(Some("b.wav".into()), true);
        loader.request(Some(path.clone()), true);
        tx.send(Arc::new(SoundPreview {
            path,
            metadata: None,
            waveform: None,
            error: None,
            stamp: None,
            requested_waveform: true,
        }))
        .unwrap();
        assert!(loader.poll([]).is_none());
        assert!(loader.pending && loader.recent.is_empty());
    }

    #[test]
    fn selecting_an_in_flight_neighbor_keeps_the_job() {
        let mut loader = PreviewLoader::default();
        let path = Path::new("neighbor.wav");
        assert!(loader.poll([path]).is_none());
        loader.request(Some(path.to_owned()), true);
        assert!(!loader
            .running
            .as_ref()
            .unwrap()
            .cancelled
            .load(Ordering::Relaxed));
    }

    #[test]
    fn failed_neighbor_is_quiet_until_selected_then_retried() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.wav");
        std::fs::write(&path, b"invalid audio").unwrap();
        let mut loader = PreviewLoader::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while loader.recent.is_empty() {
            assert!(std::time::Instant::now() < deadline);
            assert!(loader.poll([path.as_path()]).is_none());
            std::thread::yield_now();
        }
        assert!(loader.running.is_none());
        loader.request(Some(path.clone()), true);
        assert!(loader.poll([]).is_none());
        assert!(loader.running.is_some());
        loop {
            assert!(std::time::Instant::now() < deadline);
            if let Some(result) = loader.poll([]) {
                assert!(result.failed());
                break;
            }
            std::thread::yield_now();
        }
        loader.request(Some(path), true);
        assert!(loader.pending);
    }

    impl PreviewLoader {
        pub(in crate::app::audio) fn has_warm_waveform(&self, path: &Path) -> bool {
            self.cached(path, true).is_some()
        }
    }
}
