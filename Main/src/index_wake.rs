//! Wake Main after an Indexer commit. Only the worker validates chain evidence.
use crate::{
    indexer::{IndexerReader, ProjectionVersion},
    runtime::Dispatcher,
};
use std::{
    path::Path,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

struct Watch {
    observed: ProjectionVersion,
    catching_up: bool,
    until: Instant,
}

impl Watch {
    fn changed(&self, current: &ProjectionVersion) -> bool {
        !self.observed.same_jobs(current)
            || (self.catching_up && self.observed.cursor != current.cursor)
    }
}

#[derive(Default)]
struct State {
    watch: Option<Arc<Watch>>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
}

pub(crate) struct IndexWake(Arc<Shared>);

impl IndexWake {
    pub(crate) fn new(path: &Path) -> std::io::Result<Self> {
        let path = path.to_owned();
        let shared = Arc::new(Shared::default());
        let background = shared.clone();
        let dispatcher = Dispatcher::current();
        thread::Builder::new()
            .name("index-wake".into())
            .spawn(move || background.run(&path, dispatcher))?;
        Ok(Self(shared))
    }

    /// Compare against the snapshot from the worker step, including commits
    /// that happened before arm(). Each request replaces the previous watch.
    pub(crate) fn arm(&self, observed: Option<&ProjectionVersion>, catching_up: bool) {
        let mut state = self.0.state.lock().unwrap();
        state.watch = observed.map(|version| {
            Arc::new(Watch {
                observed: version.clone(),
                catching_up,
                until: Instant::now() + Duration::from_millis(250),
            })
        });
        self.0.ready.notify_one();
    }
}

impl Drop for IndexWake {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().closed = true;
        self.0.ready.notify_one();
    }
}

impl Shared {
    fn run(&self, path: &Path, dispatcher: Dispatcher) {
        let mut reader = None;
        let mut state = self.state.lock().unwrap();
        while !state.closed {
            if state.watch.is_none() {
                state = self.ready.wait(state).unwrap();
                continue;
            }
            drop(state);
            // Register before the first snapshot so a concurrent commit is
            // either already visible or has left a notification in the queue.
            let mut wal = WalSignal::open(path).ok();
            let mut after_write = false;
            if reader.is_none() {
                reader = IndexerReader::open(path).ok();
            }
            loop {
                let watch = {
                    let mut state = self.state.lock().unwrap();
                    let Some(watch) = state.watch.clone() else {
                        break;
                    };
                    if state.closed || Instant::now() >= watch.until {
                        state.watch = None;
                        break;
                    }
                    watch
                };
                // No SQL, filesystem access or poll under the dispatch lock.
                let current = reader.as_mut().and_then(|db| db.version().ok());
                let mut state = self.state.lock().unwrap();
                if state.closed
                    || !state
                        .watch
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &watch))
                {
                    continue;
                }
                let Some(current) = current else {
                    state.watch = None;
                    drop(state);
                    reader = None;
                    break;
                };
                let now = Instant::now();
                if watch.changed(&current) || now >= watch.until {
                    state.watch = None;
                    if now < watch.until {
                        dispatcher.notify();
                    }
                    break;
                }
                drop(state);
                // WAL writes may precede commit. Always resample on a bounded
                // timeout, including on filesystems without notifications.
                // Recheck once soon after an early write signal. Further
                // writes always trigger a snapshot immediately.
                let interval = if after_write {
                    2
                } else if watch.catching_up {
                    10
                } else {
                    25
                };
                let wait = (watch.until - now).min(Duration::from_millis(interval));
                if let Some(signal) = &wal {
                    match signal.wait(wait) {
                        Ok(written) => {
                            after_write = written;
                            continue;
                        }
                        Err(_) => {
                            wal = None;
                            after_write = false;
                        }
                    }
                }
                thread::sleep(wait);
            }
            drop(wal);
            state = self.state.lock().unwrap();
        }
    }
}

#[cfg(target_os = "linux")]
struct WalSignal(rustix::fd::OwnedFd);

#[cfg(target_os = "linux")]
impl WalSignal {
    fn open(path: &Path) -> std::io::Result<Self> {
        use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        inotify::add_watch(&fd, Path::new(&wal), WatchFlags::MODIFY)?;
        Ok(Self(fd))
    }

    fn wait(&self, timeout: Duration) -> std::io::Result<bool> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let mut events = [PollFd::new(&self.0, PollFlags::IN)];
        let timeout = Timespec::try_from(timeout).expect("bounded Indexer wait");
        if poll(&mut events, Some(&timeout))? == 0 {
            return Ok(false);
        }
        // Only this one WAL inode is watched. All events are hints.
        if rustix::io::read(&self.0, &mut [0u8; 1024][..])? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(true)
    }
}

#[cfg(not(target_os = "linux"))]
struct WalSignal;

