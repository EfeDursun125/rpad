//! Per-window, private crash snapshots. Never overwrite an original document.
use crate::{edit::same_snapshot, AppWindow};
use slint::{ComponentHandle, SharedString};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

const SNAPSHOT: &str = "unsaved.txt";
// The document path the snapshot belongs to; empty for an untitled document.
const DOCUMENT: &str = "document-path";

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

/// Picks the newest orphaned snapshot. An untitled launch accepts any snapshot;
/// a launch with a file only accepts snapshots taken for that same path.
fn recover(directory: &Path, document: &str) -> Option<(PathBuf, File, SharedString)> {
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
        let Ok(metadata) = fs::symlink_metadata(path.join(SNAPSHOT)) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() > i32::MAX as u64 {
            continue;
        }
        if !document.is_empty()
            && fs::read_to_string(path.join(DOCUMENT)).ok().as_deref() != Some(document)
        {
            continue;
        }
        candidates.push((metadata.modified().ok(), path, file));
    }
    candidates.sort_by_key(|entry| entry.0);
    let (_, path, file) = candidates.pop()?;
    let text = fs::read_to_string(path.join(SNAPSHOT)).ok()?;
    Some((path, file, text.into()))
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
        let recovered = recover(&base, &document).and_then(|(path, file, text)| {
            let description = if document.is_empty() {
                "RPad found a previous unsaved session. Restore its text as a new, unsaved document? No file is overwritten."
            } else {
                "RPad found unsaved changes to this file from a previous session. Restore them? Nothing is written to disk until you save."
            };
            let answer = rfd::MessageDialog::new()
                .set_title("Recover unsaved text?")
                .set_description(description)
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
                if !unchanged && tx.try_send(Message::Snapshot(next.clone())).is_ok() {
                    previous = next;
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
        let (_, guard, text) = recover(base.path(), "").unwrap();
        assert_eq!(text, "Türkçe 🦀\n");
        drop(guard);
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
        let (_, guard, text) = recover(base.path(), "/home/user/notes.txt").unwrap();
        assert_eq!(text, "changed");
        drop(guard);
        // An untitled launch still offers any orphaned session.
        assert!(recover(base.path(), "").is_some());
    }
}
