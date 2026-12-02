//! Optional wall-clock intervals for the emulator's own read calls. Read
//! threads submit numeric events only. Formatting and logging belong to one
//! worker; a full queue loses evidence rather than waiting for the log sink.
#[path = "read_timing_core.rs"]
mod core;

use core::{Event, Loss, Policy, Session};
pub(crate) use core::{Kind, Outcome};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

static RECORDER: OnceLock<Recorder> = OnceLock::new();
const POLL: Duration = Duration::from_millis(250);

struct LastError(u32);
impl LastError {
    fn save() -> Self {
        // SAFETY: a scalar on the current thread.
        Self(unsafe { windows_sys::Win32::Foundation::GetLastError() })
    }
}
impl Drop for LastError {
    fn drop(&mut self) {
        // SAFETY: restores the same thread's saved value.
        unsafe { windows_sys::Win32::Foundation::SetLastError(self.0) };
    }
}

#[derive(Default)]
struct Counts {
    active: AtomicBool,
    closed_at: OnceLock<Option<i64>>,
    inflight: AtomicU64,
    queue: AtomicU64,
    clock: AtomicU64,
    abandoned: AtomicU64,
}

impl Counts {
    fn loss(&self) -> Loss {
        // Includes accepted events still queued for the writer. Every failure
        // counts its loss before retiring the call, also across shutdown.
        let inflight = self.inflight.load(SeqCst);
        Loss {
            inflight,
            queue: self.queue.load(SeqCst),
            clock: self.clock.load(SeqCst),
            abandoned: self.abandoned.load(SeqCst),
        }
    }
}

struct Recorder {
    counts: Arc<Counts>,
    queue: SyncSender<Event>,
    deadline: i64,
}

impl Recorder {
    fn begin(&self, kind: Kind, requested: usize, tick: impl FnOnce() -> Option<i64>) -> Option<Started<'_>> {
        if !self.counts.active.load(SeqCst) {
            return None;
        }
        let _error = LastError::save();
        self.counts.inflight.fetch_add(1, SeqCst);
        if self.counts.active.load(SeqCst) {
            match tick() {
                Some(at) if at < self.deadline => {
                    return Some(Started {
                        recorder: self,
                        kind,
                        requested,
                        at,
                        finished: false,
                    });
                }
                Some(at) => {
                    self.counts.closed_at.get_or_init(|| Some(at));
                    self.counts.active.store(false, SeqCst);
                }
                None => {
                    self.counts.clock.fetch_add(1, SeqCst);
                }
            }
        }
        self.counts.inflight.fetch_sub(1, SeqCst);
        None
    }
}

pub(crate) struct Started<'a> {
    recorder: &'a Recorder,
    kind: Kind,
    requested: usize,
    at: i64,
    finished: bool,
}

pub(crate) fn begin(kind: Kind, requested: usize) -> Option<Started<'static>> {
    RECORDER
        .get()?
        .begin(kind, requested, victory_gpu::native_present_times::recording_tick)
}

impl Started<'_> {
    pub(crate) fn finish(self, completed: Option<usize>, outcome: Outcome) {
        self.finish_at(completed, outcome, victory_gpu::native_present_times::recording_tick);
    }

    fn finish_at(mut self, completed: Option<usize>, outcome: Outcome, tick: impl FnOnce() -> Option<i64>) {
        let _error = LastError::save();
        self.finished = true;
        let r = self.recorder;
        if let Some(end) = tick() {
            let event = Event {
                kind: self.kind,
                requested_bytes: self.requested as u64,
                completed_bytes: completed.map(|n| n as u64),
                begin_qpc: self.at,
                end_qpc: end,
                outcome,
            };
            if r.queue.try_send(event).is_ok() {
                return;
            } // Writer retires it.
            r.counts.queue.fetch_add(1, SeqCst);
        } else {
            r.counts.clock.fetch_add(1, SeqCst);
        }
        r.counts.inflight.fetch_sub(1, SeqCst);
    }
}

impl Drop for Started<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.recorder.counts.abandoned.fetch_add(1, SeqCst);
            self.recorder.counts.inflight.fetch_sub(1, SeqCst);
        }
    }
}

fn writer(
    mut session: Session,
    queue: Receiver<Event>,
    counts: &Counts,
    tick: impl Fn() -> Option<i64>,
    emit: &impl Fn(String),
) {
    let record = |session: &mut Session, event| {
        counts.inflight.fetch_sub(1, SeqCst);
        session.record(event, counts.loss()).into_iter().for_each(emit);
    };
    let mut reason = "run_end";
    while counts.active.load(SeqCst) && !session.stopped() {
        match queue.recv_timeout(POLL) {
            Ok(event) => record(&mut session, event),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if tick().is_some_and(|q| q >= session.deadline()) {
                    reason = "duration_bound";
                    break;
                }
            }
        }
    }
    counts.active.store(false, SeqCst);
    // Calls admitted before close can still be active. Drain delivered work,
    // and report the remainder as incomplete instead of blocking on the I/O.
    while !session.stopped() {
        match queue.try_recv() {
            Ok(event) => record(&mut session, event),
            Err(_) => break,
        }
    }
    if !session.stopped() {
        if let Some(now) = counts.closed_at.get().copied().unwrap_or_else(tick) {
            if now >= session.deadline() {
                reason = "duration_bound";
            }
            session.close(now, reason, counts.loss()).into_iter().for_each(emit);
        } else {
            counts.clock.fetch_add(1, SeqCst);
            session
                .close(0, "closing_clock_unavailable", counts.loss())
                .into_iter()
                .for_each(emit);
        }
    }
}