#[cfg(not(target_os = "linux"))]
impl WalSignal {
    fn open(_: &Path) -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn wait(&self, _: Duration) -> std::io::Result<bool> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{indexer::IndexerReader, runtime::wait_or_stop};
    use rusqlite::Connection;
    use std::{sync::atomic::AtomicBool, time::Instant};

    struct Fixture {
        writer: Connection,
        observed: ProjectionVersion,
        wake: IndexWake,
        _dir: tempfile::TempDir,
    }

    fn fixture() -> anyhow::Result<Fixture> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("jobs.sqlite");
        let writer = Connection::open(&path)?;
        writer.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT);
             INSERT INTO meta VALUES('schema_version','1'),('jobs_revision','4');",
        )?;
        writer.execute("INSERT INTO meta VALUES('cursor',?1)", ["aa".repeat(32)])?;
        Ok(Fixture {
            writer,
            observed: IndexerReader::open(&path)?.version()?,
            wake: IndexWake::new(&path)?,
            _dir: dir,
        })
    }

    fn expect_wake() {
        let start = Instant::now();
        wait_or_stop(&AtomicBool::new(false), Duration::from_millis(650));
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "missed commit"
        );
    }

    fn expect_quiet() {
        let start = Instant::now();
        wait_or_stop(&AtomicBool::new(false), Duration::from_millis(65));
        assert!(
            start.elapsed() >= Duration::from_millis(60),
            "unexpected wake"
        );
    }

    #[test]
    fn commit_between_step_and_arm_wakes_main() -> anyhow::Result<()> {
        let f = fixture()?;
        f.writer
            .execute("UPDATE meta SET value='5' WHERE key='jobs_revision'", [])?;
        f.wake.arm(Some(&f.observed), false);
        expect_wake();
        expect_quiet();
        Ok(())
    }

    #[test]
    fn revision_is_visible_only_after_commit() -> anyhow::Result<()> {
        let mut f = fixture()?;
        let tx = f.writer.transaction()?;
        tx.execute("UPDATE meta SET value='5' WHERE key='jobs_revision'", [])?;
        f.wake.arm(Some(&f.observed), false);
        expect_quiet();
        tx.commit()?;
        expect_wake();
        Ok(())
    }

    #[test]
    fn cursor_only_matters_while_catching_up() -> anyhow::Result<()> {
        let f = fixture()?;
        f.writer.execute(
            "UPDATE meta SET value=?1 WHERE key='cursor'",
            ["bb".repeat(32)],
        )?;
        f.wake.arm(Some(&f.observed), false);
        expect_quiet();
        f.wake.arm(Some(&f.observed), true);
        expect_wake();
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wal_notification_observes_write() -> anyhow::Result<()> {
        let f = fixture()?;
        let path = f._dir.path().join("jobs.sqlite");
        let signal = WalSignal::open(&path)?;
        f.writer
            .execute("UPDATE meta SET value='5' WHERE key='jobs_revision'", [])?;
        let event = signal.wait(Duration::from_millis(300))?;
        assert!(event);
        Ok(())
    }

    #[test]
    fn replaced_watch_ignores_old_cursor() -> anyhow::Result<()> {
        let f = fixture()?;
        f.wake.arm(Some(&f.observed), true);
        f.wake.arm(Some(&f.observed), false);
        f.writer.execute(
            "UPDATE meta SET value=?1 WHERE key='cursor'",
            ["bb".repeat(32)],
        )?;
        expect_quiet();
        f.writer
            .execute("UPDATE meta SET value='5' WHERE key='jobs_revision'", [])?;
        expect_wake();
        Ok(())
    }

    #[test]
    fn fallback_observes_commits_without_wal() -> anyhow::Result<()> {
        let f = fixture()?;
        f.writer.execute_batch("PRAGMA journal_mode=DELETE;")?;
        assert!(!f._dir.path().join("jobs.sqlite-wal").exists());
        f.wake.arm(Some(&f.observed), false);
        expect_quiet();
        f.writer
            .execute("UPDATE meta SET value='5' WHERE key='jobs_revision'", [])?;
        expect_wake();
        Ok(())
    }

    #[test]
    fn cancellation_disarms_pending_watch() -> anyhow::Result<()> {
        let f = fixture()?;
        f.wake.arm(Some(&f.observed), true);
        expect_quiet();
        f.wake.arm(None, false);
        f.writer
            .execute("UPDATE meta SET value='5' WHERE key='jobs_revision'", [])?;
        expect_quiet();
        Ok(())
    }

    #[test]
    fn an_expired_watch_does_not_wake_idle_main() -> anyhow::Result<()> {
        let f = fixture()?;
        f.wake.arm(Some(&f.observed), false);
        std::thread::sleep(Duration::from_millis(310));
        f.writer
            .execute("UPDATE meta SET value='5' WHERE key='jobs_revision'", [])?;
        expect_quiet();
        Ok(())
    }
}
