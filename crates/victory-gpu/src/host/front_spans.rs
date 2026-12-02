//! Collect the spans that can be refreshed before a submission's deferred steps.
//! A shader write blocks further expansion for that copy in the current part.
//! A later part can contribute again. A write before the first refresh also
//! determines the copy's place in the output.
use super::{ByCopy, Touch};

#[derive(Clone, Copy)]
struct Range {
    from: usize,
    to: usize,
    written_in: u32,
    seen: bool,
}

#[derive(Default)]
pub(super) struct FrontSpans {
    /// Indexed by the position already assigned in the batch's table of copies.
    slots: Vec<Range>,
    /// First-touch order, including writes before a copy's first refresh.
    order: Vec<usize>,
    last: Option<(usize, usize)>,
    part: u32,
}

impl FrontSpans {
    pub(super) fn reset(&mut self, sources: usize) {
        self.slots.clear();
        self.slots.resize(
            sources,
            Range {
                from: usize::MAX,
                to: 0,
                written_in: 0,
                seen: false,
            },
        );
        self.order.clear();
        self.last = None;
        self.part = 1;
    }

    pub(super) fn add(&mut self, sources: &ByCopy<usize>, step: Touch) {
        let (key, refresh) = match step {
            Touch::Refresh(key, from, to) => (key, Some((from, to))),
            Touch::Write(key) => (key, None),
            Touch::Part => {
                self.part += 1;
                return;
            }
            Touch::Title | Touch::Nothing => return,
        };
        let index = match self.last {
            Some((last, index)) if last == key => index,
            _ => {
                // A write to a copy never refreshed has no span to return.
                let Some(&index) = sources.get(&key) else {
                    return;
                };
                self.last = Some((key, index));
                index
            }
        };
        let range = &mut self.slots[index];
        if !range.seen {
            range.seen = true;
            self.order.push(index);
        }
        if let Some((from, to)) = refresh {
            if range.written_in != self.part {
                range.from = range.from.min(from);
                range.to = range.to.max(to);
            }
        } else {
            range.written_in = self.part;
        }
    }

    pub(super) fn ranges(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        self.order.iter().filter_map(|&i| {
            let range = &self.slots[i];
            (range.from < range.to).then_some((i, range.from, range.to))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_writes_and_batch_reuse_preserve_first_touch_order() {
        let mut plan = FrontSpans::default();
        let sources: ByCopy<_> = [(11, 2), (22, 0), (33, 1)].into_iter().collect();
        plan.reset(3);
        for step in [
            Touch::Write(33),
            Touch::Write(44),
            Touch::Refresh(11, 3, 9),
            Touch::Refresh(33, 0, 100),
            Touch::Refresh(22, 8, 8),
            Touch::Part,
            Touch::Refresh(33, 70, 80),
            Touch::Refresh(11, 2, 3),
        ] {
            plan.add(&sources, step);
        }
        assert_eq!(plan.ranges().collect::<Vec<_>>(), [(1, 70, 80), (2, 2, 9)]);
        plan.reset(1);
        let reassigned: ByCopy<_> = [(11, 0)].into_iter().collect();
        plan.add(&reassigned, Touch::Refresh(11, 2, 4));
        assert_eq!(plan.ranges().collect::<Vec<_>>(), [(0, 2, 4)]);
    }
}
