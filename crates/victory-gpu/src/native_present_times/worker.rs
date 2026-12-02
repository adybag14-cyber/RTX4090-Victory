//! Bounded history owned only by the thread running the submission lane. The caller of
//! Present supplies the queue identity and the native recorder supplies the prior return.
//! These are observed wall intervals, including preemption, not a GPU dependency graph.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

const FILE: &str = "nvidia-native-present-worker.csv";
const HISTORY: usize = 4096;
const N: usize = 14;
const _: () = assert!(HISTORY < u16::MAX as usize);
const PARK_COLUMNS: &str = "park_empty_count,park_untranslated_count,park_mixed_or_unknown_count,park_fence_count,park_memory_count,park_timeouts,longest_park_ticks";
const COLUMNS: &str = "run_same,joined_same,run_other_queue,selection,unfold,park_empty,park_untranslated,park_mixed_or_unknown,host_fence_wait,host_relay_wait,other,park_fence,park_memory,unknown";

pub(super) fn open() -> io::Result<Option<BufWriter<File>>> {
    if !std::env::var_os("VICTORY_NATIVE_PRESENT_WORKER").is_some_and(|v| v == "1") {
        return Ok(None);
    }
    let mut out = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(FILE)?);
    writeln!(
        out,
        "present,return_qpc,title_frame,previous_return_qpc,enqueue_qpc,consume_qpc,status,{COLUMNS},{PARK_COLUMNS}"
    )?;
    writeln!(out, "#qpc_frequency,{}", super::frequency().unwrap_or(0))?;
    out.flush()?;
    Ok(Some(out))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Activity {
    Run(usize),
    Joined(usize),
    Selection,
    Unfold,
    Park { reason: ParkReason, timed_out: bool },
    HostFenceWait,
    HostRelayWait,
    Other,
}

