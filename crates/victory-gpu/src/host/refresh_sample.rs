//! Sample the submitting thread's wait for a parallel refresh in release builds.
//! The lane that finishes the final item determines when that group can
//! finish. Its times are elapsed wall times and can include preemption.
//! Pre-filtering and write-watch setup before dispatch belong to the outer
//! submit timers. No shadow or title-memory references enter a sample.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// At most one small and one large group per second. The split matches the
/// production threshold for checking clean buffers inside the worker group.
/// Vary the position in the sequence to avoid a fixed phase in the frame.
fn selected(items: usize) -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static GROUP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    static NEXT_MS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    if !*ENABLED.get_or_init(|| crate::switch::on("VICTORY_REFRESH_SAMPLE")) {
        return false;
    }
    let bin = usize::from(items > 256);
    admit(items, &GROUP[bin], &NEXT_MS[bin], super::coarse_ms)
}

fn admit(
    items: usize,
    group: &AtomicU64,
    next_ms: &AtomicU64,
    clock: impl FnOnce() -> u64,
) -> bool {
    // Bound per-sample clock reads, including when an unusual scene produces
    // a batch much larger than the observed heap refreshes.
    if !(4..=16_384).contains(&items) {
        return false;
    }
    let sequence = group.fetch_add(1, Ordering::Relaxed);
    if sequence.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 59 != 0 {
        return false;
    }
    let now = clock();
    next_ms
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            (now >= next).then_some(now + 1000)
        })
        .is_ok()
}

pub(super) enum Event {
    Guard,
    Update(usize, Duration),
    Texture,
}

#[derive(Default, Debug)]
pub(super) struct Lane {
    // Guard checks, updates that copied no bytes, updates that copied bytes,
    // and textures. Each operation belongs to exactly one bucket.
    counts: [usize; 4],
    times: [Duration; 4],
    bytes: usize,
    update_watch: Duration,
    writes: crate::watch::WritesSample,
}

#[inline]
pub(super) fn measure<T>(
    lane: Option<&mut Lane>,
    work: impl FnOnce(Option<&mut crate::watch::WritesSample>) -> T,
    event: impl FnOnce(&T) -> Event,
) -> T {
    let Some(lane) = lane else { return work(None) };
    let start = Instant::now();
    let result = work(Some(&mut lane.writes));
    let elapsed = start.elapsed();
    let index = match event(&result) {
        Event::Guard => 0,
        Event::Update(bytes, watch) => {
            lane.update_watch += watch;
            lane.bytes += bytes;
            if bytes == 0 { 1 } else { 2 }
        }
        Event::Texture => 3,
    };
    lane.times[index] += elapsed;
    lane.counts[index] += 1;
    result
}

#[derive(Debug)]
struct Finished {
    start: Duration,
    end: Duration,
    items: usize,
    on_submitter: bool,
    work: Lane,
}

#[derive(Default)]
struct Summary {
    workers: usize,
    items: usize,
    first: Option<Duration>,
    last: Option<Finished>,
}

impl Summary {
    fn record(&mut self, finished: Finished) {
        // A helper can find an empty counter after another lane has already
        // finished the entire group. Its wake-up belongs to the return tail.
        if finished.items == 0 {
            return;
        }
        self.workers += 1;
        self.items += finished.items;
        self.first = Some(self.first.map_or(finished.start, |t| t.min(finished.start)));
        if self
            .last
            .as_ref()
            .is_none_or(|last| finished.end > last.end)
        {
            self.last = Some(finished);
        }
    }
}

fn profile(
    n: usize,
    work: impl Fn(usize, Option<&mut Lane>) + Send + Sync + 'static,
) -> (Duration, Summary) {
    let summary = Arc::new(Mutex::new(Summary::default()));
    let collected = summary.clone();
    let submitter = std::thread::current().id();
    let begin = Instant::now();
    crate::shadow::wide_lanes(n, move |indices| {
        let mut lane = Lane::default();
        let mut items = 0;
        let start = begin.elapsed();
        let mut end = start;
        for i in indices {
            work(i, Some(&mut lane));
            items += 1;
            end = begin.elapsed();
        }
        collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(Finished {
                start,
                end,
                items,
                on_submitter: std::thread::current().id() == submitter,
                work: lane,
            });
    });
    let elapsed = begin.elapsed();
    let summary = std::mem::take(&mut *summary.lock().unwrap_or_else(|e| e.into_inner()));
    (elapsed, summary)
}

