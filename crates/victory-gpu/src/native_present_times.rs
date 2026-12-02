//! Optional QPC timestamps for successful host presents of title frames.

mod phases;
pub(crate) mod worker;
pub(crate) use phases::Phases;

use std::fs::OpenOptions;
use std::io::{self, BufWriter, Write};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

const FILE_NAME: &str = "nvidia-native-presents.txt";
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);

enum Entry {
    Present(u64, i64, u64, Phases),
    Finish { done: SyncSender<()>, last_id: u64, lost: bool },
}

struct Recorder {
    writer: SyncSender<Entry>,
    present: AtomicU64,
    phases: bool,
    worker: bool,
    previous_return: AtomicI64,
    lost: AtomicBool,
}

static RECORDER: OnceLock<Recorder> = OnceLock::new();

/// Keeps the recording open during title execution and flushes it on return.
pub struct Recording;

/// Start logging only when explicitly requested in a fresh working directory.
pub fn start() -> io::Result<Option<Recording>> {
    if std::env::var_os("VICTORY_NATIVE_PRESENT_TIMES").is_none_or(|value| value != "1") {
        return Ok(None);
    }
    let mut out = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(FILE_NAME)?);
    writeln!(out, "present,qpc_ticks")?;
    out.flush()?;
    let phase_file = phases::open().unwrap_or_else(|error| {
        tracing::warn!(%error, "native present phase file could not be opened");
        None
    });
    let phases = phase_file.is_some();
    let worker_file = if phases {
        worker::open().unwrap_or_else(|error| {
            tracing::warn!(%error, "native present worker file could not be opened");
            None
        })
    } else {
        None
    };
    let worker = worker_file.is_some();
    let (writer, reader) = sync_channel(1024);
    std::thread::Builder::new()
        .name("victory-present-times".into())
        .spawn(move || {
            if let Err(error) = write_rows(out, phase_file, worker_file, reader) {
                tracing::warn!(%error, "native present timing file could not be written");
            }
        })?;
    RECORDER
        .set(Recorder {
            writer,
            phases,
            worker,
            previous_return: AtomicI64::new(-1),
            present: AtomicU64::new(0),
            lost: AtomicBool::new(false),
        })
        .map_err(|_| io::Error::other("native present timing is already running"))?;
    if worker {
        worker::enable();
    }
    Ok(Some(Recording))
}

fn counter() -> Option<i64> {
    let mut ticks = 0;
    // SAFETY: QPC writes one i64 to a valid pointer.
    let valid =
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) }
            != 0;
    valid.then_some(ticks)
}

/// Sample the same clock for a correlated event only during an opted-in recording.
pub fn recording_tick() -> Option<i64> {
    RECORDER.get().and_then(|_| counter())
}

/// The same QPC frequency for numeric observations correlated with this recording.
/// No device or GPU work is performed.
pub fn recording_frequency() -> Option<u64> {
    RECORDER.get()?;
    frequency()
}

fn frequency() -> Option<u64> {
    static FREQUENCY: OnceLock<Option<u64>> = OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let mut frequency = 0;
        // SAFETY: QPF writes one i64 to a valid pointer.
        let valid = unsafe {
            windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency)
        } != 0;
        (valid && frequency > 0).then_some(frequency as u64)
    })
}

/// Called with the presenter lock held, so timestamps are in present order.
pub(crate) fn presented(frame: u64, mut phases: Phases) {
    let Some(recorder) = RECORDER.get() else {
        return;
    };
    let number = recorder.present.fetch_add(1, Ordering::Relaxed) + 1;
    let returned = counter();
    if recorder.worker && number <= phases::LIMIT {
        // The presenter lock serializes the actual native return sequence, including direct presents.
        let previous = recorder
            .previous_return
            .swap(returned.unwrap_or(-1), Ordering::Relaxed);
        if let Some(tick) = returned {
            phases.capture_worker(previous, tick);
        }
        if number == phases::LIMIT {
            worker::disable();
        }
    }
    let sent = returned.is_some_and(|tick| {
        recorder
            .writer
            .try_send(Entry::Present(number, tick, frame, phases))
            .is_ok()
    });
    if !sent && !recorder.lost.swap(true, Ordering::Relaxed) {
        tracing::warn!("a native present timing sample was lost");
    }
}

fn phase_write<W: Write>(out: &mut Option<W>, write: impl FnOnce(&mut W) -> io::Result<()>) {
    if let Some(file) = out
        && let Err(error) = write(file)
    {
        tracing::warn!(%error, "native present companion recording stopped");
        *out = None;
    }
}