impl Activity {
    fn column(self, queue: usize) -> usize {
        match self {
            Self::Run(q) if q == queue => 0,
            Self::Joined(q) if q == queue => 1,
            Self::Run(_) | Self::Joined(_) => 2,
            Self::Selection => 3,
            Self::Unfold => 4,
            Self::Park { reason, .. } => reason.column(),
            Self::HostFenceWait => 8,
            Self::HostRelayWait => 9,
            Self::Other => 10,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParkReason {
    Empty,
    Untranslated,
    Mixed,
    Fence,
    Memory,
}

impl ParkReason {
    fn column(self) -> usize {
        match self {
            Self::Empty => 5,
            Self::Untranslated => 6,
            Self::Mixed => 7,
            Self::Fence => 11,
            Self::Memory => 12,
        }
    }
}

#[derive(Default)]
struct Parks {
    // At most HISTORY completed spans and one open span contribute to one row.
    counts: [u16; 5],
    timeouts: u16,
    longest_ticks: u64,
}

/// A head that the ordinary queue readiness check actually observed as unmet.
/// A wait already satisfied produces no parked time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    Fence,
    Memory,
    Lists,
    Unknown,
}

fn blocked_reason(heads: impl Iterator<Item = Option<Gate>>) -> ParkReason {
    let mut asks = heads.flatten();
    match asks.next() {
        Some(gate) if asks.all(|g| g == gate) => match gate {
            Gate::Fence => ParkReason::Fence,
            Gate::Memory => ParkReason::Memory,
            Gate::Lists => ParkReason::Untranslated,
            Gate::Unknown => ParkReason::Mixed,
        },
        _ => ParkReason::Mixed,
    }
}

struct Span {
    lo: i64,
    hi: i64,
    activity: Activity,
}

struct History {
    spans: VecDeque<Span>,
    current: Activity,
    blocked: ParkReason,
    since: Option<i64>,
    latest: i64,
}

impl History {
    fn new(tick: Option<i64>) -> Self {
        Self {
            spans: VecDeque::with_capacity(HISTORY),
            current: Activity::Other,
            blocked: ParkReason::Mixed,
            since: tick,
            latest: tick.unwrap_or(0),
        }
    }

    fn change(&mut self, next: Activity, tick: Option<i64>) -> Activity {
        let previous = std::mem::replace(&mut self.current, next);
        let Some(now) = tick else {
            self.since = None;
            return previous;
        };
        if now < self.latest {
            // Earlier spans now share tick values with an ambiguous clock epoch.
            self.spans.clear();
            self.since = None;
            return previous;
        }
        self.latest = now;
        if let Some(lo) = self.since.replace(now)
            && lo < now
        {
            if self.spans.len() == HISTORY {
                self.spans.pop_front();
            }
            self.spans.push_back(Span {
                lo,
                hi: now,
                activity: previous,
            });
        }
        previous
    }

    fn partition(&self, lo: i64, hi: i64, queue: usize, parks: &mut Parks) -> [u64; N] {
        let mut ticks = [0; N];
        let mut add = |start: i64, end: i64, kind: Activity| {
            let width = end.min(hi) - start.max(lo);
            if width > 0 {
                let width = width as u64;
                ticks[kind.column(queue)] += width;
                if let Activity::Park { reason, timed_out } = kind {
                    parks.counts[reason as usize] += 1;
                    parks.longest_ticks = parks.longest_ticks.max(width);
                    if timed_out && end <= hi {
                        parks.timeouts += 1;
                    }
                }
            }
        };
        if let Some(since) = self.since {
            add(since, hi, self.current);
        }
        for span in self.spans.iter().rev().take_while(|s| s.hi > lo) {
            add(span.lo, span.hi, span.activity);
        }
        ticks[N - 1] = (hi - lo) as u64 - ticks.iter().sum::<u64>();
        ticks
    }
}

static ENABLED: AtomicBool = AtomicBool::new(false);
thread_local! {
    // Checking this bit on a non-owner never initializes the destructible history.
    static IS_OWNER: Cell<bool> = const { Cell::new(false) };
    static OWNER: RefCell<Option<History>> = const { RefCell::new(None) };
}

pub(super) fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}
pub(super) fn disable() {
    ENABLED.store(false, Ordering::Relaxed);
}

/// Called exclusively by the normal victory-submit worker at startup.
pub(crate) fn start_owner() {
    if ENABLED.load(Ordering::Relaxed) {
        OWNER.with(|h| *h.borrow_mut() = Some(History::new(super::counter())));
        IS_OWNER.set(true);
    }
}

/// Revert to the enclosing activity on the same thread, including on unwind.
pub(crate) struct Scope(Option<Activity>, PhantomData<Rc<()>>);

#[inline]
pub(crate) fn enter(next: Activity) -> Scope {
    if !ENABLED.load(Ordering::Relaxed) || !IS_OWNER.get() {
        return Scope(None, PhantomData);
    }
    let previous = OWNER.with(|h| {
        h.borrow_mut()
            .as_mut()
            .map(|h| h.change(next, super::counter()))
    });
    Scope(previous, PhantomData)
}

/// Reuse the poll results. Never query a fence, memory value or list just to profile it.
pub(crate) fn stalled(heads: impl Iterator<Item = Option<Gate>>) {
    if ENABLED.load(Ordering::Relaxed) && IS_OWNER.get() {
        OWNER.with(|owner| {
            if let Some(h) = owner.borrow_mut().as_mut() {
                h.blocked = blocked_reason(heads);
            }
        });
    }
}

pub(crate) fn park(empty: bool) -> Scope {
    if !ENABLED.load(Ordering::Relaxed) || !IS_OWNER.get() {
        return Scope(None, PhantomData);
    }
    let previous = OWNER.with(|owner| {
        owner.borrow_mut().as_mut().map(|h| {
            let reason = if empty { ParkReason::Empty } else { h.blocked };
            h.change(
                Activity::Park {
                    reason,
                    timed_out: false,
                },
                super::counter(),
            )
        })
    });
    Scope(previous, PhantomData)
}

impl Scope {
    /// Use the result of the existing condition-variable wait. The scope uses
    /// the same end timestamp as any other transition.
    pub(crate) fn finish_park(mut self, timed_out: bool) {
        self.restore(timed_out);
    }

    fn restore(&mut self, expired: bool) {
        if let Some(previous) = self.0.take() {
            OWNER.with(|owner| {
                if let Some(h) = owner.borrow_mut().as_mut() {
                    if expired && let Activity::Park { timed_out, .. } = &mut h.current {
                        *timed_out = true;
                    }
                    h.change(previous, super::counter());
                }
            });
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        self.restore(false);
    }
}

pub(super) struct Row {
    pub(super) previous: i64,
    enqueue: i64,
    consume: i64,
    status: &'static str,
    ticks: [u64; N],
    parks: Parks,
}

impl Row {
    fn at(
        history: Option<&History>,
        queue: usize,
        previous: i64,
        enqueue: i64,
        consume: i64,
        returned: i64,
    ) -> Self {
        let mut row = Self {
            previous,
            enqueue,
            consume,
            status: "invalid_bounds",
            ticks: [0; N],
            parks: Parks::default(),
        };
        if previous < 0
            || enqueue < 0
            || consume < enqueue
            || returned < consume
            || returned <= previous
        {
            return row;
        }
        let lo = previous.max(enqueue).min(consume);
        match history {
            Some(h) if h.latest > returned => {
                row.status = "incomplete_history";
                row.ticks[N - 1] = (consume - lo) as u64;
            }
            Some(h) => {
                row.ticks = h.partition(lo, consume, queue, &mut row.parks);
                row.status = if row.ticks[N - 1] > 0 {
                    "incomplete_history"
                } else {
                    "ok"
                };
            }
            None => {
                row.status = "no_owner";
                row.ticks[N - 1] = (consume - lo) as u64;
            }
        }
        row
    }