pub(super) fn run(
    source: &'static str,
    buffers: usize,
    textures: usize,
    work: impl Fn(usize, Option<&mut Lane>) + Send + Sync + 'static,
) {
    let n = buffers + textures;
    if !selected(n) {
        crate::shadow::wide_each(n, move |i| work(i, None));
        return;
    }
    let (wall, summary) = profile(n, work);
    if let (Some(first), Some(last)) = (summary.first, summary.last) {
        let micros = last.work.times.map(|time| time.as_micros() as u64);
        tracing::info!(
            source,
            buffers,
            textures,
            active_lanes = summary.workers,
            completed = summary.items,
            wall_us = wall.as_micros() as u64,
            first_start_us = first.as_micros() as u64,
            last_lane_start_us = last.start.as_micros() as u64,
            last_lane_items = last.items,
            last_lane_submitter = last.on_submitter,
            last_lane_clean_check_us = micros[0],
            last_lane_zero_update_us = micros[1],
            last_lane_copy_update_us = micros[2],
            last_lane_texture_us = micros[3],
            last_lane_clean_checks = last.work.counts[0],
            last_lane_zero_updates = last.work.counts[1],
            last_lane_copy_updates = last.work.counts[2],
            last_lane_textures = last.work.counts[3],
            last_lane_bytes = last.work.bytes,
            last_lane_watch_within_updates_us = last.work.update_watch.as_micros() as u64,
            last_lane_watch_paths_and_stages = %last.work.writes,
            return_tail_us = (wall - last.end).as_micros() as u64,
            "parallel refresh sample"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_item_selects_lane_even_when_reports_arrive_out_of_order() {
        let lane = |start, end, items| Finished {
            start: Duration::from_micros(start),
            end: Duration::from_micros(end),
            items,
            on_submitter: false,
            work: Lane::default(),
        };
        let mut stats = Summary::default();
        stats.record(lane(15, 60, 1));
        stats.record(lane(2, 45, 3));
        stats.record(lane(90, 90, 0));
        assert_eq!((stats.workers, stats.items), (2, 4));
        assert_eq!(stats.first, Some(Duration::from_micros(2)));
        assert_eq!(stats.last.unwrap().end, Duration::from_micros(60));
    }

    #[test]
    fn guarded_work_and_its_results_are_identical_with_and_without_sampling() {
        use std::sync::atomic::AtomicUsize;
        for sample in [false, true] {
            const N: usize = 997;
            let seen = Arc::new(std::array::from_fn::<_, N, _>(|_| AtomicUsize::new(0)));
            let seen_by_workers = seen.clone();
            let work = move |i: usize, mut lane: Option<&mut Lane>| {
                let slot = &seen_by_workers[i];
                let empty = measure(
                    lane.as_deref_mut(),
                    |_| {
                        slot.fetch_add(1, Ordering::Relaxed);
                        i.is_multiple_of(4)
                    },
                    |_| Event::Guard,
                );
                if !empty {
                    let result = measure(
                        lane,
                        |observer| {
                            assert_eq!(observer.is_some(), sample);
                            slot.fetch_add(10, Ordering::Relaxed);
                            i % 2
                        },
                        |n| Event::Update(*n, Duration::from_nanos(1)),
                    );
                    assert_eq!(result, i % 2);
                }
            };
            if sample {
                let (wall, summary) = profile(N, work);
                assert_eq!(summary.items, N);
                let last = summary.last.unwrap();
                assert!(last.end <= wall);
                assert_eq!(last.items, last.work.counts[0]);
                assert_eq!(last.work.bytes, last.work.counts[2]);
                assert_eq!(
                    last.work.update_watch.as_nanos() as usize,
                    last.work.counts[1] + last.work.counts[2]
                );
            } else {
                crate::shadow::wide_each(N, move |i| work(i, None));
            }
            for (i, calls) in seen.iter().enumerate() {
                assert_eq!(
                    calls.load(Ordering::Relaxed),
                    if i.is_multiple_of(4) { 1 } else { 11 }
                );
            }
        }
    }

    #[test]
    fn sampling_is_bounded_by_size_and_time() {
        let sequence = AtomicU64::new(0);
        let next = AtomicU64::new(0);
        assert!(!admit(3, &sequence, &next, || 1000));
        assert!(!admit(16_385, &sequence, &next, || 1000));
        assert!(admit(32, &sequence, &next, || 1000));
        assert!(!(0..100).any(|_| admit(32, &sequence, &next, || 1999)));
        assert!((0..100).any(|_| admit(32, &sequence, &next, || 2000)));
    }
}
