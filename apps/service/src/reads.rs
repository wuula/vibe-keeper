//! Instance-owned, bounded read coalescing. Dropping a caller never replays or cancels a mutation.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, watch};
use vibe_protocol::{ApiError, ErrorCode};

type Outcome<T> = Result<T, ApiError>;
type Flight<T> = watch::Receiver<Option<Outcome<T>>>;

/// Shares a complete asynchronous read, including its ordered projection, without caching it.
/// The owned worker survives a disconnected caller; a later poll starts fresh after completion.
pub(super) struct ReadFlight<T> {
    flight: Arc<Mutex<Option<Flight<T>>>>,
}

impl<T: Clone + Send + Sync + 'static> ReadFlight<T> {
    pub fn new() -> Self {
        Self {
            flight: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn read(
        &self,
        work: impl std::future::Future<Output = Outcome<T>> + Send + 'static,
    ) -> Outcome<T> {
        let mut receiver = {
            let mut flight = self.flight.lock().map_err(|_| unavailable())?;
            if let Some(receiver) = flight.as_ref() {
                receiver.clone()
            } else {
                let (sender, receiver) = watch::channel(None);
                *flight = Some(receiver.clone());
                let shared = Arc::clone(&self.flight);
                tokio::spawn(async move {
                    let result = tokio::spawn(work)
                        .await
                        .unwrap_or_else(|_| Err(unavailable()));
                    if let Ok(mut flight) = shared.lock() {
                        *flight = None;
                    }
                    let _ = sender.send(Some(result));
                });
                receiver
            }
        };
        loop {
            if let Some(result) = receiver.borrow_and_update().clone() {
                return result;
            }
            receiver.changed().await.map_err(|_| unavailable())?;
        }
    }
}

struct Entry<T> {
    value: Option<(Instant, T)>,
    flight: Option<Flight<T>>,
    touched: Instant,
}
struct State<T> {
    entries: HashMap<String, Entry<T>>,
    started: u64,
    hits: u64,
    merged: u64,
    epoch: u64,
}

pub(super) struct ReadPool<T> {
    state: Arc<Mutex<State<T>>>,
    ttl: Duration,
    permits: Arc<Semaphore>,
    run_timeout: Option<Duration>,
}

impl<T: Clone + Send + Sync + 'static> ReadPool<T> {
    pub fn new(ttl: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                entries: HashMap::new(),
                started: 0,
                hits: 0,
                merged: 0,
                epoch: 0,
            })),
            ttl,
            permits: Arc::new(Semaphore::new(4)),
            run_timeout: None,
        }
    }

    /// Bounds each job from the moment it holds a permit, so time spent queued behind other
    /// sources never counts against it. A timed-out job still owns its key and permit until it
    /// returns: waiting readers get the timeout now, but the same work is never started twice.
    pub fn with_run_timeout(mut self, timeout: Duration) -> Self {
        self.run_timeout = Some(timeout);
        self
    }

    pub fn epoch(&self) -> u64 {
        self.state.lock().map_or(0, |state| state.epoch)
    }

    pub fn invalidate(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.epoch = state.epoch.wrapping_add(1);
            // Retain in-flight ownership; a new request must never start a second job for that key.
            for entry in state.entries.values_mut() {
                entry.value = None;
            }
        }
    }

    pub async fn read(
        &self,
        key: String,
        work: impl FnOnce() -> Outcome<T> + Send + 'static,
    ) -> Outcome<T> {
        let mut receiver = {
            let mut state = self.state.lock().map_err(|_| unavailable())?;
            if let Some(entry) = state.entries.get(&key)
                && let Some((at, value)) = &entry.value
                && at.elapsed() < self.ttl
            {
                let value = value.clone();
                state.hits += 1;
                return Ok(value);
            }
            if let Some(receiver) = state
                .entries
                .get(&key)
                .and_then(|entry| entry.flight.clone())
            {
                state.merged += 1;
                receiver
            } else {
                if state.entries.len() >= 128 && !state.entries.contains_key(&key) {
                    let oldest = state
                        .entries
                        .iter()
                        .filter(|(_, entry)| entry.flight.is_none())
                        .min_by_key(|(_, entry)| entry.touched)
                        .map(|(key, _)| key.clone());
                    if let Some(oldest) = oldest {
                        state.entries.remove(&oldest);
                    } else {
                        return Err(unavailable());
                    }
                }
                let (sender, receiver) = watch::channel(None);
                state.entries.insert(
                    key.clone(),
                    Entry {
                        value: None,
                        flight: Some(receiver.clone()),
                        touched: Instant::now(),
                    },
                );
                state.started += 1;
                let shared = Arc::clone(&self.state);
                let epoch = state.epoch;
                let permits = Arc::clone(&self.permits);
                let cache_result = !self.ttl.is_zero();
                let run_timeout = self.run_timeout;
                tokio::spawn(async move {
                    let started = Instant::now();
                    let _permit = permits
                        .acquire_owned()
                        .await
                        .expect("private semaphore remains open");
                    let mut job = tokio::task::spawn_blocking(work);
                    let joined = match run_timeout {
                        Some(limit) => tokio::time::timeout(limit, &mut job).await.ok(),
                        None => Some((&mut job).await),
                    };
                    let result = if let Some(joined) = joined {
                        joined.unwrap_or_else(|_| Err(unavailable()))
                    } else {
                        let _ = sender.send(Some(Err(timed_out())));
                        let _ = job.await;
                        Err(timed_out())
                    };
                    if let Ok(mut state) = shared.lock() {
                        let current = epoch == state.epoch;
                        if let Some(entry) = state.entries.get_mut(&key) {
                            entry.flight = None;
                            entry.touched = Instant::now();
                            if cache_result && current {
                                entry.value = result
                                    .as_ref()
                                    .ok()
                                    .map(|value| (Instant::now(), value.clone()));
                            }
                        }
                        if std::env::var_os("VIBE_READ_TIMINGS").is_some() {
                            eprintln!(
                                "event=conversation_read elapsed_ms={} started={} cache_hits={} merged={}",
                                started.elapsed().as_millis(),
                                state.started,
                                state.hits,
                                state.merged
                            );
                        }
                    }
                    let _ = sender.send(Some(result));
                });
                receiver
            }
        };
        loop {
            if let Some(result) = receiver.borrow_and_update().clone() {
                return result;
            }
            receiver.changed().await.map_err(|_| unavailable())?;
        }
    }
}

