//! Per-session seekable VOD scheduling over a bounded IO thread pool.
//!
//! Demuxers are synchronous readers, so reading must happen on blocking
//! threads. Instead of one `spawn_blocking` thread per playback session
//! (hundreds of parked threads — and the shared blocking pool's 512-thread
//! cap — under many concurrent viewers), sessions submit batched read jobs
//! to a small fixed pool. Each worker caches demuxers per source (bounded),
//! so sequential batches from one session usually continue without a seek,
//! and the pacing/output loop stays a cheap async task per session.
use rtflow_core::error::{Error, Operation, Result};
use rtflow_media::{DemuxedSample, demux::Demuxer};
use rtflow_runtime::{TaskHandle, TaskSpec, TaskSupervisor};
use rtflow_storage::VodSource;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::sync::{Notify, oneshot};

const MAX_CACHE_ENTRIES_PER_WORKER: usize = 32;
const BATCH_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct VodPlayback {
    task: TaskHandle,
    position_us: Arc<AtomicU64>,
}

impl VodPlayback {
    pub(super) fn stop(self) -> Duration {
        self.task.cancel();
        Duration::from_micros(self.position_us.load(Ordering::Acquire))
    }
}
struct BatchJob {
    source: Arc<dyn VodSource>,
    seek_to: Option<Duration>,
    expected_next: Option<Duration>,
    max_samples: usize,
    reply: oneshot::Sender<Result<(Vec<DemuxedSample>, Option<Duration>)>>,
}
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

struct Pool {
    senders: Vec<mpsc::Sender<BatchJob>>,
}

static DISCONNECTED: OnceLock<mpsc::Sender<BatchJob>> = OnceLock::new();

impl Pool {
    /// Route by playback token so a session batches stay on one worker
    /// (its demuxer cache then serves sequential reads without reseeks).
    fn sender_for(&self, token: u64) -> &mpsc::Sender<BatchJob> {
        let index = (token as usize)
            .checked_rem(self.senders.len())
            .unwrap_or(0);
        self.senders
            .get(index)
            .or_else(|| self.senders.first())
            .unwrap_or_else(|| DISCONNECTED.get_or_init(|| mpsc::channel::<BatchJob>().0))
    }
}

static POOL: OnceLock<Pool> = OnceLock::new();

fn pool() -> &'static Pool {
    POOL.get_or_init(|| {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().min(8))
            .unwrap_or(4)
            .max(1);
        let mut senders = Vec::new();
        for _ in 0..workers {
            let (sender, receiver) = mpsc::channel::<BatchJob>();
            std::thread::spawn(move || worker_loop(receiver));
            senders.push(sender);
        }
        Pool { senders }
    })
}

struct CacheEntry {
    // Held so the source allocation (our cache key) outlives the entry and
    // its address can never be recycled for a different source.
    source: Arc<dyn VodSource>,
    demuxer: Box<dyn Demuxer>,
    peeked: Option<DemuxedSample>,
}
fn worker_loop(receiver: mpsc::Receiver<BatchJob>) {
    let mut cache: HashMap<usize, CacheEntry> = HashMap::new();
    let mut order: VecDeque<usize> = VecDeque::new();
    loop {
        let Ok(job) = receiver.recv() else { return };
        let BatchJob {
            source,
            seek_to,
            expected_next,
            max_samples,
            reply,
        } = job;
        let key = Arc::as_ptr(&source) as *const () as usize;
        let result = run_job(
            &mut cache,
            &mut order,
            key,
            source,
            seek_to,
            expected_next,
            max_samples,
        );
        if result.is_err() {
            cache.remove(&key);
            order.retain(|k| *k != key);
        }
        let _ = reply.send(result);
    }
}