    pub(super) fn capture(
        queue: usize,
        previous: i64,
        enqueue: i64,
        consume: i64,
        returned: i64,
    ) -> Option<Box<Self>> {
        // The extra record is allocated only by the opted-in submission owner.
        if !IS_OWNER.get() {
            return None;
        }
        OWNER.with(|h| {
            h.borrow().as_ref().map(|h| {
                Box::new(Self::at(
                    Some(h),
                    queue,
                    previous,
                    enqueue,
                    consume,
                    returned,
                ))
            })
        })
    }

    pub(super) fn unavailable(previous: i64, enqueue: i64, consume: i64, returned: i64) -> Self {
        Self::at(None, 0, previous, enqueue, consume, returned)
    }

    pub(super) fn write(
        &self,
        out: &mut impl Write,
        id: u64,
        returned: i64,
        frame: u64,
        adjacent: bool,
    ) -> io::Result<()> {
        let status = if adjacent {
            self.status
        } else {
            "missing_predecessor"
        };
        write!(
            out,
            "{id},{returned},{frame},{},{},{},{status}",
            self.previous, self.enqueue, self.consume
        )?;
        for ticks in self.ticks {
            if adjacent {
                write!(out, ",{ticks}")?;
            } else {
                write!(out, ",")?;
            }
        }
        if adjacent && matches!(self.status, "ok" | "incomplete_history") {
            for count in self.parks.counts {
                write!(out, ",{count}")?;
            }
            writeln!(out, ",{},{}", self.parks.timeouts, self.parks.longest_ticks)
        } else {
            writeln!(out, ",,,,,,,")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_queued_present_uses_its_native_predecessor_and_its_own_queue() {
        let mut h = History::new(Some(0));
        h.change(Activity::Run(1), Some(5));
        h.change(Activity::HostRelayWait, Some(20));
        h.change(Activity::Run(1), Some(23));
        h.change(Activity::Joined(2), Some(30));
        // The worker was already running before enqueue. Another queued present
        // returned partway through the run, advancing the lower bound again.
        let first = Row::at(Some(&h), 1, 1, 12, 35, 38);
        assert_eq!(first.status, "ok");
        assert_eq!(first.ticks[..3], [15, 0, 5]);
        assert_eq!(first.ticks[9], 3);
        assert_eq!(first.ticks.iter().sum::<u64>(), 23);
        h.change(Activity::Selection, Some(40));
        h.change(Activity::Other, Some(45));
        let second = Row::at(Some(&h), 2, 38, 14, 45, 51);
        assert_eq!(second.ticks[1], 2);
        assert_eq!(second.ticks[3], 5);
        assert_eq!(second.ticks.iter().sum::<u64>(), 7);
        assert_eq!(Row::at(Some(&h), 2, 46, 14, 45, 51).ticks, [0; N]);
    }

    #[test]
    fn ready_fence_bookkeeping_and_elapsed_wait_calls_are_distinct() {
        let mut h = History::new(Some(0));
        h.change(Activity::Selection, Some(1)); // Probe reads a completed fence.
        h.change(Activity::Other, Some(4)); // The ready wait job executes.
        h.change(Activity::Selection, Some(5));
        h.change(
            Activity::Park {
                reason: ParkReason::Fence,
                timed_out: false,
            },
            Some(8),
        ); // A later gate remains pending.
        h.change(Activity::Selection, Some(12));
        h.change(Activity::Run(7), Some(15));
        h.change(Activity::HostFenceWait, Some(17));
        h.change(Activity::Run(7), Some(21));
        let r = Row::at(Some(&h), 7, 1, 1, 24, 28);
        assert_eq!(r.ticks[3], 9);
        assert_eq!(r.ticks[10], 1);
        assert_eq!(r.ticks[11], 4);
        assert_eq!(r.ticks[7], 0);
        assert_eq!(r.ticks[8], 4);
        assert_eq!(r.ticks[0], 5);
        assert_eq!(r.ticks.iter().sum::<u64>(), 23);
    }

    #[test]
    fn ordering_only_heads_do_not_mask_observed_gates() {
        // None is an ordering-only present *after* the readiness pass returned no job.
        use Gate::{Fence, Lists, Memory, Unknown};
        for (gate, reason) in [
            (Lists, ParkReason::Untranslated),
            (Memory, ParkReason::Memory),
            (Fence, ParkReason::Fence),
        ] {
            for heads in [[None, Some(gate), Some(gate)], [Some(gate), None, None]] {
                assert_eq!(blocked_reason(heads.into_iter()), reason);
            }
        }
        assert_eq!(
            blocked_reason([Some(Lists), None, Some(Memory)].into_iter()),
            ParkReason::Mixed
        );
        assert_eq!(
            blocked_reason([Some(Fence), Some(Unknown)].into_iter()),
            ParkReason::Mixed
        );
        assert_eq!(blocked_reason([None, None].into_iter()), ParkReason::Mixed);
        assert_eq!(blocked_reason(std::iter::empty()), ParkReason::Mixed);
    }

    #[test]
    fn counts_clipped_parks_and_timeouts_only_at_their_actual_end() {
        let mut h = History::new(Some(0));
        let poll = Activity::Park {
            reason: ParkReason::Untranslated,
            timed_out: true,
        };
        h.change(poll, Some(5));
        h.change(Activity::Selection, Some(10));
        h.change(poll, Some(15));
        h.change(Activity::Selection, Some(30));
        h.change(
            Activity::Park {
                reason: ParkReason::Fence,
                timed_out: false,
            },
            Some(32),
        );
        h.change(Activity::Selection, Some(36));
        let first = Row::at(Some(&h), 1, 7, 6, 21, 40);
        assert_eq!(first.parks.counts, [0, 2, 0, 0, 0]);
        assert_eq!(
            (
                first.ticks[6],
                first.parks.timeouts,
                first.parks.longest_ticks
            ),
            (9, 1, 6)
        );
        let whole = Row::at(Some(&h), 1, 0, 0, 36, 40);
        assert_eq!(whole.parks.counts, [0, 2, 0, 1, 0]);
        assert_eq!((whole.parks.timeouts, whole.parks.longest_ticks), (2, 15));
        let edge = Row::at(Some(&h), 1, 10, 0, 15, 40);
        assert_eq!(edge.parks.counts, [0; 5]);
        assert_eq!(edge.parks.longest_ticks, 0);
    }

    #[test]
    fn a_regressing_clock_cannot_reuse_activity_from_an_earlier_epoch() {
        let mut h = History::new(Some(10));
        h.change(Activity::Run(7), Some(20));
        h.change(Activity::Selection, Some(40));
        assert_eq!(Row::at(Some(&h), 7, 21, 22, 29, 30).ticks[N - 1], 7);
        h.change(Activity::Other, Some(25));
        h.change(Activity::Joined(7), Some(50));
        let row = Row::at(Some(&h), 7, 21, 22, 55, 60);
        assert_eq!(row.ticks[N - 1], 28);
        assert_eq!(row.ticks[1], 5);
        assert_eq!(row.ticks[0], 0);
    }

    #[test]
    fn clock_and_history_loss_stay_unknown() {
        let mut h = History::new(Some(1));
        h.change(Activity::Run(1), Some(3));
        h.change(Activity::Other, None);
        h.change(Activity::Joined(1), Some(8));
        let r = Row::at(Some(&h), 1, 1, 1, 10, 11);
        assert_eq!(r.ticks[10], 2);
        assert_eq!(r.ticks[1], 2);
        assert_eq!(r.ticks[N - 1], 5);
        assert_eq!(r.status, "incomplete_history");
        for i in 11..11 + HISTORY as i64 + 4 {
            h.change(Activity::Selection, Some(i));
        }
        assert_eq!(h.spans.len(), HISTORY);
        let r = Row::at(
            Some(&h),
            1,
            1,
            1,
            11 + HISTORY as i64 + 4,
            22 + HISTORY as i64,
        );
        assert!(r.ticks[N - 1] > 0);
        assert_eq!(r.ticks.iter().sum::<u64>(), HISTORY as u64 + 14);
        assert_eq!(Row::at(None, 1, 2, 1, 7, 9).ticks[N - 1], 5);
        assert_eq!(Row::at(Some(&h), 1, -1, 1, 7, 9).status, "invalid_bounds");
        assert_eq!(Row::at(Some(&h), 1, 1, 8, 7, 9).status, "invalid_bounds");
        let mut out = Vec::new();
        r.write(&mut out, 5, 300, 9, false).unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .ends_with("missing_predecessor,,,,,,,,,,,,,,,,,,,,,\n")
        );
    }
}
