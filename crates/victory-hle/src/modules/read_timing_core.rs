//! Bounded numeric bookkeeping for the optional own-read observer.
//! No paths, handles, offsets, thread identifiers, or byte contents enter it.

use std::fmt::Write as _;

pub(crate) const KINDS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    DstorageSeek,
    DstorageOverlapped,
    DstorageDirect,
    Win32NullOverlapped,
    Win32NonNullOverlapped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Success,
    Error,
    Pending,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Event {
    pub kind: Kind,
    pub begin_qpc: i64,
    pub end_qpc: i64,
    pub requested_bytes: u64,
    /// The read routine's returned scalar, never read from a caller's pointer.
    pub completed_bytes: Option<u64>,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Loss {
    pub queue: u64,
    pub clock: u64,
    pub abandoned: u64,
    pub inflight: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Policy {
    pub seconds: u64,
    pub slow_limit: u64,
    pub records: u64,
    pub payload_bytes: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            seconds: 900,
            slow_limit: 512,
            records: 2048,
            payload_bytes: 2 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    count: u64,
    requested: u64,
    completed: u64,
    unknown_bytes: u64,
    errors: u64,
    pending: u64,
    wall_sum: u64,
    wall_max: u64,
}

/// Reports contain accepted completions since the previous report, not time
/// occupancy. Completion delivery can be late; min/max endpoints and late counts
/// expose this. Calls can overlap. Never sum wall_sum as elapsed time or infer
/// disk service time from it.
pub(crate) struct Session {
    frequency: u64,
    start: i64,
    deadline: i64,
    last_summary: i64,
    last_end: i64,
    stats: [Stats; KINDS],
    policy: Policy,
    sequence: u64,
    payload_bytes: u64,
    slow_emitted: u64,
    slow_suppressed: u64,
    invalid: u64,
    boundary_excluded: u64,
    late_total: u64,
    bucket_late: u64,
    bucket_min_begin: Option<i64>,
    bucket_max_end: Option<i64>,
    overflow: bool,
    stopped: bool,
}

impl Session {
    pub fn new(frequency: u64, start: i64, policy: Policy) -> Option<(Self, String)> {
        if frequency == 0 || start < 0 || policy.seconds == 0 || policy.records < 4 || policy.payload_bytes < 4096 {
            return None;
        }
        let duration = frequency.checked_mul(policy.seconds)?;
        let deadline = start.checked_add(i64::try_from(duration).ok()?)?;
        let mut this = Self {
            frequency,
            start,
            deadline,
            last_summary: start,
            last_end: start,
            stats: [Stats::default(); KINDS],
            policy,
            sequence: 0,
            payload_bytes: 0,
            slow_emitted: 0,
            slow_suppressed: 0,
            invalid: 0,
            boundary_excluded: 0,
            late_total: 0,
            bucket_late: 0,
            bucket_min_begin: None,
            bucket_max_end: None,
            overflow: false,
            stopped: false,
        };
        let line = this.line(format!(
            "\"record\":\"start\",\"qpc_frequency\":{frequency},\"start_qpc\":{start},\"deadline_qpc\":{deadline},\"slow_threshold_ticks\":{},\"slow_limit\":{},\"record_limit\":{},\"payload_limit\":{},\"kinds\":[\"dstorage_seek\",\"dstorage_overlapped_waited\",\"dstorage_direct_including_bounce_copy\",\"win32_null_overlapped_argument\",\"win32_nonnull_overlapped_issue_only\"]",
            frequency.div_ceil(50), policy.slow_limit, policy.records, policy.payload_bytes
        ));
        Some((this, line))
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }
    pub fn deadline(&self) -> i64 {
        self.deadline
    }

    fn line(&mut self, fields: String) -> String {
        self.sequence += 1;
        let line = format!("own_read_timing {{\"v\":1,\"seq\":{},{} }}", self.sequence, fields);
        self.payload_bytes += line.len() as u64;
        line
    }

    fn emit(&mut self, fields: String, out: &mut Vec<String>, loss: Loss) -> bool {
        // Reserve a terminal record plus the final coverage counters.
        // Both fixed-schema terminal payloads fit within the 2048-byte reserve.
        if self.sequence + 2 >= self.policy.records
            || self.payload_bytes + fields.len() as u64 + 128 + 2048 > self.policy.payload_bytes
        {
            self.stop("output_bound", self.last_end, loss, out);
            return false;
        }
        out.push(self.line(fields));
        true
    }

    fn summary(&mut self, end: i64, sampled: bool, loss: Loss, out: &mut Vec<String>) {
        let end_text = if sampled { end.to_string() } else { "null".into() };
        let min_begin = self.bucket_min_begin.map_or_else(|| "null".into(), |n| n.to_string());
        let max_end = self.bucket_max_end.map_or_else(|| "null".into(), |n| n.to_string());
        let mut fields = format!(
            "\"record\":\"summary\",\"report_reference_begin_qpc\":{},\"report_reference_end_qpc\":{end_text},\"report_reference_end_sampled\":{sampled},\"observed_call_begin_min_qpc\":{min_begin},\"observed_call_end_max_qpc\":{max_end},\"late_completed_calls\":{},\"slow_emitted\":{},\"slow_suppressed\":{},\"invalid_events\":{},\"boundary_excluded\":{},\"counter_overflow\":{},\"lost_queue\":{},\"lost_clock\":{},\"abandoned\":{},\"inflight\":{},\"stats\":[",
            self.last_summary,
            self.bucket_late,
            self.slow_emitted,
            self.slow_suppressed,
            self.invalid,
            self.boundary_excluded,
            self.overflow,
            loss.queue,
            loss.clock,
            loss.abandoned,
            loss.inflight
        );
        for (i, s) in self.stats.iter().enumerate() {
            if i != 0 {
                fields.push(',');
            }
            let _ = write!(
                fields,
                "{{\"kind\":{i},\"calls\":{},\"requested_bytes\":{},\"completed_exact_bytes\":{},\"completed_bytes_unknown_calls\":{},\"errors\":{},\"pending\":{},\"wall_ticks_sum\":{},\"wall_ticks_max\":{}}}",
                s.count, s.requested, s.completed, s.unknown_bytes, s.errors, s.pending, s.wall_sum, s.wall_max
            );
        }
        fields.push(']');
        if self.emit(fields, out, loss) {
            self.stats = [Stats::default(); KINDS];
            self.last_summary = end;
            self.bucket_late = 0;
            self.bucket_min_begin = None;
            self.bucket_max_end = None;
        }
    }

    fn stop(&mut self, reason: &str, end: i64, loss: Loss, out: &mut Vec<String>) {
        if self.stopped {
            return;
        }
        let sampled = reason != "closing_clock_unavailable";
        let tick = if sampled { end.to_string() } else { "null".into() };
        self.stopped = true;
        out.push(self.line(format!(
            "\"record\":\"stop\",\"reason\":\"{reason}\",\"qpc\":{tick},\"qpc_sampled\":{sampled},\"start_qpc\":{},\"late_completions_total\":{},\"slow_emitted\":{},\"slow_suppressed\":{},\"invalid_events\":{},\"boundary_excluded\":{},\"counter_overflow\":{},\"lost_queue\":{},\"lost_clock\":{},\"abandoned\":{},\"inflight\":{},\"aggregate_tail_complete\":{},\"payload_bytes_before_stop\":{}",
            self.start, self.late_total, self.slow_emitted, self.slow_suppressed, self.invalid, self.boundary_excluded,
            self.overflow, loss.queue, loss.clock, loss.abandoned, loss.inflight,
            reason != "output_bound" && loss.queue == 0 && loss.clock == 0 && loss.abandoned == 0 && loss.inflight == 0 && self.invalid == 0 && self.boundary_excluded == 0 && !self.overflow,
            self.payload_bytes
        )));
    }

    pub fn close(&mut self, end: i64, mut reason: &str, mut loss: Loss) -> Vec<String> {
        let mut out = Vec::new();
        if self.stopped {
            return out;
        }
        if reason != "closing_clock_unavailable" && end < self.last_end {
            reason = "closing_clock_unavailable";
            loss.clock = loss.clock.saturating_add(1);
        }
        let end = end.max(self.last_end);
        self.summary(end, reason != "closing_clock_unavailable", loss, &mut out);
        self.stop(reason, end, loss, &mut out);
        out
    }

    pub fn record(&mut self, event: Event, loss: Loss) -> Vec<String> {
        let mut out = Vec::new();
        if self.stopped {
            return out;
        }
        let Some(wall) = event
            .end_qpc
            .checked_sub(event.begin_qpc)
            .and_then(|v| u64::try_from(v).ok())
        else {
            self.invalid = self.invalid.saturating_add(1);
            return out;
        };
        if event.begin_qpc < self.start || event.completed_bytes.is_some_and(|n| n > event.requested_bytes) {
            self.invalid = self.invalid.saturating_add(1);
            return out;
        }
        self.last_end = self.last_end.max(event.end_qpc);
        if event.end_qpc >= self.deadline {
            self.boundary_excluded = self.boundary_excluded.saturating_add(1);
            self.summary(event.end_qpc, true, loss, &mut out);
            self.stop("duration_bound", event.end_qpc, loss, &mut out);
            return out;
        }
        if event.end_qpc < self.last_summary {
            self.late_total = self.late_total.saturating_add(1);
            self.bucket_late = self.bucket_late.saturating_add(1);
        }
        self.bucket_min_begin = Some(
            self.bucket_min_begin
                .map_or(event.begin_qpc, |n| n.min(event.begin_qpc)),
        );
        self.bucket_max_end = Some(self.bucket_max_end.map_or(event.end_qpc, |n| n.max(event.end_qpc)));
        let s = &mut self.stats[event.kind as usize];
        fn add(to: &mut u64, value: u64, overflow: &mut bool) {
            if let Some(sum) = to.checked_add(value) {
                *to = sum;
            } else {
                *to = u64::MAX;
                *overflow = true;
            }
        }
        add(&mut s.count, 1, &mut self.overflow);
        add(&mut s.requested, event.requested_bytes, &mut self.overflow);
        match event.completed_bytes {
            Some(n) => add(&mut s.completed, n, &mut self.overflow),
            None => add(&mut s.unknown_bytes, 1, &mut self.overflow),
        }
        add(
            &mut s.errors,
            u64::from(event.outcome == Outcome::Error),
            &mut self.overflow,
        );
        add(
            &mut s.pending,
            u64::from(event.outcome == Outcome::Pending),
            &mut self.overflow,
        );
        add(&mut s.wall_sum, wall, &mut self.overflow);
        s.wall_max = s.wall_max.max(wall);
        if wall >= self.frequency.div_ceil(50) {
            if self.slow_emitted >= self.policy.slow_limit {
                self.slow_suppressed = self.slow_suppressed.saturating_add(1);
            } else {
                let completed = event.completed_bytes.map_or_else(|| "null".into(), |n| n.to_string());
                let fields = format!(
                    "\"record\":\"slow\",\"kind\":{},\"begin_qpc\":{},\"end_qpc\":{},\"requested_bytes\":{},\"completed_bytes\":{completed},\"outcome\":\"{}\"",
                    event.kind as usize,
                    event.begin_qpc,
                    event.end_qpc,
                    event.requested_bytes,
                    match event.outcome {
                        Outcome::Success => "success",
                        Outcome::Error => "error",
                        Outcome::Pending => "pending_completion_unknown",
                    }
                );
                if self.emit(fields, &mut out, loss) {
                    self.slow_emitted += 1;
                }
            }
        }
        if !self.stopped && event.end_qpc.saturating_sub(self.last_summary) >= self.frequency as i64 {
            self.summary(event.end_qpc, true, loss, &mut out);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        Session::new(10_000_000, 1_000, Policy::default()).unwrap().0
    }
    fn event(begin: i64, end: i64) -> Event {
        Event {
            kind: Kind::DstorageSeek,
            begin_qpc: begin,
            end_qpc: end,
            requested_bytes: 100,
            completed_bytes: Some(60),
            outcome: Outcome::Success,
        }
    }
    fn texts(lines: Vec<String>) -> String {
        lines.join("\n")
    }

    #[test]
    fn exact_twenty_milliseconds_is_slow() {
        let mut s = session();
        assert!(s.record(event(1_000, 200_999), Loss::default()).is_empty());
        assert!(texts(s.record(event(201_000, 401_000), Loss::default())).contains("\"record\":\"slow\""));
    }
    #[test]
    fn fractional_threshold_rounds_up_in_ticks() {
        let mut s = Session::new(51, 0, Policy::default()).unwrap().0;
        assert!(s.record(event(0, 1), Loss::default()).is_empty());
        assert!(!s.record(event(1, 3), Loss::default()).is_empty());
    }
    #[test]
    fn exact_partial_bytes_and_zero_byte_eof_are_counted() {
        let mut s = session();
        s.record(event(1_000, 1_010), Loss::default());
        let mut eof = event(1_011, 1_020);
        eof.completed_bytes = Some(0);
        s.record(eof, Loss::default());
        let text = texts(s.close(2_000, "run_end", Loss::default()));
        assert!(text.contains(
            "\"calls\":2,\"requested_bytes\":200,\"completed_exact_bytes\":60,\"completed_bytes_unknown_calls\":0"
        ));
    }
    #[test]
    fn pending_is_not_a_completed_read() {
        let mut s = session();
        let mut e = event(1_000, 3_000);
        e.kind = Kind::Win32NonNullOverlapped;
        e.completed_bytes = None;
        e.outcome = Outcome::Pending;
        s.record(e, Loss::default());
        let text = texts(s.close(5_000, "run_end", Loss::default()));
        assert!(text.contains("\"kind\":4,\"calls\":1,\"requested_bytes\":100,\"completed_exact_bytes\":0,\"completed_bytes_unknown_calls\":1,\"errors\":0,\"pending\":1"));
    }
    #[test]
    fn failures_keep_requested_and_completed_domains_separate() {
        let mut s = session();
        let mut e = event(1_000, 3_000);
        e.completed_bytes = None;
        e.outcome = Outcome::Error;
        s.record(e, Loss::default());
        assert!(
            texts(s.close(4_000, "run_end", Loss::default()))
                .contains("\"completed_bytes_unknown_calls\":1,\"errors\":1")
        );
    }
    #[test]
    fn slow_cap_keeps_aggregates_and_reports_suppression() {
        let p = Policy {
            slow_limit: 1,
            ..Policy::default()
        };
        let mut s = Session::new(1000, 0, p).unwrap().0;
        assert_eq!(s.record(event(0, 20), Loss::default()).len(), 1);
        assert!(s.record(event(20, 40), Loss::default()).is_empty());
        let t = texts(s.close(50, "run_end", Loss::default()));
        assert!(t.contains("\"slow_suppressed\":1"));
        assert!(t.contains("\"kind\":0,\"calls\":2"));
    }
    #[test]
    fn sums_are_not_union_time_and_completion_order_may_differ() {
        let mut s = session();
        s.record(event(2_000, 202_000), Loss::default());
        s.record(event(1_000, 201_000), Loss::default());
        let t = texts(s.close(203_000, "run_end", Loss::default()));
        assert!(t.contains("\"wall_ticks_sum\":400000,\"wall_ticks_max\":200000"));
    }
    #[test]
    fn duration_crossing_is_explicitly_excluded_and_stops() {
        let p = Policy {
            seconds: 1,
            ..Policy::default()
        };
        let mut s = Session::new(1000, 0, p).unwrap().0;
        let t = texts(s.record(event(999, 1001), Loss::default()));
        assert!(t.contains("duration_bound"));
        assert!(t.contains("\"boundary_excluded\":1"));
        assert!(t.contains("\"aggregate_tail_complete\":false"));
        assert!(s.record(event(1001, 1002), Loss::default()).is_empty());
    }
    #[test]
    fn clock_reversal_and_impossible_bytes_are_invalid() {
        let mut s = session();
        s.record(event(5_000, 1_000), Loss::default());
        let mut e = event(1_000, 2_000);
        e.completed_bytes = Some(101);
        s.record(e, Loss::default());
        assert!(texts(s.close(6_000, "run_end", Loss::default())).contains("\"invalid_events\":2"));
    }
    #[test]
    fn timing_values_above_f64_exact_range_stay_integer() {
        let start = (1_i64 << 54) + 3;
        let mut s = Session::new(1000, start, Policy::default()).unwrap().0;
        let mut e = event(start, start + 20);
        e.kind = Kind::DstorageDirect;
        let t = texts(s.record(e, Loss::default()));
        assert!(t.contains(&(start + 20).to_string()));
        assert!(t.contains(&start.to_string()));
    }
    #[test]
    fn drops_and_inflight_preclude_complete_coverage() {
        let mut s = session();
        let loss = Loss {
            queue: 3,
            clock: 2,
            abandoned: 1,
            inflight: 4,
        };
        let t = texts(s.close(2_000, "run_end", loss));
        assert!(t.contains("\"lost_queue\":3,\"lost_clock\":2,\"abandoned\":1,\"inflight\":4"));
        assert!(t.contains("\"aggregate_tail_complete\":false"));
    }
    #[test]
    fn counters_saturate_and_flag_overflow() {
        let mut s = session();
        let mut e = event(1_000, 2_000);
        e.requested_bytes = u64::MAX;
        e.completed_bytes = Some(1);
        s.record(e, Loss::default());
        s.record(event(2_000, 3_000), Loss::default());
        let t = texts(s.close(4_000, "run_end", Loss::default()));
        assert!(t.contains("\"counter_overflow\":true"));
        assert!(t.contains(&u64::MAX.to_string()));
    }
    #[test]
    fn output_bound_reserves_a_terminal_record() {
        let p = Policy {
            records: 4,
            ..Policy::default()
        };
        let (mut s, header) = Session::new(1000, 0, p).unwrap();
        let mut lines = vec![header];
        for i in 0..10 {
            lines.extend(s.record(event(i * 20, (i + 1) * 20), Loss::default()));
        }
        assert!(s.stopped());
        assert!(lines.len() <= 4);
        assert!(lines.last().unwrap().contains("output_bound"));
    }
    #[test]
    fn byte_bound_is_respected_including_terminal() {
        let p = Policy {
            payload_bytes: 4096,
            ..Policy::default()
        };
        let (mut s, header) = Session::new(1000, 0, p).unwrap();
        let mut lines = vec![header];
        for i in 0..100 {
            lines.extend(s.record(event(i * 1001, i * 1001 + 20), Loss::default()));
        }
        assert!(s.stopped());
        assert!(lines.iter().map(|x| x.len()).sum::<usize>() <= 4096);
        assert!(lines.last().unwrap().contains("output_bound"));
    }
    #[test]
    fn summaries_reset_buckets_and_keep_terminal_once() {
        let mut s = Session::new(1000, 0, Policy::default()).unwrap().0;
        s.record(event(0, 1), Loss::default());
        let t = texts(s.record(event(1000, 1001), Loss::default()));
        assert!(t.contains("\"kind\":0,\"calls\":2"));
        let t = texts(s.close(1500, "run_end", Loss::default()));
        assert!(t.contains("\"report_reference_begin_qpc\":1001"));
        assert!(s.close(1501, "run_end", Loss::default()).is_empty());
    }
    #[test]
    fn completion_delivered_after_its_report_boundary_stays_explicit() {
        let mut s = Session::new(1000, 0, Policy::default()).unwrap().0;
        s.record(event(1000, 1001), Loss::default());
        s.record(event(100, 200), Loss::default());
        let t = texts(s.close(1200, "run_end", Loss::default()));
        assert!(t.contains("\"report_reference_begin_qpc\":1001"));
        assert!(t.contains(
            "\"observed_call_begin_min_qpc\":100,\"observed_call_end_max_qpc\":200,\"late_completed_calls\":1"
        ));
        assert!(t.contains("\"late_completions_total\":1"));
    }
    #[test]
    fn unavailable_closing_clock_is_not_a_fabricated_observation() {
        let mut s = session();
        let t = texts(s.close(
            0,
            "closing_clock_unavailable",
            Loss {
                clock: 1,
                ..Loss::default()
            },
        ));
        assert!(t.contains("\"report_reference_end_qpc\":null,\"report_reference_end_sampled\":false"));
        assert!(t.contains("\"qpc\":null,\"qpc_sampled\":false"));
    }
    #[test]
    fn invalid_policy_or_overflowed_deadline_is_rejected() {
        assert!(Session::new(0, 0, Policy::default()).is_none());
        assert!(Session::new(u64::MAX, 0, Policy::default()).is_none());
        assert!(Session::new(1, i64::MAX, Policy::default()).is_none());
    }
    #[test]
    fn events_have_no_path_or_address_field() {
        let mut s = session();
        let t = texts(s.record(event(1_000, 201_000), Loss::default()));
        for forbidden in ["path", "offset", "handle", "pointer", "thread", "name", "contents"] {
            assert!(!t.contains(forbidden));
        }
    }
}
