//! The highest numbered file is active. Rotation atomically creates the next
//! number, so a crash never leaves a half-renamed archive.

#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "the file writer owns its descriptors and performs synchronous I/O on its dedicated \
              thread"
)]

use std::{
    collections::VecDeque,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

pub(super) struct Storage {
    dir: PathBuf,
    lock: File,
    maximum: u64,
    total: u64,
    files: Option<Files>,
}

struct Files {
    active: File,
    number: u64,
    size: u64,
    archives: VecDeque<(u64, u64)>,
    archive_bytes: u128,
}

fn file_name(number: u64) -> String {
    format!("events-{number:020}.jsonl")
}

fn parse_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("events-")?.strip_suffix(".jsonl")?;
    (digits.len() == 20 && digits.bytes().all(|c| c.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

fn is_managed_file(meta: &Metadata) -> bool {
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() == 1
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 == 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(any(unix, windows)))]
    true
}

fn managed_size(file: &File) -> io::Result<Option<u64>> {
    let meta = file.metadata()?;
    if !is_managed_file(&meta) {
        return Ok(None);
    }
    #[cfg(windows)]
    if winapi_util::file::information(file)?.number_of_links() != 1 {
        return Ok(None);
    }
    Ok(Some(meta.len()))
}

fn managed_path_size(path: &Path) -> io::Result<Option<u64>> {
    let meta = fs::symlink_metadata(path)?;
    if !is_managed_file(&meta) {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // NTFS hard links do not have FILE_ATTRIBUTE_REPARSE_POINT. Query the
        // opened object with attribute-only access, including read-only archives.
        let file = options().access_mode(0x80).open(path)?; // FILE_READ_ATTRIBUTES
        managed_size(&file)
    }
    #[cfg(not(windows))]
    Ok(Some(meta.len()))
}

fn options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    opts
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    match created {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path)?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(io::Error::other("log path contains a reparse point"));
                }
            }
            if meta.is_dir() {
                Ok(())
            } else {
                Err(io::Error::other(
                    "log path must be a directory, without symbolic links",
                ))
            }
        }
        Err(e) => Err(e),
    }
}

impl Storage {
    pub(super) fn open(base: &Path, instance: &str, maximum: u64, total: u64) -> Result<Self> {
        let mut dir = base.to_owned();
        for name in ["storage", "logs", "bounded", instance] {
            dir.push(name);
            ensure_directory(&dir)
                .with_context(|| format!("check bounded file directory {}", dir.display()))?;
        }
        let lock = options()
            .create(true)
            .truncate(false)
            .open(dir.join("writer.lock"))
            .context("cannot open bounded file lock; check directory permissions")?;
        ensure!(
            managed_size(&lock)?.is_some(),
            "bounded file lock must be a regular file"
        );
        lock.try_lock().context(
            "cannot lock bounded file directory; use a distinct APP_LOG_FILE_INSTANCE per serving \
             process",
        )?;
        let files = Files::recover(&dir, maximum, total).with_context(|| {
            format!(
                "cannot recover bounded files in {}; check quota, free space and permissions",
                dir.display()
            )
        })?;
        Ok(Self {
            dir,
            lock,
            maximum,
            total,
            files: Some(files),
        })
    }

    pub(super) fn append(&mut self, line: &[u8]) -> io::Result<()> {
        self.append_with(line, Write::write_all)
    }

    fn append_with(
        &mut self,
        line: &[u8],
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.files.is_none() {
            self.files = Some(Files::recover(&self.dir, self.maximum, self.total)?);
        }
        let files = self
            .files
            .as_mut()
            .ok_or_else(|| io::Error::other("recovery incomplete"))?;
        let result = files
            .prepare(&self.dir, self.maximum, self.total, line.len() as u64)
            .and_then(|()| write(&mut files.active, line));
        match result {
            Ok(()) => files.size += line.len() as u64,
            Err(_) => {
                // No further write may use cached lengths after a short write,
                // failed unlink, or interrupted rotation.
                self.files = None;
            }
        }
        result
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        // Close active descriptors first. An explicit unlock also prevents a
        // concurrently spawning child from briefly retaining the lock across fork.
        drop(self.files.take());
        let _ = self.lock.unlock();
    }
}