fn run_job(
    cache: &mut HashMap<usize, CacheEntry>,
    order: &mut VecDeque<usize>,
    key: usize,
    source: Arc<dyn VodSource>,
    seek_to: Option<Duration>,
    expected_next: Option<Duration>,
    max_samples: usize,
) -> Result<(Vec<DemuxedSample>, Option<Duration>)> {
    if cache
        .get(&key)
        .is_none_or(|entry| !Arc::ptr_eq(&entry.source, &source))
    {
        if cache.len() >= MAX_CACHE_ENTRIES_PER_WORKER
            && let Some(evicted) = order.pop_front()
        {
            cache.remove(&evicted);
        }
        cache.remove(&key);
        order.retain(|k| *k != key);
        cache.insert(
            key,
            CacheEntry {
                source: source.clone(),
                demuxer: source.open()?,
                peeked: None,
            },
        );
        order.push_back(key);
    }
    let entry = cache
        .get_mut(&key)
        .ok_or_else(|| Error::Media("VOD pool cache lost entry".to_owned()))?;
    if let Some(position) = seek_to {
        entry.demuxer.seek(position)?;
        entry.peeked = None;
    } else if let Some(expected) = expected_next {
        let mismatch = entry
            .peeked
            .as_ref()
            .is_none_or(|sample| sample.unit.pts != expected);
        if mismatch {
            entry.demuxer.seek(expected)?;
            entry.peeked = None;
        }
    }
    let mut batch = Vec::new();
    let mut bytes = 0usize;
    let mut hit_eof = false;
    while batch.len() < max_samples {
        let next = match entry.peeked.take() {
            Some(sample) => Some(sample),
            None => entry.demuxer.next_sample()?,
        };
        let Some(sample) = next else {
            hit_eof = true;
            break;
        };
        bytes = bytes.saturating_add(sample.unit.data.len());
        batch.push(sample);
        if bytes >= BATCH_BYTES {
            break;
        }
    }
    if !hit_eof && entry.peeked.is_none() {
        entry.peeked = entry.demuxer.next_sample()?;
    }
    let next_pts = entry.peeked.as_ref().map(|sample| sample.unit.pts);
    Ok((batch, next_pts))
}
pub(super) struct VodPlaybackParams<'a> {
    pub(super) supervisor: &'a TaskSupervisor,
    pub(super) source: Arc<dyn VodSource>,
    pub(super) output: Arc<rtflow_mount::FrameBus>,
    pub(super) start: Duration,
    pub(super) end: Option<Duration>,
    pub(super) prefetch: usize,
    pub(super) speed: f64,
    pub(super) done: Arc<Notify>,
}

