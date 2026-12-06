//! Per-window, private crash snapshots. Never overwrite an original document.
use crate::{edit::same_snapshot, AppWindow};
use slint::{ComponentHandle, SharedString};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const SNAPSHOT: &str = "unsaved.txt";
// The document path the snapshot belongs to; empty for an untitled document.
const DOCUMENT: &str = "document-path";
// Rewriting and syncing a large document every two seconds keeps the disk busy.
const LARGE_SNAPSHOT: usize = 8 * 1024 * 1024;
const LARGE_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(20);

fn lock(path: &Path, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    if create {
        options.create_new(true);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(file)
}

fn write_atomic(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(directory.join(name))
        .map_err(|error| error.error)?;
    Ok(())
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn snapshot(directory: &Path, content: Option<(&str, &str)>) -> io::Result<()> {
    if let Some((text, document)) = content {
        // Write the owner first, so a snapshot never belongs to an older path.
        write_atomic(directory, DOCUMENT, document.as_bytes())?;
        write_atomic(directory, SNAPSHOT, text.as_bytes())?;
    } else {
        remove(&directory.join(SNAPSHOT))?;
        remove(&directory.join(DOCUMENT))?;
    }
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
}

struct Recovered {
    path: PathBuf,
    guard: File,
    text: SharedString,
    /// The document path the snapshot was taken for; empty for an untitled one.
    owner: String,
}

/// Picks the newest orphaned snapshot. An untitled launch accepts any snapshot;
/// a launch with a file only accepts snapshots taken for that same path.
/// Abandoned sessions that never wrote a snapshot are removed.
fn recover(directory: &Path, document: &str) -> Option<Recovered> {
    let entries = fs::read_dir(directory).ok()?;
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().ok().is_some_and(|kind| kind.is_dir())
            || !entry.file_name().to_string_lossy().starts_with("session-")
        {
            continue;
        }
        let path = entry.path();
        let Ok(file) = lock(&path.join("lock"), false) else {
            continue; // Another live window owns this session.
        };
        let metadata = match fs::symlink_metadata(path.join(SNAPSHOT)) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Crashed while the document was clean: nothing to restore.
                drop(file);
                let _ = fs::remove_dir_all(&path);
                continue;
            }
            Err(_) => continue,
        };
        if !metadata.is_file() || metadata.len() > i32::MAX as u64 {
            continue;
        }
        let owner = fs::read_to_string(path.join(DOCUMENT)).unwrap_or_default();
        if !document.is_empty() && owner != document {
            continue;
        }
        candidates.push((metadata.modified().ok(), path, file, owner));
    }
    candidates.sort_by_key(|entry| entry.0);
    let (_, path, guard, owner) = candidates.pop()?;
    let text = fs::read_to_string(path.join(SNAPSHOT)).ok()?;
    Some(Recovered {
        path,
        guard,
        text: text.into(),
        owner,
    })
}

enum Message {
    Snapshot(Option<(SharedString, SharedString)>),
    Finish,
}

pub struct Session {
    timer: slint::Timer,
    sender: mpsc::SyncSender<Message>,
    worker: Option<thread::JoinHandle<()>>,
    recovered: Option<(PathBuf, File)>,
}

