//! Optional companion to the two-column native return trace. The token travels with
//! the actual present job, including through a two-plane fallback on the host.
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::sync::atomic::Ordering;

use super::{RECORDER, counter};

pub(super) const LIMIT: u64 = 65_536;
const FILE_NAME: &str = "nvidia-native-present-phases.csv";
const HEADER: &str = "present,return_qpc,title_frame,path,guest_qpc,enqueue_qpc,consume_qpc,host_qpc,dxgi_qpc,fallbacks";

pub(super) fn open() -> io::Result<Option<BufWriter<File>>> {
    if std::env::var_os("VICTORY_NATIVE_PRESENT_PHASES").is_none_or(|v| v != "1") {
        return Ok(None);
    }
    let mut out = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(FILE_NAME)?,
    );
    writeln!(out, "{HEADER}")?;
    writeln!(out, "#qpc_frequency,{}", super::frequency().unwrap_or(0))?;
    out.flush()?;
    Ok(Some(out))
}

struct Marks {
    queue: usize,
    worker: Option<Box<super::worker::Row>>,
    guest: i64,
    enqueue: i64,
    consume: i64,
    host: i64,
    dxgi: i64,
    path: &'static str,
    fallbacks: u8,
}

// Keep the off-path queue job small. Only the diagnostic allocates or samples QPC.
pub(crate) struct Phases(Option<Box<Marks>>);

impl Phases {
    fn start(path: &'static str) -> Self {
        Self(
            RECORDER
                .get()
                .filter(|r| r.phases && r.present.load(Ordering::Relaxed) < LIMIT)
                .map(|_| {
                    Box::new(Marks {
                        queue: 0,
                        worker: None,
                        guest: -1,
                        enqueue: -1,
                        consume: -1,
                        host: -1,
                        dxgi: -1,
                        path,
                        fallbacks: 0,
                    })
                }),
        )
    }

    pub(crate) fn guest() -> Self {
        let mut phases = Self::start("direct");
        if let Some(m) = &mut phases.0 {
            m.guest = counter().unwrap_or(-1);
        }
        phases
    }

    pub(crate) fn host_only() -> Self {
        Self::start("host")
    }

    pub(crate) fn enqueued(&mut self, queue: usize) {
        if let Some(m) = &mut self.0 {
            m.path = "queued";
            m.queue = queue;
            m.enqueue = counter().unwrap_or(-1);
        }
    }

    pub(crate) fn consumed(&mut self) {
        if let Some(m) = &mut self.0 {
            m.consume = counter().unwrap_or(-1);
        }
    }

    pub(crate) fn preparing(&mut self) {
        if let Some(m) = &mut self.0 {
            m.host = counter().unwrap_or(-1);
        }
    }

    pub(crate) fn fallback(mut self) -> Self {
        if let Some(m) = &mut self.0 {
            m.fallbacks = m.fallbacks.saturating_add(1);
        }
        self
    }

    pub(crate) fn calling_dxgi(&mut self) {
        if let Some(m) = &mut self.0 {
            m.dxgi = counter().unwrap_or(-1);
        }
    }

    pub(super) fn capture_worker(&mut self, previous: i64, returned: i64) {
        if let Some(m) = &mut self.0
            && m.path == "queued"
        {
            m.worker =
                super::worker::Row::capture(m.queue, previous, m.enqueue, m.consume, returned);
        }
    }

    pub(super) fn write_worker(
        &self,
        out: &mut impl Write,
        id: u64,
        tick: i64,
        frame: u64,
        last: Option<(u64, i64)>,
    ) -> io::Result<()> {
        if id <= LIMIT
            && let Some(m) = &self.0
            && m.path == "queued"
        {
            let missing;
            let row = if let Some(row) = m.worker.as_deref() {
                row
            } else {
                missing = super::worker::Row::unavailable(
                    last.map_or(-1, |(_, t)| t),
                    m.enqueue,
                    m.consume,
                    tick,
                );
                &missing
            };
            let adjacent = last.is_some_and(|(prev, t)| prev + 1 == id && t == row.previous);
            row.write(out, id, tick, frame, adjacent)?;
        }
        Ok(())
    }

    pub(super) fn write(
        &self,
        out: &mut impl Write,
        id: u64,
        returned: i64,
        frame: u64,
    ) -> io::Result<()> {
        if id <= LIMIT
            && let Some(m) = &self.0
        {
            let title = if m.path == "host" { 0 } else { frame };
            writeln!(
                out,
                "{id},{returned},{title},{},{},{},{},{},{},{}",
                m.path, m.guest, m.enqueue, m.consume, m.host, m.dxgi, m.fallbacks
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correlates_the_return_tick_and_preserves_unknown_ticks_and_the_row_bound() {
        let token = Phases(Some(Box::new(Marks {
            path: "queued",
            queue: 7,
            worker: None,
            guest: 11,
            enqueue: 13,
            consume: 40,
            host: -1,
            dxgi: 91,
            fallbacks: 0,
        })));
        let mut out = Vec::new();
        let token = token.fallback();
        token.write(&mut out, LIMIT, 103, 8).unwrap();
        token.write(&mut out, LIMIT + 1, 112, 9).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "65536,103,8,queued,11,13,40,-1,91,1\n"
        );
    }
}