pub(super) fn spawn_vod_playback(params: VodPlaybackParams<'_>) -> Result<VodPlayback> {
    let VodPlaybackParams {
        supervisor,
        source,
        output,
        start,
        end,
        prefetch,
        speed,
        done,
    } = params;
    if prefetch == 0 {
        return Err(Error::Limit("VOD prefetch"));
    }
    let max_samples = prefetch.clamp(1, 128);
    let speed = if speed.is_finite() && speed > 0.0 {
        speed
    } else {
        1.0
    };
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let position_us = Arc::new(AtomicU64::new(duration_us(start)));
    let task_position = position_us.clone();
    let task = supervisor.spawn(
        TaskSpec::new("vod-playback", Operation::ReadMedia),
        async move {
            let wall_origin = tokio::time::Instant::now();
            let mut seek_to = Some(start);
            let mut expected_next: Option<Duration> = None;
            let mut finished = false;
            while !finished {
                let (reply_tx, reply_rx) = oneshot::channel();
                pool()
                    .sender_for(token)
                    .send(BatchJob {
                        source: source.clone(),
                        seek_to: seek_to.take(),
                        expected_next,
                        max_samples,
                        reply: reply_tx,
                    })
                    .map_err(|_| Error::Media("VOD IO pool closed".to_owned()))?;
                let (batch, next_pts) = reply_rx
                    .await
                    .map_err(|_| Error::Media("VOD IO job dropped".to_owned()))??;
                if batch.is_empty() {
                    break;
                }
                for sample in batch {
                    let position = sample.unit.pts;
                    if end.is_some_and(|end| position > end) {
                        finished = true;
                        break;
                    }
                    let scaled_offset = Duration::from_secs_f64(
                        position.saturating_sub(start).as_secs_f64() / speed,
                    );
                    let deadline = wall_origin
                        .checked_add(scaled_offset)
                        .ok_or(Error::Limit("VOD playback deadline"))?;
                    tokio::time::sleep_until(deadline).await;
                    task_position.store(duration_us(position).saturating_add(1), Ordering::Release);
                    if output.send(Arc::new(sample.unit)).is_err() {
                        finished = true;
                        break;
                    }
                }
                expected_next = next_pts;
                if next_pts.is_none() {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            done.notify_waiters();
            Ok(())
        },
    );
    Ok(VodPlayback { task, position_us })
}

fn duration_us(value: Duration) -> u64 {
    u64::try_from(value.as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use rtflow_core::error::Result;
    use rtflow_media::{AccessUnit, Codec, MediaDescription};

    struct StubDemuxer {
        samples: Vec<DemuxedSample>,
        pos: usize,
        description: MediaDescription,
    }

    impl Demuxer for StubDemuxer {
        fn description(&self) -> &MediaDescription {
            &self.description
        }
        fn duration(&self) -> Option<Duration> {
            self.samples.last().map(|s| s.unit.pts)
        }
        fn next_sample(&mut self) -> Result<Option<DemuxedSample>> {
            let sample = self.samples.get(self.pos).cloned();
            if sample.is_some() {
                self.pos = self.pos.saturating_add(1);
            }
            Ok(sample)
        }
        fn seek(&mut self, position: Duration) -> Result<()> {
            self.pos = self
                .samples
                .iter()
                .position(|sample| sample.unit.pts >= position)
                .unwrap_or(self.samples.len());
            Ok(())
        }
    }

    struct StubSource {
        samples: Vec<DemuxedSample>,
        description: MediaDescription,
    }

    impl VodSource for StubSource {
        fn description(&self) -> &MediaDescription {
            &self.description
        }
        fn open(&self) -> Result<Box<dyn Demuxer>> {
            Ok(Box::new(StubDemuxer {
                samples: self.samples.clone(),
                pos: 0,
                description: self.description.clone(),
            }))
        }
    }

    fn stub_source() -> Arc<dyn VodSource> {
        let samples = (0..5u64)
            .map(|i| DemuxedSample {
                unit: AccessUnit::video(
                    0,
                    Codec::H264,
                    Duration::from_millis(i.saturating_mul(40)),
                    90_000,
                    i == 0,
                    Bytes::from_static(&[0x65, 1, 2, 3]),
                ),
                duration: Some(Duration::from_millis(40)),
            })
            .collect();
        Arc::new(StubSource {
            samples,
            description: MediaDescription::new("stub", Vec::new()),
        })
    }

    #[test]
    fn pool_batches_continue_and_reseek_after_interleave() {
        let source = stub_source();
        let key = Arc::as_ptr(&source) as *const () as usize;
        let mut cache: HashMap<usize, CacheEntry> = HashMap::new();
        let mut order: VecDeque<usize> = VecDeque::new();
        let mut run = |seek_to, expected_next, max_samples| {
            run_job(
                &mut cache,
                &mut order,
                key,
                source.clone(),
                seek_to,
                expected_next,
                max_samples,
            )
            .map(|(batch, next)| {
                let pts: Vec<u128> = batch.iter().map(|s| s.unit.pts.as_millis()).collect();
                (pts, next)
            })
        };
        let (first, next) = run(Some(Duration::ZERO), None, 3).unwrap();
        assert_eq!(first, vec![0, 40, 80]);
        assert_eq!(next, Some(Duration::from_millis(120)));
        // Another session interleaves on the same worker cache.
        let (other, _) = run(Some(Duration::from_millis(120)), None, 3).unwrap();
        assert_eq!(other, vec![120, 160]);
        // First session continues: expected_next mismatch forces a reseek.
        let (continued, next) = run(None, Some(Duration::from_millis(120)), 3).unwrap();
        assert_eq!(continued, vec![120, 160]);
        assert_eq!(next, None);
    }
}