impl Session {
    pub fn start(ui: &AppWindow, settings: &Path) -> io::Result<Self> {
        let base = settings
            .parent()
            .ok_or_else(|| io::Error::other("No configuration directory"))?
            .join("recovery");
        fs::create_dir_all(&base)?;
        let directory = tempfile::Builder::new()
            .prefix("session-")
            .tempdir_in(&base)?;
        let guard = lock(&directory.path().join("lock"), true)?;
        let directory = directory.keep();

        let document = ui.get_document_path();
        let recovered = recover(&base, &document).and_then(|recovered| {
            let Recovered {
                path,
                guard: file,
                text,
                owner,
            } = recovered;
            let description = if !document.is_empty() {
                "RPad found unsaved changes to this file from a previous session. Restore them? Nothing is written to disk until you save.".to_owned()
            } else if owner.is_empty() {
                "RPad found a previous unsaved session. Restore its text as a new, unsaved document? No file is overwritten.".to_owned()
            } else {
                format!(
                    "RPad found unsaved changes to {owner} from a previous session. Restore its text as a new, unsaved document? No file is overwritten; use Save as to choose where to keep it."
                )
            };
            let answer = rfd::MessageDialog::new()
                .set_title("Recover unsaved text?")
                .set_description(&description)
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer == rfd::MessageDialogResult::Yes {
                ui.set_document_text(text);
                ui.invoke_edited();
                Some((path, file))
            } else {
                // Declined: discard it, otherwise every launch would ask again.
                drop(file);
                let _ = fs::remove_dir_all(path);
                None
            }
        });

        let (sender, receiver) = mpsc::sync_channel::<Message>(1);
        let (errors, received_errors) = mpsc::channel();
        let worker = thread::spawn(move || {
            while let Ok(message) = receiver.recv() {
                match message {
                    Message::Snapshot(content) => {
                        let content = content
                            .as_ref()
                            .map(|(text, document)| (text.as_str(), document.as_str()));
                        if let Err(error) = snapshot(&directory, content) {
                            let _ = errors.send(error.to_string());
                        }
                    }
                    Message::Finish => {
                        drop(guard);
                        let _ = fs::remove_dir_all(directory);
                        return;
                    }
                }
            }
        });

        let current = |ui: &AppWindow| {
            ui.get_dirty()
                .then(|| (ui.get_document_text(), ui.get_document_path()))
        };
        if let Some(content) = current(ui) {
            let _ = sender.try_send(Message::Snapshot(Some(content)));
        }
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        let tx = sender.clone();
        let mut previous: Option<(SharedString, SharedString)> = None;
        let mut last_sent = Instant::now();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(2),
            move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                if let Some(error) = received_errors.try_iter().last() {
                    ui.set_status(format!("Recovery snapshot failed: {error}").into());
                    previous = None;
                }
                let next = current(&ui);
                let unchanged = match (&previous, &next) {
                    (Some(before), Some(after)) => {
                        same_snapshot(&before.0, &after.0) && before.1 == after.1
                    }
                    (None, None) => true,
                    _ => false,
                };
                if unchanged {
                    return;
                }
                // Throttle only rewrites of large text; clearing is always immediate.
                let throttled = previous.is_some()
                    && next
                        .as_ref()
                        .is_some_and(|(text, _)| text.len() >= LARGE_SNAPSHOT)
                    && last_sent.elapsed() < LARGE_SNAPSHOT_INTERVAL;
                if !throttled && tx.try_send(Message::Snapshot(next.clone())).is_ok() {
                    previous = next;
                    last_sent = Instant::now();
                }
            },
        );

        Ok(Self {
            timer,
            sender,
            worker: Some(worker),
            recovered,
        })
    }

    pub fn finish(mut self) {
        self.timer.stop();
        let _ = self.sender.send(Message::Finish);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some((path, guard)) = self.recovered.take() {
            drop(guard);
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_are_atomic_and_live_sessions_are_excluded() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("session-test");
        fs::create_dir(&path).unwrap();
        let guard = lock(&path.join("lock"), true).unwrap();
        snapshot(&path, Some(("Türkçe 🦀\n", ""))).unwrap();
        assert!(recover(base.path(), "").is_none());
        drop(guard);
        let recovered = recover(base.path(), "").unwrap();
        assert_eq!(recovered.text, "Türkçe 🦀\n");
        assert_eq!(recovered.owner, "");
        drop(recovered);
        snapshot(&path, None).unwrap();
        assert!(recover(base.path(), "").is_none());
    }

    #[test]
    fn file_launch_only_recovers_its_own_path() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("session-file");
        fs::create_dir(&path).unwrap();
        drop(lock(&path.join("lock"), true).unwrap());
        snapshot(&path, Some(("changed", "/home/user/notes.txt"))).unwrap();
        assert!(recover(base.path(), "/home/user/other.txt").is_none());
        let recovered = recover(base.path(), "/home/user/notes.txt").unwrap();
        assert_eq!(recovered.text, "changed");
        drop(recovered);
        // An untitled launch still offers any orphaned session, with its origin.
        let recovered = recover(base.path(), "").unwrap();
        assert_eq!(recovered.owner, "/home/user/notes.txt");
    }

    #[test]
    fn abandoned_sessions_without_snapshots_are_removed() {
        let base = tempfile::tempdir().unwrap();
        let empty = base.path().join("session-empty");
        fs::create_dir(&empty).unwrap();
        drop(lock(&empty.join("lock"), true).unwrap());
        let live = base.path().join("session-live");
        fs::create_dir(&live).unwrap();
        let _guard = lock(&live.join("lock"), true).unwrap();
        assert!(recover(base.path(), "").is_none());
        assert!(!empty.exists());
        // A live window's directory is never touched, even before its first snapshot.
        assert!(live.exists());
    }
}
