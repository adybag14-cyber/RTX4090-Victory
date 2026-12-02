use std::fmt;
use std::time::{Duration, Instant};

/// The path that answered one call. Its wall time includes all stages and cleanup.
#[derive(Clone, Copy)]
pub(super) enum Path {
    Ahead,
    Published,
    Recheck,
    Kernel,
    Guard,
    Unknown,
}

/// Disjoint stages inside a call. The remainder includes coverage checks, bookkeeping
/// and releasing the range. Acquiring a journal lock and scanning its pages are separate.
#[derive(Clone, Copy)]
pub(super) enum Stage {
    Materialize,
    ReadLock,
    Scan,
    PublishedBits,
    Range,
    ProtectedBits,
    Kernel,
    Guard,
    WriteLock,
    Note,
    Publish,
}

/// Non-overlapping portions of Guard and Publish. The range and fallback
/// entries count distinct VirtualProtect attempts, including failed attempts.
#[derive(Clone, Copy)]
pub(super) enum Detail {
    GuardLock,
    Install,
    SelectHoles,
    SelectWritten,
    PageQuery,
    Backing,
    ProtectRun,
    ProtectFallback,
    ProtectAlias,
    Restore,
    PublishLock,
}

const DETAIL_LIMIT: usize = 128;

#[derive(Default, Debug, Clone, Copy)]
struct DetailCost {
    calls: usize,
    timed: Cost,
}

#[derive(Default, Debug, Clone, Copy)]
struct Cost {
    calls: usize,
    time: Duration,
}

impl Cost {
    fn add(&mut self, time: Duration) {
        self.calls += 1;
        self.time += time;
    }
}

/// Held on a sampled lane. No addresses or contents are collected.
#[derive(Default, Debug)]
pub(crate) struct WritesSample {
    paths: [Cost; 6],
    stages: [Cost; 11],
    detail: [DetailCost; 11],
}

impl WritesSample {
    pub(super) fn finish(&mut self, path: Path, time: Duration) {
        self.paths[path as usize].add(time);
    }
}

// Entries are calls/microseconds. Omitted entries had no calls on this lane.
impl fmt::Display for WritesSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let paths = [
            "ahead",
            "published",
            "recheck",
            "kernel",
            "guard",
            "unknown",
        ];
        let stages = [
            "materialize",
            "read_lock",
            "scan",
            "published_bits",
            "range_hold",
            "protected_bits",
            "kernel_query",
            "guard_query",
            "write_lock",
            "note",
            "publish",
        ];
        for (label, names, costs) in [
            ("paths", &paths[..], &self.paths[..]),
            ("|stages", &stages[..], &self.stages[..]),
        ] {
            write!(f, "{label}[")?;
            let mut separator = "";
            for (name, cost) in names.iter().zip(costs) {
                if cost.calls != 0 {
                    write!(
                        f,
                        "{separator}{name}={}/{}us",
                        cost.calls,
                        cost.time.as_micros()
                    )?;
                    separator = ",";
                }
            }
            write!(f, "]")?;
        }
        let names = [
            "guard_lock",
            "install",
            "select_holes",
            "select_written",
            "page_query",
            "backing",
            "protect_run",
            "protect_fallback",
            "protect_alias",
            "restore",
            "publish_lock",
        ];
        write!(f, "|detail[")?;
        let mut separator = "";
        for (name, cost) in names.iter().zip(self.detail) {
            if cost.calls != 0 {
                write!(
                    f,
                    "{separator}{name}={}/{}/{}us",
                    cost.timed.calls,
                    cost.calls,
                    cost.timed.time.as_micros()
                )?;
                separator = ",";
            }
        }
        // Remainders are meaningful only when every child operation was timed.
        // Compute them before rounding the component durations to microseconds.
        let (guard, publish) = self.detail.split_at(Detail::PublishLock as usize);
        for (name, stage, detail) in [
            ("guard_other", Stage::Guard, guard),
            ("publish_other", Stage::Publish, publish),
        ] {
            let parent = self.stages[stage as usize];
            if parent.calls != 0 && detail.iter().all(|c| c.calls == c.timed.calls) {
                let timed = detail.iter().map(|c| c.timed.time).sum();
                write!(
                    f,
                    "{separator}{name}={}us",
                    parent.time.saturating_sub(timed).as_micros()
                )?;
                separator = ",";
            }
        }
        write!(f, "]")
    }
}

pub(super) trait Observe {
    type Outcome;
    fn outcome(path: Path) -> Self::Outcome;
    #[inline(always)]
    fn time<T>(&mut self, stage: Stage, work: impl FnOnce() -> T) -> T {
        self.nested(stage, |_| work())
    }
    fn nested<T>(&mut self, stage: Stage, work: impl FnOnce(&mut Self) -> T) -> T;
    fn detail<T>(&mut self, part: Detail, work: impl FnOnce() -> T) -> T;
}

impl Observe for () {
    type Outcome = ();
    #[inline(always)]
    fn outcome(_: Path) {}
    #[inline(always)]
    fn nested<T>(&mut self, _: Stage, work: impl FnOnce(&mut Self) -> T) -> T {
        work(self)
    }
    #[inline(always)]
    fn detail<T>(&mut self, _: Detail, work: impl FnOnce() -> T) -> T {
        work()
    }
}

impl Observe for WritesSample {
    type Outcome = Path;
    fn outcome(path: Path) -> Path {
        path
    }
    fn nested<T>(&mut self, stage: Stage, work: impl FnOnce(&mut Self) -> T) -> T {
        let begin = Instant::now();
        let output = work(self);
        self.stages[stage as usize].add(begin.elapsed());
        output
    }
    fn detail<T>(&mut self, part: Detail, work: impl FnOnce() -> T) -> T {
        let cost = &mut self.detail[part as usize];
        cost.calls += 1;
        if cost.calls > DETAIL_LIMIT {
            return work();
        }
        let begin = Instant::now();
        let output = work();
        cost.timed.add(begin.elapsed());
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_cap_keeps_every_operation_and_suppresses_partial_remainders() {
        let mut sample = WritesSample::default();
        let mut calls = 0;
        sample.nested(Stage::Guard, |s| {
            for _ in 0..=DETAIL_LIMIT {
                s.detail(Detail::PageQuery, || calls += 1);
            }
        });
        sample.nested(Stage::Publish, |s| s.detail(Detail::PublishLock, || ()));
        assert_eq!(calls, DETAIL_LIMIT + 1);
        let text = sample.to_string();
        assert!(text.contains(&format!("page_query={DETAIL_LIMIT}/{calls}/")));
        assert!(!text.contains("guard_other="));
        assert!(text.contains("publish_lock=1/1/") && text.contains("publish_other="));
    }
}