fn timed_out() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "conversation source discovery timed out",
        true,
    )
}

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "conversation reader is unavailable",
        true,
    )
}

pub(super) fn phase(tool: &str, name: &str, started: Instant) {
    if std::env::var_os("VIBE_READ_TIMINGS").is_some() {
        eprintln!(
            "event=conversation_phase tool={tool} phase={name} elapsed_ms={}",
            started.elapsed().as_millis()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn complete_reads_share_discovery_and_projection_without_caching() {
        let pool = ReadFlight::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let reads = (0..8).map(|_| {
            let calls = Arc::clone(&calls);
            pool.read(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
                Ok(42)
            })
        });
        assert_eq!(futures_util::future::join_all(reads).await, vec![Ok(42); 8]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(pool.read(async { Ok(43) }).await, Ok(43));
    }

    #[tokio::test]
    async fn complete_read_survives_cancellation_and_error_does_not_block_recovery() {
        let pool = Arc::new(ReadFlight::new());
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = tokio::sync::oneshot::channel();
        let first_pool = Arc::clone(&pool);
        let first = tokio::spawn(async move {
            first_pool
                .read(async move {
                    let _ = started.send(());
                    gate.await.expect("release");
                    Err::<u32, _>(unavailable())
                })
                .await
        });
        ready.await.expect("started");
        first.abort();
        let second = pool.read(async { panic!("must join the existing read") });
        tokio::pin!(second);
        tokio::select! {
            biased;
            _ = &mut second => panic!("read must remain in flight"),
            () = async {} => {}
        }
        release.send(()).expect("release");
        assert_eq!(second.await, Err(unavailable()));
        assert_eq!(pool.read(async { Ok(7) }).await, Ok(7));
        assert!(
            pool.read(async { panic!("injected worker panic") })
                .await
                .is_err()
        );
        assert_eq!(pool.read(async { Ok(8) }).await, Ok(8));
    }

    #[tokio::test]
    async fn concurrent_reads_share_work_and_text_is_not_cached() {
        let pool = Arc::new(ReadPool::new(Duration::ZERO));
        let calls = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        let (release, gate) = std::sync::mpsc::channel();
        let gate = Arc::new(Mutex::new(gate));
        let started = Instant::now();
        for _ in 0..8 {
            let pool = Arc::clone(&pool);
            let calls = Arc::clone(&calls);
            let gate = Arc::clone(&gate);
            tasks.push(tokio::spawn(async move {
                pool.read("session".into(), move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    gate.lock()
                        .expect("gate")
                        .recv_timeout(Duration::from_secs(2))
                        .expect("release");
                    Ok(42)
                })
                .await
            }));
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if pool.state.lock().expect("state").merged == 7 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("all readers joined");
        release.send(()).expect("release");
        for task in tasks {
            assert_eq!(task.await.expect("task").expect("read"), 42);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        eprintln!(
            "isolated read benchmark: requests=8 underlying_calls=1 unmerged_expected_calls=8 elapsed_us={}",
            started.elapsed().as_micros()
        );
        assert_eq!(
            pool.read("session".into(), || Ok(43))
                .await
                .expect("new read"),
            43
        );
    }

    #[tokio::test]
    async fn run_timeout_excludes_queue_time_and_never_restarts_a_running_job() {
        let pool =
            Arc::new(ReadPool::new(Duration::ZERO).with_run_timeout(Duration::from_millis(400)));
        // Four slow sources hold every permit well past the run timeout of a queued source.
        let slow: Vec<_> = (0..4)
            .map(|index| {
                let pool = Arc::clone(&pool);
                tokio::spawn(async move {
                    pool.read(format!("slow-{index}"), || {
                        std::thread::sleep(Duration::from_millis(300));
                        Ok(0)
                    })
                    .await
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let queued_pool = Arc::clone(&pool);
        let queued_at = Instant::now();
        let queued = tokio::spawn(async move {
            queued_pool
                .read("queued".into(), || {
                    std::thread::sleep(Duration::from_millis(250));
                    Ok(1)
                })
                .await
        });
        assert_eq!(
            queued.await.expect("task"),
            Ok(1),
            "queue wait must not count as run time"
        );
        assert!(queued_at.elapsed() > Duration::from_millis(400));
        for task in slow {
            assert_eq!(task.await.expect("task"), Ok(0));
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let stuck_calls = Arc::clone(&calls);
        let started = Instant::now();
        let stuck = pool.read("stuck".into(), move || {
            stuck_calls.fetch_add(1, Ordering::SeqCst);
            let _ = gate.recv_timeout(Duration::from_secs(5));
            Ok(2)
        });
        assert_eq!(stuck.await, Err(timed_out()));
        assert!(started.elapsed() < Duration::from_secs(2));
        // The blocking job is still running: a new reader joins it instead of starting another.
        assert_eq!(
            pool.read("stuck".into(), || panic!("must not start a second job"))
                .await,
            Err(timed_out())
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        release.send(()).expect("release");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if pool
                    .state
                    .lock()
                    .expect("state")
                    .entries
                    .get("stuck")
                    .is_some_and(|entry| entry.flight.is_none())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stuck job finished");
        assert_eq!(pool.read("stuck".into(), || Ok(3)).await, Ok(3));
    }

    #[tokio::test]
    async fn summary_cache_is_instance_scoped_and_invalidatable() {
        let pool = ReadPool::new(Duration::from_millis(750));
        assert_eq!(pool.read("home".into(), || Ok(1)).await.expect("first"), 1);
        assert_eq!(pool.read("home".into(), || Ok(2)).await.expect("cached"), 1);
        pool.invalidate();
        assert_eq!(
            pool.read("home".into(), || Ok(3))
                .await
                .expect("invalidated"),
            3
        );
        let other = ReadPool::new(Duration::from_millis(750));
        assert_eq!(other.read("home".into(), || Ok(4)).await.expect("other"), 4);
        let _ = pool.read("error".into(), || Err(unavailable())).await;
        assert_eq!(
            pool.read("error".into(), || Ok(5))
                .await
                .expect("retry read"),
            5
        );
    }
    #[tokio::test]
    async fn cancelled_caller_retains_work_and_invalidation_prevents_late_cache() {
        let pool = Arc::new(ReadPool::new(Duration::from_millis(750)));
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let first_pool = Arc::clone(&pool);
        let first = tokio::spawn(async move {
            first_pool
                .read("home".into(), move || {
                    let _ = started.send(());
                    gate.recv_timeout(Duration::from_secs(2)).expect("release");
                    Ok(1)
                })
                .await
        });
        ready.await.expect("started");
        first.abort();
        pool.invalidate();
        let next_pool = Arc::clone(&pool);
        let next = tokio::spawn(async move {
            next_pool
                .read("home".into(), || panic!("must coalesce"))
                .await
        });
        tokio::task::yield_now().await;
        release.send(()).expect("release");
        assert_eq!(next.await.expect("task").expect("read"), 1);
        assert_eq!(pool.read("home".into(), || Ok(2)).await.expect("fresh"), 2);
    }

    #[tokio::test]
    async fn expired_and_distinct_keys_do_not_share_results() {
        let pool = ReadPool::new(Duration::from_millis(1));
        assert_eq!(
            pool.read("codex-home".into(), || Ok(1))
                .await
                .expect("first"),
            1
        );
        assert_eq!(
            pool.read("claude-home".into(), || Ok(2))
                .await
                .expect("distinct"),
            2
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(
            pool.read("codex-home".into(), || Ok(3))
                .await
                .expect("expired"),
            3
        );
        for index in 0..140 {
            pool.read(index.to_string(), || Ok(4))
                .await
                .expect("bounded");
        }
        assert_eq!(pool.state.lock().expect("state").entries.len(), 128);
    }
}
