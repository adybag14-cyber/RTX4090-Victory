//! First-use keys survive a title shutdown independently of native PSO serialization.
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

const FILE: &str = "early-pipelines.txt";
const MAX: usize = 100_000;
const CADENCE: Duration = Duration::from_millis(100);
type Key = [u8; 32];

fn key(bytes: &[u8]) -> Option<Key> {
    let key: Key = bytes.try_into().ok()?;
    key.iter().all(u8::is_ascii_hexdigit).then_some(key)
}

fn keys(bytes: &[u8]) -> impl Iterator<Item = Key> + '_ {
    bytes
        .split(|&b| b == b'\n')
        .filter_map(|line| key(line.strip_suffix(b"\r").unwrap_or(line)))
}

#[derive(Default)]
struct Demands {
    known: HashSet<Key>,
    pending: Vec<Key>,
    worker: Option<mpsc::SyncSender<()>>,
}

#[derive(Default)]
pub(super) struct EarlyKeys {
    path: OnceLock<PathBuf>,
    demands: Mutex<Demands>,
    disk: Mutex<Disk>,
}

impl EarlyKeys {
    pub(super) fn configure(self: &Arc<Self>, dir: &Path) {
        self.path.get_or_init(|| {
            let path = dir.join(FILE);
            let mut loaded: HashSet<Key> = match std::fs::read(&path) {
                Ok(bytes) => keys(&bytes).collect(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => HashSet::new(),
                Err(e) => {
                    tracing::warn!(error = %e, "first-use pipeline keys not loaded");
                    HashSet::new()
                }
            };
            let count = loaded.len();
            {
                let mut d = self.demands.lock().unwrap_or_else(|e| e.into_inner());
                loaded.extend(d.known.drain());
                d.known = loaded;
            }
            tracing::info!(target: "victory_gpu::pipeline::library", pipelines = count, "title pipelines to start early");
            path
        });
        let mut d = self.demands.lock().unwrap_or_else(|e| e.into_inner());
        self.start_worker(&mut d);
        if !d.pending.is_empty()
            && let Some(wake) = &d.worker
        {
            let _ = wake.try_send(());
        }
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        self.demands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .known
            .contains(key.as_bytes())
    }

    pub(super) fn len(&self) -> usize {
        self.demands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .known
            .len()
    }

    pub(super) fn note(self: &Arc<Self>, value: &str) {
        let Some(key) = key(value.as_bytes()) else {
            return;
        };
        let mut d = self.demands.lock().unwrap_or_else(|e| e.into_inner());
        let first = d.pending.is_empty();
        if d.known.len() < MAX && d.known.insert(key) {
            d.pending.push(key);
        }
        if !d.pending.is_empty() && (first || d.worker.is_none()) {
            if d.worker.is_none() && self.path.get().is_some() {
                self.start_worker(&mut d);
            }
            if let Some(wake) = &d.worker {
                let _ = wake.try_send(());
            }
        }
    }

    fn start_worker(self: &Arc<Self>, d: &mut Demands) {
        if d.worker.is_some() {
            return;
        }
        let (wake, requests) = mpsc::sync_channel(1);
        let ledger = Arc::downgrade(self);
        let started = std::thread::Builder::new().name("victory-first-use".into()).spawn(move || {
            while requests.recv().is_ok() {
                let mut reported = false;
                loop {
                    std::thread::sleep(CADENCE);
                    let Some(ledger) = ledger.upgrade() else { return };
                    match ledger.flush() {
                        Ok(()) => break,
                        Err(e) if !reported => {
                            tracing::warn!(error = %e, "first-use pipeline keys queued for retry");
                            reported = true;
                        }
                        Err(_) => {}
                    }
                }
            }
        });
        match started {
            Ok(_) => d.worker = Some(wake),
            Err(e) => tracing::warn!(error = %e, "first-use pipeline writer could not start"),
        }
    }

    pub(super) fn flush_on_exit(&self) -> io::Result<()> {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match self.flush() {
                Err(e)
                    if matches!(e.raw_os_error(), Some(32 | 33))
                        && std::time::Instant::now() < deadline =>
                {
                    // A concurrent appender holds the Windows sharing/byte-range lock.
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }

    fn flush(&self) -> io::Result<()> {
        self.flush_with(|file, bytes| {
            file.write_all(bytes)?;
            file.sync_data()
        })
    }

    fn flush_with(&self, write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>) -> io::Result<()> {
        let Some(path) = self.path.get() else {
            return Ok(());
        };
        // An orderly save waits for an in-progress background batch. Recording
        // threads only take demands, which is released before filesystem work.
        let mut disk = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        let batch = std::mem::take(
            &mut self
                .demands
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending,
        );
        if !batch.is_empty()
            && let Err(e) = disk.append(path, &batch, MAX, write)
        {
            self.demands
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending
                .extend(batch);
            return Err(e);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Disk {
    len: Option<u64>,
    written: HashSet<Key>,
    needs_lf: bool,
    torn_tail: usize,
}

impl Disk {
    fn append(
        &mut self,
        path: &Path,
        batch: &[Key],
        limit: usize,
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        std::fs::create_dir_all(path.parent().expect("cache directory"))?;
        // Concurrent processes may read this file, but a second writer must
        // retry after our append (and any rollback of a short write) finishes.
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
            .open(path)?;
        let len = file.metadata()?.len();
        if self.len != Some(len) {
            // First append, or another process wrote since our last batch.
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            self.written = keys(&bytes).collect();
            let tail = bytes.rsplit(|&b| b == b'\n').next().unwrap_or_default();
            // Process termination can leave part of the final fixed-width key.
            // A complete legacy key without a newline must remain intact.
            self.torn_tail = if tail.len() < 32 && tail.iter().all(u8::is_ascii_hexdigit) {
                tail.len()
            } else {
                0
            };
            self.needs_lf = !tail.is_empty() && self.torn_tail == 0;
            self.len = Some(len);
        }
        let mut bytes = Vec::new();
        // The exclusive writer handle covers both the on-disk count and
        // append. Another process may have consumed the remaining slots.
        for key in batch {
            if self.written.len() >= limit {
                break;
            }
            if !self.written.insert(*key) {
                continue;
            }
            if bytes.is_empty() && self.needs_lf {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(key);
            bytes.push(b'\n');
        }
        if bytes.is_empty() {
            return Ok(());
        }
        // The in-memory set already includes the selected keys. Reload it
        // from disk on retry if any seek, truncate or write fails.
        self.len = None;
        let start = len - self.torn_tail as u64;
        if start < len {
            file.set_len(start)?;
        }
        file.seek(SeekFrom::End(0))?;
        if let Err(e) = write(&mut file, &bytes) {
            file.set_len(start)?;
            return Err(e);
        }
        self.len = Some(start + bytes.len() as u64);
        self.torn_tail = 0;
        self.needs_lf = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    const LEGACY: &str = "0123456789abcdef0123456789abcdef";
    const FIRST: &str = "11111111111111111111111111111111";
    const SECOND: &str = "22222222222222222222222222222222";

    #[test]
    fn an_empty_run_preserves_the_prior_file_and_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(FILE);
        let original = format!("{LEGACY}\r\n{FIRST}");
        std::fs::write(&file, &original).unwrap();
        let ledger = Arc::<EarlyKeys>::default();
        ledger.configure(tmp.path());
        assert!(ledger.contains(LEGACY) && ledger.contains(FIRST));
        ledger.note(FIRST);
        ledger.flush_on_exit().unwrap();
        assert_eq!(std::fs::read(file).unwrap(), original.as_bytes());
        let unused = Arc::<EarlyKeys>::default();
        let missing = tmp.path().join("never-created");
        unused.configure(&missing);
        unused.flush_on_exit().unwrap();
        assert!(!missing.exists());
    }

    #[test]
    fn short_writes_restore_the_previous_boundary_and_retry_every_demand() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(FILE);
        std::fs::write(&path, LEGACY).unwrap();
        let ledger = Arc::<EarlyKeys>::default();
        // Demand before the directory is installed, so this test can inject
        // the first write error before a background worker takes the batch.
        ledger.note(FIRST);
        ledger.note(SECOND);
        ledger.path.set(path.clone()).unwrap();
        assert!(
            ledger
                .flush_with(|file, data| {
                    file.write_all(&data[..42])?;
                    Err(io::Error::other("injected short write"))
                })
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), LEGACY.as_bytes());
        ledger.flush_on_exit().unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{LEGACY}\n{FIRST}\n{SECOND}\n")
        );
    }

    #[test]
    fn a_torn_final_record_does_not_hide_the_next_complete_key() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(FILE);
        std::fs::write(&file, format!("{LEGACY}\nf00")).unwrap();
        let ledger = Arc::<EarlyKeys>::default();
        ledger.configure(tmp.path());
        ledger.note(FIRST);
        ledger.flush_on_exit().unwrap();
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            format!("{LEGACY}\n{FIRST}\n")
        );
    }

    #[test]
    fn the_file_limit_is_shared_across_writers_and_preserves_oversized_legacy_lists() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(FILE);
        let a = key(FIRST.as_bytes()).unwrap();
        let b = key(SECOND.as_bytes()).unwrap();
        let c = key(LEGACY.as_bytes()).unwrap();
        let write = |file: &mut File, data: &[u8]| file.write_all(data);
        let (mut first, mut second) = (Disk::default(), Disk::default());
        first.append(&path, &[a], 2, write).unwrap();
        second.append(&path, &[a], 2, write).unwrap();
        first.append(&path, &[a, b, c], 2, write).unwrap();
        second.append(&path, &[c], 2, write).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{FIRST}\n{SECOND}\n")
        );

        let legacy = format!("{LEGACY}\n{FIRST}\n{SECOND}");
        std::fs::write(&path, &legacy).unwrap();
        first
            .append(
                &path,
                &[key(b"33333333333333333333333333333333").unwrap()],
                2,
                write,
            )
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), legacy.as_bytes());
    }

    #[test]
    fn competing_writers_keep_unique_keys_and_retry_a_busy_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(FILE);
        std::fs::write(&file, LEGACY).unwrap();
        let a = Arc::<EarlyKeys>::default();
        let b = Arc::<EarlyKeys>::default();
        a.configure(tmp.path());
        b.configure(tmp.path());
        let busy = OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        std::thread::scope(|scope| {
            for i in 0..4 {
                let ledger = if i % 2 == 0 { &a } else { &b };
                scope.spawn(move || {
                    ledger.note(FIRST);
                    for n in 0..16 {
                        ledger.note(&format!("{:032x}", 16 * i + n));
                    }
                });
            }
        });
        assert!(a.flush().is_err() && b.flush().is_err());
        drop(busy);
        // Pending batches must reach disk even without another note or an
        // explicit save. The two writers race for the same file.
        let deadline = Instant::now() + Duration::from_secs(3);
        let bytes = loop {
            if let Ok(bytes) = std::fs::read(&file)
                && keys(&bytes).count() >= 66
            {
                break bytes;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        let all: Vec<_> = keys(&bytes).collect();
        assert_eq!(all.len(), 66);
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), 66);
        assert!(bytes.starts_with(LEGACY.as_bytes()));
    }

    #[test]
    #[ignore = "child process for live first-use persistence test"]
    fn recording_child() {
        let dir = PathBuf::from(std::env::var_os("VICTORY_TEST_FIRST_USE_DIR").unwrap());
        victory_core::logging::init("info");
        super::super::use_pipeline_cache(dir.clone());
        super::super::use_pipeline_cache(dir);
        assert!(super::super::wanted_early(LEGACY));
        super::super::note_used(FIRST);
        super::super::note_used(SECOND);
        println!("first use recorded");
        std::io::stdout().flush().unwrap();
        let mut end = String::new();
        std::io::stdin().read_line(&mut end).unwrap();
    }

    #[test]
    fn another_process_observes_demands_while_the_recorder_is_alive() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join(FILE);
        std::fs::write(&file, LEGACY).unwrap();
        let logs = tempfile::tempdir().unwrap();
        let log = logs.path().join("events.txt");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "pipeline::library::early_keys::tests::recording_child",
                "--nocapture",
            ])
            .env("VICTORY_TEST_FIRST_USE_DIR", temp.path())
            .env("VICTORY_LOG", "info")
            .env("VICTORY_LOG_FILE", &log)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
        assert!(
            reader
                .by_ref()
                .lines()
                .map_while(Result::ok)
                .any(|line| line.contains("first use recorded"))
        );
        let started = Instant::now();
        let expected = format!("{LEGACY}\n{FIRST}\n{SECOND}\n");
        loop {
            if std::fs::read(&file).is_ok_and(|bytes| bytes == expected.as_bytes()) {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "first-use keys did not reach disk"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        eprintln!(
            "observed both first-use keys after {:?} while recorder was alive",
            started.elapsed()
        );
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        let events = std::fs::read_to_string(log).unwrap();
        let loaded: Vec<_> = events
            .lines()
            .filter(|line| line.contains("title pipelines to start early"))
            .collect();
        assert_eq!(loaded.len(), 1);
        assert!(
            loaded[0].contains(" INFO ")
                && loaded[0].ends_with(
                    "victory_gpu::pipeline::library: title pipelines to start early pipelines=1"
                ),
            "{loaded:?}"
        );
    }
}