pub struct Recording(Receiver<()>);

/// Uses the active native-present QPC clock, with no GPU calls. A missing
/// clock or unavailable observer leaves the title's reads operational.
pub fn start() -> Option<Recording> {
    if std::env::var_os("VICTORY_OWN_READ_TIMING").is_some_and(|v| v == "1")
        && !tracing::enabled!(target: "victory_hle::own_read_timing", tracing::Level::INFO)
    {
        tracing::warn!("own-read timing requires victory_hle::own_read_timing=info in the log filter");
        return None;
    }
    start_with(|line| tracing::info!(target: "victory_hle::own_read_timing", "{line}"))
}

pub(super) fn start_with(emit: impl Fn(String) + Send + 'static) -> Option<Recording> {
    let _error = LastError::save();
    if std::env::var_os("VICTORY_OWN_READ_TIMING").is_none_or(|v| v != "1") {
        return None;
    }
    let times = victory_gpu::native_present_times::recording_frequency()
        .zip(victory_gpu::native_present_times::recording_tick());
    let Some((session, header)) = times.and_then(|(freq, start)| Session::new(freq, start, Policy::default())) else {
        tracing::warn!("own-read timing requires an active native-present clock");
        return None;
    };
    let (send, recv) = mpsc::sync_channel(4096);
    let (done, ack) = mpsc::sync_channel(1);
    let counts = Arc::new(Counts::default());
    let recorder = Recorder {
        deadline: session.deadline(),
        counts: counts.clone(),
        queue: send,
    };
    counts.active.store(true, SeqCst);
    if RECORDER.set(recorder).is_err() {
        return None;
    }
    let other = counts.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("victory-own-read-timing".into())
        .spawn(move || {
            emit(header);
            writer(
                session,
                recv,
                &other,
                victory_gpu::native_present_times::recording_tick,
                &emit,
            );
            let _ = done.send(());
        })
    {
        counts.active.store(false, SeqCst);
        tracing::warn!(%error, "could not start own-read timing");
        return None;
    }
    Some(Recording(ack))
}

impl Drop for Recording {
    fn drop(&mut self) {
        let _error = LastError::save();
        if let Some(r) = RECORDER.get() {
            r.counts
                .closed_at
                .get_or_init(victory_gpu::native_present_times::recording_tick);
            r.counts.active.store(false, SeqCst);
        }
        let _ = self.0.recv_timeout(Duration::from_millis(750));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};

    #[test]
    fn closing_with_an_unfinished_read_reports_incomplete_coverage() {
        let (send, recv) = mpsc::sync_channel(4);
        let counts = Arc::<Counts>::default();
        let recorder = Recorder {
            counts: counts.clone(),
            queue: send,
            deadline: 10_000,
        };
        counts.active.store(true, SeqCst);
        let unfinished = recorder.begin(Kind::DstorageSeek, 4, || Some(102)).unwrap();
        let first = recorder.begin(Kind::DstorageSeek, 4, || Some(103)).unwrap();
        let second = recorder.begin(Kind::DstorageOverlapped, 8, || Some(104)).unwrap();
        second.finish_at(Some(2), Outcome::Success, || Some(135));
        first.finish_at(None, Outcome::Error, || Some(130));
        counts.closed_at.set(Some(140)).unwrap();
        counts.active.store(false, SeqCst);
        let (session, _) = Session::new(1000, 100, Policy::default()).unwrap();
        let lines = std::cell::RefCell::new(Vec::new());
        writer(
            session,
            recv,
            &counts,
            || panic!("sampled close tick should be used"),
            &|line| lines.borrow_mut().push(line),
        );
        let text = lines.into_inner().join("\n");
        for expected in [
            r#""begin_qpc":103,"end_qpc":130"#,
            r#""begin_qpc":104,"end_qpc":135"#,
            r#""qpc":140"#,
            r#""inflight":1"#,
            r#""aggregate_tail_complete":false"#,
        ] {
            assert!(text.contains(expected), "{text}");
        }
        drop(unfinished);
    }

    #[test]
    fn unavailable_or_full_queue_never_waits_for_a_writer() {
        let (send, recv) = mpsc::sync_channel(1);
        let counts = Arc::<Counts>::default();
        let recorder = Recorder {
            counts: counts.clone(),
            queue: send,
            deadline: 100,
        };
        assert!(
            recorder
                .begin(Kind::DstorageSeek, 1, || panic!("disabled timer sampled"))
                .is_none()
        );
        counts.active.store(true, SeqCst);
        assert!(recorder.begin(Kind::DstorageSeek, 2, || None).is_none());
        drop(recorder.begin(Kind::DstorageSeek, 3, || Some(1)));
        for request in [5, 7] {
            let timer = recorder.begin(Kind::DstorageSeek, request, || Some(10)).unwrap();
            // SAFETY: thread-local scalar used solely within this test.
            unsafe { SetLastError(123) };
            timer.finish_at(Some(2), Outcome::Success, || {
                // SAFETY: deliberately change this thread's diagnostic value.
                unsafe { SetLastError(456) };
                Some(20)
            });
            // SAFETY: read this thread's own last error.
            assert_eq!(unsafe { GetLastError() }, 123);
        }
        assert_eq!(recv.try_recv().unwrap().requested_bytes, 5);
        assert!(recv.try_recv().is_err());
        let loss = counts.loss();
        assert_eq!((loss.inflight, loss.clock, loss.queue, loss.abandoned), (1, 1, 1, 1));
    }
}