impl Files {
    fn recover(dir: &Path, maximum: u64, total: u64) -> io::Result<Self> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let Some(number) = entry.file_name().to_str().and_then(parse_number) else {
                continue;
            };
            if let Some(size) = managed_path_size(&entry.path())? {
                entries.push((number, size));
            }
        }
        entries.sort_unstable_by_key(|&(number, _)| number);
        let (mut active, number) = if let Some((number, _)) = entries.pop() {
            let file = options().open(dir.join(file_name(number)))?;
            if managed_size(&file)?.is_none() {
                return Err(io::Error::other("invalid active bounded file"));
            }
            (file, number)
        } else {
            Self::create_next(dir, 0)?
        };
        let size = repair_tail(&mut active)?;
        let mut files = Self {
            active,
            number,
            size,
            archive_bytes: entries.iter().map(|&(_, size)| u128::from(size)).sum(),
            archives: entries.into(),
        };
        if files.size > maximum {
            files.rotate(dir)?;
        }
        files.prune(dir, total, 0)?;
        Ok(files)
    }

    fn create_next(dir: &Path, after: u64) -> io::Result<(File, u64)> {
        let mut n = after;
        loop {
            n = n
                .checked_add(1)
                .ok_or_else(|| io::Error::other("bounded file sequence exhausted"))?;
            match options().create_new(true).open(dir.join(file_name(n))) {
                Ok(file) => return Ok((file, n)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn rotate(&mut self, dir: &Path) -> io::Result<()> {
        let (next, number) = Self::create_next(dir, self.number)?;
        self.archives.push_back((self.number, self.size));
        self.archive_bytes += u128::from(self.size);
        self.active = next;
        self.size = 0;
        self.number = number;
        Ok(())
    }

    fn prepare(&mut self, dir: &Path, maximum: u64, total: u64, incoming: u64) -> io::Result<()> {
        if managed_size(&self.active)? != Some(self.size) {
            return Err(io::Error::other(
                "active bounded file changed; recover before appending",
            ));
        }
        if incoming > maximum {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        if self.size > maximum - incoming {
            self.rotate(dir)?;
        }
        self.prune(dir, total, incoming)
    }

    fn prune(&mut self, dir: &Path, total: u64, incoming: u64) -> io::Result<()> {
        let active_bytes = u128::from(self.size) + u128::from(incoming);
        while self.archive_bytes + active_bytes > u128::from(total) {
            let &(number, size) = self
                .archives
                .front()
                .ok_or_else(|| io::Error::other("cannot satisfy bounded file quota"))?;
            let path = dir.join(file_name(number));
            if managed_path_size(&path)? != Some(size) {
                return Err(io::Error::other("archive is no longer a regular file"));
            }
            fs::remove_file(path)?;
            self.archives.pop_front();
            self.archive_bytes -= u128::from(size);
        }
        Ok(())
    }
}

// Search backwards in fixed-size blocks even if a previous process left a
// large incomplete tail. A committed JSONL record always ends in a newline.
fn repair_tail(file: &mut File) -> io::Result<u64> {
    let original = file.metadata()?.len();
    let mut end = original;
    let mut chunk = [0; 4096];
    while end > 0 {
        let size = usize::try_from(end.min(chunk.len() as u64)).unwrap_or(0);
        let start = end - size as u64;
        file.seek(SeekFrom::Start(start))?;
        let block = chunk
            .get_mut(..size)
            .ok_or_else(|| io::Error::other("invalid repair block"))?;
        file.read_exact(block)?;
        if let Some(newline) = block.iter().rposition(|&b| b == b'\n') {
            end = start + newline as u64 + 1;
            break;
        }
        end = start;
    }
    if original != end {
        file.set_len(end)?;
    }
    file.seek(SeekFrom::Start(end))?;
    Ok(end)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tempfile::tempdir;

    use super::*;

    fn files(dir: &Path) -> Result<Vec<(String, Vec<u8>)>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_str().and_then(parse_number).is_some() {
                let bytes = fs::read(entry.path())?;
                for line in bytes.split_inclusive(|b| *b == b'\n') {
                    assert_eq!(line.last(), Some(&b'\n'));
                    serde_json::from_slice::<Value>(line)?;
                }
                found.push((name.to_string_lossy().into_owned(), bytes));
            }
        }
        found.sort_unstable();
        Ok(found)
    }

    #[test]
    fn exact_limit_crosses_midnight_and_rotates_only_on_overflow() -> Result<()> {
        let tmp = tempdir()?;
        let first = b"{\"timestamp\":\"2026-12-08T23:59:59Z\"}\n";
        let second = b"{\"timestamp\":\"2026-12-09T00:00:00Z\"}\n";
        let maximum = (first.len() + second.len()) as u64;
        let mut store = Storage::open(tmp.path(), "clock", maximum, 2 * maximum)?;
        store.append(first)?;
        store.append(second)?;
        assert_eq!(
            files(&store.dir)?,
            vec![(file_name(1), [first.as_slice(), second.as_slice()].concat())]
        );
        store.append(b"0\n")?;
        assert_eq!(files(&store.dir)?.len(), 2);

        // A valid pair of records one byte over the limit must rotate too.
        let mut store = Storage::open(tmp.path(), "over", maximum - 1, 2 * maximum)?;
        store.append(first)?;
        store.append(second)?;
        assert_eq!(
            files(&store.dir)?,
            vec![
                (file_name(1), first.to_vec()),
                (file_name(2), second.to_vec())
            ]
        );
        Ok(())
    }

    #[test]
    fn partial_write_then_recovery_recomputes_size_before_next_record() -> Result<()> {
        let tmp = tempdir()?;
        let mut store = Storage::open(tmp.path(), "partial", 12, 12)?;
        store.append(b"{\"a\":1}\n")?;
        let interrupted = store.append_with(b"[1]\n", |file, _| {
            file.write_all(b"[1")?;
            Err(io::Error::from(io::ErrorKind::StorageFull))
        });
        assert!(interrupted.is_err());
        store.append(b"[2]\n")?;
        assert_eq!(
            files(&store.dir)?,
            vec![(file_name(1), b"{\"a\":1}\n[2]\n".to_vec())]
        );
        store.append(b"[3]\n")?;
        assert_eq!(files(&store.dir)?, vec![(file_name(2), b"[3]\n".to_vec())]);
        Ok(())
    }

    #[test]
    fn restart_with_lower_quota_seals_active_and_prunes_oldest() -> Result<()> {
        let tmp = tempdir()?;
        let mut store = Storage::open(tmp.path(), "smaller", 12, 36)?;
        for _ in 0..9 {
            store.append(b"[1]\n")?;
        }
        drop(store);
        let mut store = Storage::open(tmp.path(), "smaller", 8, 18)?;
        assert_eq!(
            files(&store.dir)?,
            vec![(file_name(3), b"[1]\n".repeat(3)), (file_name(4), vec![])]
        );
        store.append(b"[2]\n")?;
        store.append(b"[3]\n")?;
        assert_eq!(
            files(&store.dir)?,
            vec![(file_name(4), b"[2]\n[3]\n".to_vec())]
        );
        Ok(())
    }

    #[test]
    fn hard_link_added_while_active_is_never_appended_or_repaired() -> Result<()> {
        let tmp = tempdir()?;
        let mut store = Storage::open(tmp.path(), "links", 5, 8)?;
        store.append(b"[]\n")?;
        let outside = tmp.path().join("foreign");
        fs::hard_link(store.dir.join(file_name(1)), &outside)?;
        assert!(store.append(b"0\n").is_err());
        store.append(b"1\n")?;
        assert_eq!(fs::read(&outside)?, b"[]\n");

        // Restart with a higher numbered hard link whose tail is incomplete.
        let dir = store.dir.clone();
        drop(store);
        fs::write(&outside, b"leave this tail alone")?;
        fs::hard_link(&outside, dir.join(file_name(30)))?;
        let mut store = Storage::open(tmp.path(), "links", 5, 8)?;
        for _ in 0..4 {
            store.append(b"[]\n")?;
        }
        assert_eq!(fs::read(&outside)?, b"leave this tail alone");
        assert_eq!(fs::read(dir.join(file_name(30)))?, b"leave this tail alone");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn skips_links_and_foreign_names_during_recovery_and_pruning() -> Result<()> {
        use std::os::unix::fs::symlink;

        let tmp = tempdir()?;
        let store = Storage::open(tmp.path(), "links", 5, 8)?;
        let dir = store.dir.clone();
        drop(store);
        let foreign = tmp.path().join("unrelated");
        fs::write(&foreign, b"preserve")?;
        symlink(&foreign, dir.join(file_name(2)))?;
        fs::hard_link(&foreign, dir.join(file_name(3)))?;
        fs::write(dir.join("events-4.jsonl"), b"manual")?;
        let mut store = Storage::open(tmp.path(), "links", 5, 8)?;
        for _ in 0..4 {
            store.append(b"[1]\n")?;
        }
        assert_eq!(fs::read(&foreign)?, b"preserve");
        assert_eq!(fs::read(dir.join("events-4.jsonl"))?, b"manual");
        assert!(dir.join(file_name(2)).is_symlink());
        assert!(dir.join(file_name(3)).is_file());

        symlink(tmp.path(), tmp.path().join("storage/logs/bounded/bad"))?;
        assert!(Storage::open(tmp.path(), "bad", 5, 8).is_err());
        Ok(())
    }

    #[test]
    fn failed_archive_cleanup_never_appends_past_quota() -> Result<()> {
        let tmp = tempdir()?;
        let mut store = Storage::open(tmp.path(), "failure", 4, 4)?;
        store.append(b"[1]\n")?;
        // Simulate a failed unlink by replacing the archive entry with a directory.
        let path = store.dir.join(file_name(1));
        fs::rename(&path, store.dir.join("held.jsonl"))?;
        fs::create_dir(&path)?;
        assert!(store.append(b"[2]\n").is_err());
        assert_eq!(fs::read(store.dir.join(file_name(2)))?, b"");
        assert!(path.is_dir());
        store.append(b"[3]\n")?;
        assert_eq!(fs::read(store.dir.join(file_name(2)))?, b"[3]\n");
        Ok(())
    }
    #[test]
    fn stalled_process_exits_on_deadline_and_successor_repairs_tail() -> Result<()> {
        use std::{
            process::{Command, Stdio},
            sync::{Arc, mpsc},
            thread,
            time::{Duration, Instant},
        };

        use super::super::{Guard, Queue};

        const CHILD_DIR: &str = "BOUNDED_FILE_TEST_STALLED_CHILD_DIR";
        if let Some(root) = std::env::var_os(CHILD_DIR) {
            let mut store = Storage::open(Path::new(&root), "slow", 4096, 8192)?;
            store.append(b"{}\n")?;
            let queue = Arc::new(Queue::new(4096)?);
            queue.push(b"[12]\n".to_vec());
            let (ready, partial) = mpsc::channel();
            let guard = Guard::spawn(queue, move |queue| {
                if let Some(line) = queue.next() {
                    let _ = store.append_with(&line, |file, _| {
                        file.write_all(b"[1")?;
                        let _ = ready.send(());
                        loop {
                            thread::park();
                        }
                    });
                }
            })?;
            partial.recv_timeout(Duration::from_secs(5))?;
            if std::env::var_os("BOUNDED_FILE_TEST_BLOCK_STDERR").is_some() {
                let (started, locked) = mpsc::channel();
                thread::spawn(move || {
                    let mut err = io::stderr().lock();
                    let _ = started.send(());
                    let padding = [b'x'; 8192];
                    while err.write_all(&padding).is_ok() {}
                });
                locked.recv_timeout(Duration::from_secs(1))?;
                for _ in 0..1025 {
                    guard.queue.push(b"[]\n".to_vec());
                }
            }
            drop(guard);
            return Ok(());
        }

        for blocked_stderr in [false, true] {
            let tmp = tempdir()?;
            let mut command = Command::new(std::env::current_exe()?);
            if blocked_stderr {
                command.env("BOUNDED_FILE_TEST_BLOCK_STDERR", "1");
            }
            let mut child = command.args(["--exact", "bounded_file::storage::tests::stalled_process_exits_on_deadline_and_successor_repairs_tail", "--nocapture"])
            .env(CHILD_DIR, tmp.path())
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
            let start = Instant::now();
            while child.try_wait()?.is_none() {
                if start.elapsed() > Duration::from_secs(9) {
                    child.kill()?;
                    child.wait()?;
                    anyhow::bail!("file shutdown blocked past deadline");
                }
                thread::sleep(Duration::from_millis(20));
            }
            let output = child.wait_with_output()?;
            let diagnostics = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{diagnostics}");
            if !blocked_stderr {
                assert!(
                    diagnostics.contains("1 pending records may be lost"),
                    "{diagnostics}"
                );
            }
            let mut successor = Storage::open(tmp.path(), "slow", 4096, 8192)?;
            successor.append(b"[]\n")?;
            assert_eq!(
                files(&successor.dir)?,
                vec![(file_name(1), b"{}\n[]\n".to_vec())]
            );
        }
        Ok(())
    }
}