fn write_rows(
    mut out: impl Write,
    mut phase_file: Option<impl Write>,
    mut worker_file: Option<impl Write>,
    reader: Receiver<Entry>,
) -> io::Result<()> {
    let mut flushed = Instant::now();
    let mut pending = false;
    let mut last_written = None;
    loop {
        match reader.recv_timeout(FLUSH_INTERVAL.saturating_sub(flushed.elapsed())) {
            Ok(Entry::Present(number, ticks, frame, phases)) => {
                writeln!(out, "{number},{ticks}")?;
                phase_write(&mut phase_file, |f| phases.write(f, number, ticks, frame));
                phase_write(&mut worker_file, |f| {
                    phases.write_worker(f, number, ticks, frame, last_written)
                });
                last_written = Some((number, ticks));
                pending = true;
            }
            Ok(Entry::Finish { done, last_id, lost }) => {
                out.flush()?;
                phase_write(&mut phase_file, |f| {
                    writeln!(f, "#end,{last_id},{}", u8::from(lost))?;
                    f.flush()
                });
                phase_write(&mut worker_file, |f| {
                    writeln!(f, "#end,{last_id},{}", u8::from(lost))?;
                    f.flush()
                });
                let _ = done.send(());
                return Ok(());
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                phase_write(&mut phase_file, Write::flush);
                phase_write(&mut worker_file, Write::flush);
                return out.flush();
            }
        }
        if flushed.elapsed() >= FLUSH_INTERVAL {
            if pending {
                out.flush()?;
                phase_write(&mut phase_file, Write::flush);
                phase_write(&mut worker_file, Write::flush);
                pending = false;
            }
            flushed = Instant::now();
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(recorder) = RECORDER.get() {
            if recorder.worker {
                worker::disable();
            }
            let (done, ack) = sync_channel(1);
            let finish = Entry::Finish {
                done,
                last_id: recorder.present.load(Ordering::Relaxed),
                lost: recorder.lost.load(Ordering::Relaxed),
            };
            if recorder.writer.try_send(finish).is_ok() {
                let _ = ack.recv_timeout(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_present_rows_preserve_sample_gaps_and_flush_on_finish() {
        let (writer, reader) = sync_channel(3);
        let (done, ack) = sync_channel(1);
        writer
            .send(Entry::Present(1, 300, 9, Phases::host_only()))
            .unwrap();
        writer
            .send(Entry::Present(3, 500, 11, Phases::host_only()))
            .unwrap();
        writer
            .send(Entry::Finish {
                done,
                last_id: 3,
                lost: true,
            })
            .unwrap();
        let mut out = Vec::new();
        let mut companion = Vec::new();
        write_rows(&mut out, Some(&mut companion), None::<Vec<u8>>, reader).unwrap();
        assert!(companion.ends_with(b"#end,3,1\n"));
        assert_eq!(out, b"1,300\n3,500\n");
        assert!(ack.try_recv().is_ok());
    }

    #[test]
    fn opted_in_worker_trace_joins_the_real_native_writer() {
        // Process-local singletons also serve unrelated tests. Give this
        // recording its own working directory, writer and real QPC clock.
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "native_present_times::tests::record_worker_fixture",
                "--ignored",
                "--test-threads=1",
            ])
            .current_dir(dir.path())
            .env("VICTORY_NATIVE_PRESENT_TIMES", "1")
            .env("VICTORY_NATIVE_PRESENT_PHASES", "1")
            .env("VICTORY_NATIVE_PRESENT_WORKER", "1")
            .status()
            .unwrap();
        assert!(status.success());
        let rows =
            std::fs::read_to_string(dir.path().join("nvidia-native-present-worker.csv")).unwrap();
        let records: Vec<_> = rows
            .lines()
            .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()))
            .collect();
        assert_eq!(records.len(), 2);
        let fields: Vec<_> = records[1].split(',').collect();
        assert_eq!((fields[0], fields[2], fields[6]), ("2", "102", "ok"));
        let lo = fields[3]
            .parse::<i64>()
            .unwrap()
            .max(fields[4].parse().unwrap());
        let hi = fields[5].parse::<i64>().unwrap();
        assert_eq!(
            fields[7..21]
                .iter()
                .map(|s| s.parse::<i64>().unwrap())
                .sum::<i64>(),
            hi - lo
        );
        assert!(fields[7].parse::<i64>().unwrap() > 0);
        assert_eq!(&fields[21..27], &["0","1","0","0","0","1"]);
        assert_eq!(fields[27], fields[13]);
        assert!(rows.ends_with("#end,2,0\n"));
    }

    #[test]
    #[ignore = "child process of opted_in_worker_trace_joins_the_real_native_writer"]
    fn record_worker_fixture() {
        let _recording = start().unwrap().unwrap();
        worker::start_owner();
        for frame in [101, 102] {
            let mut token = Phases::guest();
            token.enqueued(7);
            {
                let _run = worker::enter(worker::Activity::Run(7));
                std::thread::sleep(Duration::from_millis(1));
            }
            worker::stalled([Some(worker::Gate::Lists), None].into_iter());
            let lock=std::sync::Mutex::new(());
            let ready=std::sync::Condvar::new();
            let park=worker::park(false);
            let (_held, result)=ready.wait_timeout_while(lock.lock().unwrap(), Duration::from_millis(1), |_| true).unwrap();
            park.finish_park(result.timed_out());
            token.consumed();
            token.preparing();
            token.calling_dxgi();
            presented(frame, token);
        }
    }
}
