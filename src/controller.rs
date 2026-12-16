use crate::{document::Document, folder, install_document, refresh, AppWindow};
use slint::{CloseRequestResponse, ComponentHandle};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pending {
    New,
    Open,
    Quit,
}

/// A file to open in place of the picker, and the match to select in it
/// (1-based line, byte range within that line).
type Target = (PathBuf, Option<(usize, usize, usize)>);

pub struct Controller {
    ui: slint::Weak<AppWindow>,
    document: Rc<RefCell<Document>>,
    pending: Cell<Option<Pending>>,
    busy: Cell<bool>,
    target: RefCell<Option<Target>>,
    pub folder: Rc<RefCell<folder::Tree>>,
}
impl Controller {
    pub fn new(ui: &AppWindow, document: Rc<RefCell<Document>>) -> Rc<Self> {
        Rc::new(Self {
            ui: ui.as_weak(),
            document,
            pending: Cell::new(None),
            busy: Cell::new(false),
            target: RefCell::new(None),
            folder: Rc::new(RefCell::new(folder::Tree::default())),
        })
    }
    fn dialog(&self, kind: i32, title: &str, body: &str) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_dialog_title(title.into());
            ui.set_dialog_body(body.into());
            ui.set_dialog_kind(kind);
        }
    }
    fn error(&self, title: &str, body: &str) {
        self.pending.set(None);
        self.target.borrow_mut().take();
        self.dialog(2, title, body);
    }
    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_io_busy(busy);
        }
    }
    pub fn request(self: &Rc<Self>, action: &str) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        if self.busy.get() || ui.get_dialog_kind() != 0 {
            return;
        }
        ui.set_menu(0);
        let pending = match action {
            "new" => Some(Pending::New),
            "open" => Some(Pending::Open),
            "quit" => Some(Pending::Quit),
            _ => None,
        };
        if let Some(operation) = pending {
            if self.document.borrow().dirty(&ui.get_document_text()) {
                self.pending.set(Some(operation));
                self.dialog(
                    1,
                    "Save your changes?",
                    &format!(
                        "{} has unsaved changes. Save them before continuing?",
                        ui.get_document_name()
                    ),
                );
            } else {
                self.execute(operation);
            }
            return;
        }
        match action {
            "open-folder" => self.open_folder(),
            "close-folder" => {
                *self.folder.borrow_mut() = folder::Tree::default();
                crate::show_folder(&ui, &self.folder.borrow());
            }
            "save" => self.save(false),
            "save-as" => self.save(true),
            "about" => self.dialog(
                3,
                "RPad",
                &format!(
                    "A small, calm text editor, made for personal use.\n\n\n\nEfeDursun125\nVersion {} · GPL-3.0-only\nRust · Slint · Material 3",
                    env!("CARGO_PKG_VERSION")
                ),
            ),
            _ => {}
        }
    }
    /// Opens `path` from the sidebar, asking about unsaved changes first.
    pub fn open_path(self: &Rc<Self>, path: PathBuf, select: Option<(usize, usize, usize)>) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        if self.busy.get() || ui.get_dialog_kind() != 0 {
            return;
        }
        if self.document.borrow().path.as_ref() == Some(&path) {
            select_hit(&ui, select);
            return;
        }
        *self.target.borrow_mut() = Some((path, select));
        self.request("open");
    }
    pub fn respond(self: &Rc<Self>, response: &str) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        if self.busy.get() || ui.get_dialog_kind() == 0 {
            return;
        }
        let kind = ui.get_dialog_kind();
        ui.set_dialog_kind(0);
        if kind != 1 {
            self.pending.set(None);
            ui.invoke_focus_editor();
            return;
        }
        match response {
            "save" => self.save(false),
            "discard" => {
                if let Some(operation) = self.pending.take() {
                    self.execute(operation);
                }
            }
            _ => {
                self.pending.set(None);
                self.target.borrow_mut().take();
                ui.invoke_focus_editor();
            }
        }
    }
    pub fn close_requested(self: &Rc<Self>) -> CloseRequestResponse {
        let Some(ui) = self.ui.upgrade() else {
            return CloseRequestResponse::HideWindow;
        };
        if self.busy.get() || ui.get_dialog_kind() != 0 {
            return CloseRequestResponse::KeepWindowShown;
        }
        if !self.document.borrow().dirty(&ui.get_document_text()) {
            return CloseRequestResponse::HideWindow;
        }
        self.request("quit");
        CloseRequestResponse::KeepWindowShown
    }
    fn execute(self: &Rc<Self>, operation: Pending) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        match operation {
            Pending::New => install_document(&ui, &self.document, Document::default()),
            Pending::Quit => {
                let _ = ui.hide();
                let _ = slint::quit_event_loop();
            }
            Pending::Open => self.open(),
        }
    }
    fn open(self: &Rc<Self>) {
        self.set_busy(true);
        let handler = self.clone();
        let weak = self.ui.clone();
        if let Some(ui) = weak.upgrade() {
            ui.set_status("Opening file…".into());
        }
        // Rc stays on the event-loop thread. Only Send data crosses to the worker.
        let (tx, rx) = std::sync::mpsc::channel();
        let (progress_tx, progress_rx) = std::sync::mpsc::channel();
        let (target, select) = self.target.borrow_mut().take().unzip();
        let select = select.flatten();
        let start = self.folder.borrow().root.clone();
        std::thread::spawn(move || {
            let opened = target
                .or_else(|| {
                    let mut dialog = rfd::FileDialog::new().set_title("Open text file");
                    if let Some(start) = start {
                        dialog = dialog.set_directory(start);
                    }
                    dialog.pick_file()
                })
                .map(|path| {
                    Document::open_with_progress(&path, |loaded, total| {
                        let _ = progress_tx.send((loaded, total));
                    })
                    .map_err(|e| format!("{}\n\n{e}", path.display()))
                });
            let _ = tx.send(opened);
        });
        Self::poll(move || {
            let Some(ui) = weak.upgrade() else {
                return true;
            };
            if let Some((loaded, total)) = progress_rx.try_iter().last() {
                let percent = loaded
                    .saturating_mul(100)
                    .checked_div(total)
                    .unwrap_or(100)
                    .min(100);
                ui.set_status(format!("Loading file… {percent}%").into());
            }
            match rx.try_recv() {
                Ok(result) => {
                    handler.set_busy(false);
                    match result {
                        Some(Ok(document)) => {
                            if let Some(ui) = handler.ui.upgrade() {
                                install_document(&ui, &handler.document, document);
                                select_hit(&ui, select);
                            }
                        }
                        Some(Err(error)) => handler.error("Could not open", &error),
                        None => {
                            ui.set_status("Ready".into());
                            ui.invoke_focus_editor();
                        }
                    }
                    true
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => false,
                Err(_) => {
                    handler.set_busy(false);
                    handler.error("Could not open", "The file chooser could not finish.");
                    true
                }
            }
        });
    }
    fn save(self: &Rc<Self>, save_as: bool) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        self.set_busy(true);
        let mut document = self.document.borrow().clone();
        let text = ui.get_document_text();
        let handler = self.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let path = if save_as || document.path.is_none() {
                choose_save_path(document.path.as_ref())
            } else {
                document.path.clone()
            };
            let result = path.map(|path| {
                document
                    .save_snapshot(&path, text)
                    .map(|()| document)
                    .map_err(|e| format!("{}\n\n{e}", path.display()))
            });
            let _ = tx.send(result);
        });
        Self::poll(move || match rx.try_recv() {
            Ok(result) => {
                handler.set_busy(false);
                match result {
                    Some(Ok(document)) => {
                        *handler.document.borrow_mut() = document;
                        if let Some(ui) = handler.ui.upgrade() {
                            refresh(&ui, &handler.document.borrow());
                            ui.set_status("Saved".into());
                            // A Save as may have added a file to the open folder.
                            handler.folder.borrow_mut().refresh();
                            crate::show_folder(&ui, &handler.folder.borrow());
                        }
                        if let Some(operation) = handler.pending.take() {
                            handler.execute(operation);
                        } else if let Some(ui) = handler.ui.upgrade() {
                            ui.invoke_focus_editor();
                        }
                    }
                    Some(Err(error)) => handler.error("Could not save", &error),
                    None => {
                        handler.pending.set(None);
                        if let Some(ui) = handler.ui.upgrade() {
                            ui.invoke_focus_editor();
                        }
                    }
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(_) => {
                handler.set_busy(false);
                handler.error("Could not save", "The save operation could not finish.");
                true
            }
        });
    }
    fn open_folder(self: &Rc<Self>) {
        self.set_busy(true);
        let handler = self.clone();
        let start = self.folder.borrow().root.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Open folder");
            if let Some(start) = start {
                dialog = dialog.set_directory(start);
            }
            let _ = tx.send(dialog.pick_folder());
        });
        Self::poll(move || match rx.try_recv() {
            Ok(picked) => {
                handler.set_busy(false);
                if let Some(ui) = handler.ui.upgrade() {
                    if let Some(path) = picked {
                        handler.folder.borrow_mut().open(path);
                        crate::show_folder(&ui, &handler.folder.borrow());
                    }
                    ui.invoke_focus_editor();
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(_) => {
                handler.set_busy(false);
                handler.error(
                    "Could not open folder",
                    "The folder chooser could not finish.",
                );
                true
            }
        });
    }
    fn poll(mut callback: impl FnMut() -> bool + 'static) {
        slint::Timer::single_shot(std::time::Duration::from_millis(16), move || {
            if !callback() {
                Self::poll(callback);
            }
        });
    }
}
/// Selects a folder-search match in the document that was just opened.
fn select_hit(ui: &AppWindow, select: Option<(usize, usize, usize)>) {
    if let Some((line, start, end)) = select {
        let text = ui.get_document_text();
        let from = folder::offset(&text, line, start);
        let to = folder::offset(&text, line, end);
        ui.invoke_select_range(from as i32, to as i32);
    }
}
fn choose_save_path(existing: Option<&PathBuf>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title("Save as");
    if let Some(path) = existing {
        if let Some(parent) = path.parent() {
            dialog = dialog.set_directory(parent);
        }
        if let Some(name) = path.file_name() {
            dialog = dialog.set_file_name(name.to_string_lossy());
        }
    } else {
        dialog = dialog.set_file_name("Untitled.txt");
    }
    dialog.save_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (AppWindow, Rc<Controller>) {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let controller = Controller::new(&ui, Rc::new(RefCell::new(Document::default())));
        ui.show().unwrap();
        (ui, controller)
    }
    #[test]
    fn clean_close_never_prompts_and_repeated_dirty_close_has_one_dialog() {
        let (ui, controller) = setup();
        assert_eq!(
            controller.close_requested(),
            CloseRequestResponse::HideWindow
        );
        assert_eq!(ui.get_dialog_kind(), 0);
        ui.set_document_text("unsaved".into());
        assert_eq!(
            controller.close_requested(),
            CloseRequestResponse::KeepWindowShown
        );
        assert_eq!(ui.get_dialog_kind(), 1);
        controller.close_requested();
        controller.request("new");
        assert_eq!(controller.pending.get(), Some(Pending::Quit));
        controller.respond("cancel");
        assert_eq!(ui.get_dialog_kind(), 0);
        assert_eq!(ui.get_document_text(), "unsaved");
        assert_eq!(controller.pending.get(), None);
    }
    #[test]
    fn discard_continues_new_and_save_worker_completes_without_blocking_ui() {
        let (ui, controller) = setup();
        ui.set_document_text("discard me".into());
        controller.request("new");
        controller.respond("discard");
        assert_eq!(ui.get_document_text(), "");
        assert_eq!(ui.get_dialog_kind(), 0);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.txt");
        std::fs::write(&path, "original").unwrap();
        *controller.document.borrow_mut() = Document::open(&path).unwrap();
        ui.set_document_text("saved change".into());
        controller.request("new");
        controller.respond("save");
        assert!(ui.get_io_busy());
        assert_eq!(
            controller.close_requested(),
            CloseRequestResponse::KeepWindowShown
        );
        for _ in 0..1000 {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(16));
            if !ui.get_io_busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!ui.get_io_busy());
        assert_eq!(ui.get_dialog_kind(), 0);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "saved change");
        assert_eq!(ui.get_document_text(), "");
    }
}
