#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod controller;
mod document;
mod edit;
mod folder;
mod font;
mod history;
mod indent;
mod keymap;
mod lines;
mod minimap;
mod recovery;
mod scheduling;
mod search;
mod search_worker;
mod settings;
mod syntax;
mod theme;
#[cfg(windows)]
mod windows_acl;
#[cfg(target_os = "linux")]
mod xattrs;

use document::Document;
use slint::{ComponentHandle, Model, SharedString};
use std::{cell::RefCell, path::PathBuf, rc::Rc};
slint::include_modules!();

fn refresh(ui: &AppWindow, doc: &Document) {
    ui.set_document_name(
        doc.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".into())
            .into(),
    );
    ui.set_document_path(
        doc.path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
            .into(),
    );
    refresh_content(ui, doc);
    ui.set_format_label(
        format!(
            "UTF-8{} · {}",
            if doc.bom { " BOM" } else { "" },
            if doc.crlf { "CRLF" } else { "LF" }
        )
        .into(),
    );
}

fn refresh_content(ui: &AppWindow, doc: &Document) {
    ui.set_dirty(doc.dirty(&ui.get_document_text()));
    update_position(ui);
}

fn update_position(ui: &AppWindow) {
    let text = ui.get_document_text();
    let mut offset = (ui.get_cursor_offset().max(0) as usize).min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let handle = ui.get_document_lines();
    let cached = handle
        .as_any()
        .downcast_ref::<lines::LineModel>()
        .and_then(|model| model.position(&text, offset));
    let (line, column) = cached.unwrap_or_else(|| {
        let before = &text[..offset];

        (
            before.bytes().filter(|byte| *byte == b'\n').count() + 1,
            edit::column(before.rsplit('\n').next().unwrap_or("")),
        )
    });
    ui.set_position_label(format!("Ln {line}, Col {column}").into());
}
fn update_lines(ui: &AppWindow) {
    update_lines_edit(ui, None);
}

fn update_lines_edit(ui: &AppWindow, edit: Option<edit::EditRange>) {
    let mut handle = ui.get_document_lines();

    if handle.as_any().downcast_ref::<lines::LineModel>().is_none() {
        handle = slint::ModelRc::new(lines::LineModel::default());
        ui.set_document_lines(handle.clone());
    }

    let model = handle.as_any().downcast_ref::<lines::LineModel>().unwrap();
    let count = model.sync(ui.get_document_text(), edit, ui.get_show_lines());
    if ui.get_active_lines() == count as i32 {
        return;
    }
    ui.set_active_lines(count as i32);
    let revision = ui.get_line_revision().wrapping_add(1);
    ui.set_line_revision(revision);
    if model.row_count() > count {
        let weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(200), move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            // A newer insert/delete owns the rows now; don't interrupt its fade.
            if ui.get_line_revision() != revision {
                return;
            }
            let handle = ui.get_document_lines();
            if let Some(model) = handle.as_any().downcast_ref::<lines::LineModel>() {
                model.trim(ui.get_active_lines() as usize);
            }
        });
    }
}
fn install_document(ui: &AppWindow, state: &Rc<RefCell<Document>>, doc: Document) {
    // Existing rows belong to the previous document; load new rows without per-line fade timers.
    ui.set_document_lines(slint::ModelRc::new(lines::LineModel::default()));
    let filename = doc
        .path
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".into());
    syntax::configure_filename(ui, filename.into());
    ui.set_document_text(doc.text.clone());
    ui.invoke_select_range(0, 0);
    *state.borrow_mut() = doc;
    refresh(ui, &state.borrow());
    update_lines(ui);
    ui.invoke_history_reset();
    ui.set_search_status("".into());
    ui.set_status("Ready".into());
}
/// Shows the open folder's tree in the sidebar (or hides the sidebar).
pub fn show_folder(ui: &AppWindow, tree: &folder::Tree) {
    let name = tree
        .root
        .as_ref()
        .map(|root| {
            root.file_name().map_or_else(
                || root.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
        .unwrap_or_default();
    let new_folder = ui.get_folder_name() != name.as_str();
    if new_folder {
        ui.set_folder_query("".into());
        ui.set_hits(Default::default());
        ui.set_hits_status("".into());
        ui.set_folder_name(name.into());
    }
    let rows: Vec<SideRow> = tree
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| SideRow {
            kind: if !entry.dir {
                0
            } else if entry.expanded {
                2
            } else {
                1
            },
            depth: entry.depth as i32,
            text: entry.name.as_str().into(),
            detail: "".into(),
            path: entry.path.display().to_string().into(),
            index: index as i32,
            leaving: false,
        })
        .collect();
    let model = ui.get_tree();
    match model.as_any().downcast_ref::<slint::VecModel<SideRow>>() {
        Some(model) if !new_folder => sync_rows(ui, model, rows),
        _ => ui.set_tree(slint::ModelRc::new(slint::VecModel::from(rows))),
    }
}

/// Updates the sidebar rows in place: a folder that opens or closes keeps its
/// row, so its chevron can turn, and only the rows under it come or go. With
/// smooth animations on, rows that go are marked as leaving, shrink away in
/// the UI, and are removed once that has finished.
fn sync_rows(ui: &AppWindow, model: &slint::VecModel<SideRow>, rows: Vec<SideRow>) {
    let animate = ui.get_smooth_caret();
    let wanted: std::collections::HashSet<SharedString> =
        rows.iter().map(|row| row.path.clone()).collect();
    let mut i = 0;
    let go = |model: &slint::VecModel<SideRow>, i: &mut usize, old: SideRow| {
        if !animate {
            model.remove(*i);
            return;
        }
        if !old.leaving {
            model.set_row_data(
                *i,
                SideRow {
                    leaving: true,
                    ..old
                },
            );
        }
        *i += 1;
    };
    for row in rows {
        loop {
            match model.row_data(i) {
                Some(old) if old.path == row.path => {
                    if old != row {
                        model.set_row_data(i, row);
                    }
                    i += 1;
                    break;
                }
                Some(old) if !wanted.contains(&old.path) => go(model, &mut i, old),
                _ => {
                    model.insert(i, row);
                    i += 1;
                    break;
                }
            }
        }
    }
    while let Some(old) = model.row_data(i) {
        go(model, &mut i, old);
    }
    if model.iter().any(|row| row.leaving) {
        // Restarting covers rows that began leaving earlier, which are gone
        // from view by now; the exit motion takes 200 ms.
        let weak = ui.as_weak();
        LEAVE_TIMER.with(|timer| {
            timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(260),
                move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let model = ui.get_tree();
                    if let Some(model) = model.as_any().downcast_ref::<slint::VecModel<SideRow>>() {
                        for i in (0..model.row_count()).rev() {
                            if model.row_data(i).is_some_and(|row| row.leaving) {
                                model.remove(i);
                            }
                        }
                    }
                },
            );
        });
    }
}

/// Covers the window with a picture of itself in the current colours, which
/// the UI fades out once the new colours are in, and lets the picture go after.
fn cross_fade_theme(ui: &AppWindow) {
    let Ok(shot) = ui.window().take_snapshot() else {
        return;
    };
    ui.set_theme_veil(slint::Image::from_rgba8(shot));
    let weak = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(400), move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_theme_veil(slint::Image::default());
        }
    });
}

/// The editor text before and after a folder replace changed the open document.
type EditorChange = Option<(SharedString, SharedString)>;

thread_local! {
    // Removes sidebar rows once they have shrunk away.
    static LEAVE_TIMER: slint::Timer = slint::Timer::default();
    // The current folder search results; rows in the sidebar index into them.
    static HITS: RefCell<Vec<folder::Hit>> = RefCell::default();
    // The query those results are for, which a replace must match again.
    static HIT_QUERY: RefCell<String> = RefCell::default();
    // The folder searched; a replace writes nowhere outside it.
    static HIT_ROOT: RefCell<PathBuf> = RefCell::default();
    // The last folder replace: files on disk as they were, and the editor
    // text before and after when the open document was part of it.
    static LAST_REPLACE: RefCell<Option<(folder::Undo, EditorChange)>> = RefCell::default();
}

/// The document in the editor, when it has been saved somewhere.
fn open_document(ui: &AppWindow) -> Option<(PathBuf, SharedString)> {
    let path = ui.get_document_path();
    (!path.is_empty()).then(|| (PathBuf::from(path.as_str()), ui.get_document_text()))
}

/// Replaces the listed results that `pick` selects, all of them or the one at
/// `only`. The open document is changed in the editor (unsaved, so Ctrl+Z
/// takes it back); other files are written to disk and can be restored with
/// Undo until the next replace.
fn replace_in_folder(ui: &AppWindow, pick: &dyn Fn(&folder::Hit) -> bool, single: bool) {
    let hits: Vec<folder::Hit> =
        HITS.with(|hits| hits.borrow().iter().filter(|h| pick(h)).cloned().collect());
    let query = HIT_QUERY.with(|query| query.borrow().clone());
    let root = HIT_ROOT.with(|root| root.borrow().clone());
    if hits.is_empty() || query.is_empty() {
        return;
    }
    let replacement = ui.get_folder_replacement().to_string();
    let open = open_document(ui);
    let (mut undo, mut editor, mut replaced, mut files, mut skipped) = (Vec::new(), None, 0, 0, 0);
    let mut index = 0;
    while index < hits.len() {
        let path = hits[index].path.clone();
        let only = single.then(|| (hits[index].line, hits[index].start));
        while index < hits.len() && hits[index].path == path {
            index += 1;
        }
        match &open {
            Some((open, before)) if folder::is_same(&path, open) => {
                let (after, count) = folder::replace_text(before, &query, &replacement, only);
                if count > 0 {
                    let after = SharedString::from(after);
                    ui.set_document_text(after.clone());
                    editor = Some((before.clone(), after));
                    replaced += count;
                    files += 1;
                }
            }
            _ => match folder::replace_in_file(&root, &path, &query, &replacement, only) {
                Ok(Some((document, before, count))) => {
                    undo.push((document, before));
                    replaced += count;
                    files += 1;
                }
                // No longer matching (changed since the search) or unreadable.
                Ok(None) | Err(_) => skipped += 1,
            },
        }
    }
    let mut status = match (replaced, files) {
        (0, _) => "Nothing replaced".to_owned(),
        (1, _) => "Replaced 1 match".to_owned(),
        (_, 1) => format!("Replaced {replaced} matches"),
        _ => format!("Replaced {replaced} matches in {files} files"),
    };
    if skipped > 0 {
        status += &format!(
            ", {skipped} {} changed or unreadable",
            if skipped == 1 { "file" } else { "files" }
        );
    }
    ui.set_status(status.clone().into());
    if replaced > 0 {
        ui.set_replace_status(status.into());
        LAST_REPLACE.with(|last| *last.borrow_mut() = Some((undo, editor)));
        ui.set_can_undo_replace(true);
    }
    ui.invoke_search_folder(query.into());
}

fn undo_folder_replace(ui: &AppWindow) {
    let Some((undo, editor)) = LAST_REPLACE.with(|last| last.borrow_mut().take()) else {
        return;
    };
    ui.set_can_undo_replace(false);
    let (mut restored, mut skipped) = folder::undo(undo);
    if let Some((before, after)) = editor {
        if ui.get_document_text() == after {
            ui.set_document_text(before);
            restored += 1;
        } else {
            skipped += 1;
        }
    }
    let mut status = format!(
        "Restored {restored} {}",
        if restored == 1 { "file" } else { "files" }
    );
    if skipped > 0 {
        status += &format!(", {skipped} changed since and left alone");
    }
    ui.set_status(status.into());
    let query = HIT_QUERY.with(|query| query.borrow().clone());
    ui.invoke_search_folder(query.into());
}

fn bind_folder(ui: &AppWindow, controller: &Rc<controller::Controller>) {
    let weak = ui.as_weak();
    let handler = controller.clone();
    ui.on_tree_clicked(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let index = index as usize;
        let entry = handler.folder.borrow().entries.get(index).cloned();
        match entry {
            Some(entry) if entry.dir => {
                handler.folder.borrow_mut().toggle(index);
                show_folder(&ui, &handler.folder.borrow());
            }
            Some(entry) => handler.open_path(entry.path, None),
            None => {}
        }
    });

    let generation = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let weak = ui.as_weak();
    let handler = controller.clone();
    ui.on_search_folder(move |query| {
        use std::sync::atomic::Ordering;
        let Some(ui) = weak.upgrade() else { return };
        let current = generation.fetch_add(1, Ordering::Relaxed) + 1;
        let Some(root) = handler.folder.borrow().root.clone() else {
            return;
        };
        if query.is_empty() {
            HITS.with(|hits| hits.borrow_mut().clear());
            HIT_QUERY.with(|hit_query| hit_query.borrow_mut().clear());
            ui.set_hits(Default::default());
            ui.set_hits_status("".into());
            return;
        }
        ui.set_hits_status("Searching…".into());
        let generation = generation.clone();
        let weak = ui.as_weak();
        let open = open_document(&ui);
        std::thread::spawn(move || {
            let cancelled = || generation.load(Ordering::Relaxed) != current;
            let open = open
                .as_ref()
                .map(|(path, text)| (path.as_path(), text.as_str()));
            let (result, more) = folder::search(&root, &query, open, &cancelled);
            if cancelled() {
                return;
            }
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                if generation.load(Ordering::Relaxed) != current {
                    return;
                }
                let mut rows = Vec::new();
                let mut files = 0;
                for (index, hit) in result.iter().enumerate() {
                    if index == 0 || result[index - 1].path != hit.path {
                        files += 1;
                        let relative = hit.path.strip_prefix(&root).unwrap_or(&hit.path);
                        rows.push(SideRow {
                            kind: 3,
                            depth: 0,
                            text: relative
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()
                                .into(),
                            detail: relative
                                .parent()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default()
                                .into(),
                            path: hit.path.display().to_string().into(),
                            index: index as i32,
                            leaving: false,
                        });
                    }
                    rows.push(SideRow {
                        kind: 4,
                        depth: 0,
                        text: hit.preview.as_str().into(),
                        detail: hit.line.to_string().into(),
                        path: hit.path.display().to_string().into(),
                        index: index as i32,
                        leaving: false,
                    });
                }
                let count = result.len();
                ui.set_hits_status(
                    match (count, more) {
                        (0, _) => "No results".to_owned(),
                        (_, true) => format!("First {count} results"),
                        (1, _) => "1 result".to_owned(),
                        _ => format!("{count} results in {files} files"),
                    }
                    .into(),
                );
                ui.set_hits(slint::ModelRc::new(slint::VecModel::from(rows)));
                HITS.with(|hits| *hits.borrow_mut() = result);
                HIT_QUERY.with(|hit_query| *hit_query.borrow_mut() = query.to_string());
                HIT_ROOT.with(|hit_root| *hit_root.borrow_mut() = root.clone());
            });
        });
    });
    let weak = ui.as_weak();
    ui.on_replace_hit(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(target) = HITS.with(|hits| hits.borrow().get(index as usize).cloned()) else {
            return;
        };
        replace_in_folder(&ui, &|hit| hit == &target, true);
    });
    let weak = ui.as_weak();
    ui.on_replace_file(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(target) = HITS.with(|hits| hits.borrow().get(index as usize).cloned()) else {
            return;
        };
        replace_in_folder(&ui, &|hit| hit.path == target.path, false);
    });
    let weak = ui.as_weak();
    ui.on_replace_all_in_folder(move || {
        let Some(ui) = weak.upgrade() else { return };
        replace_in_folder(&ui, &|_| true, false);
    });
    let weak = ui.as_weak();
    ui.on_undo_folder_replace(move || {
        if let Some(ui) = weak.upgrade() {
            undo_folder_replace(&ui);
        }
    });
    let handler = controller.clone();
    ui.on_hit_clicked(move |index| {
        let hit = HITS.with(|hits| hits.borrow().get(index as usize).cloned());
        if let Some(hit) = hit {
            handler.open_path(hit.path, Some((hit.line, hit.start, hit.end)));
        }
    });
}

fn bind_minimap(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_minimap_image(move |text, name, dark, first, width, height, color| {
        let Some(ui) = weak.upgrade() else {
            return Default::default();
        };
        minimap::render(minimap::Request {
            text: &text,
            filename: name,
            dark,
            first: first.max(0) as usize,
            width,
            height,
            scale: ui.window().scale_factor(),
            color,
        })
    });
}

fn find(ui: &AppWindow, backwards: bool, cache: &mut search::SearchCache) {
    let text = ui.get_document_text();
    let needle = ui.get_search_text();
    if needle.is_empty() {
        ui.set_search_status("Enter text".into());
        return;
    }
    let cursor = edit::clamp_offset(&text, ui.get_cursor_offset());
    let anchor = edit::clamp_offset(&text, ui.get_anchor_offset());
    let start = cursor.min(anchor);
    let end = cursor.max(anchor);
    let (found, count) = cache.find(text, needle.clone(), start, end, backwards);
    apply_find_result(ui, found, count, needle.len());
}

fn apply_find_result(ui: &AppWindow, found: Option<usize>, count: usize, needle_len: usize) {
    if let Some(index) = found {
        ui.invoke_select_range(index as i32, (index + needle_len) as i32);
        ui.set_search_status(format!("{count} matches").into());
    } else {
        ui.set_search_status("No matches".into());
    }
}
fn replace(ui: &AppWindow, all: bool) {
    let needle = ui.get_search_text();
    if needle.is_empty() {
        return;
    }
    let text = ui.get_document_text();
    let replacement = ui.get_replacement_text();
    if all {
        apply_replace_all(
            ui,
            search::replace_all(&text, &needle, &replacement),
            replacement.len(),
        );
    } else {
        let a = (ui.get_cursor_offset().max(0) as usize).min(text.len());
        let b = (ui.get_anchor_offset().max(0) as usize).min(text.len());
        // Compute the selection bounds once and reuse for both matching and replacement.
        let lo = a.min(b);
        let hi = a.max(b);
        if text.get(lo..hi) == Some(needle.as_str()) {
            ui.set_document_text(text.replaced_range(lo..hi, replacement.as_str()));
            // Select the just-replaced region so it is highlighted, instead of
            // collapsing to a caret and jumping away via find.
            let end = lo + replacement.len();
            ui.invoke_select_range(lo as i32, end as i32);
            ui.invoke_edited();
            ui.set_search_status("1 replaced".into());
        } else {
            ui.set_search_status("No match".into());
        }
    }
}
fn apply_replace_all(
    ui: &AppWindow,
    result: Result<search::Replacement, &'static str>,
    replacement_len: usize,
) {
    match result {
        Ok(result) => {
            if let Some((first, text)) = result.changed {
                ui.set_document_text(text);
                ui.invoke_select_range(first as i32, (first + replacement_len) as i32);
                ui.invoke_edited();
            }
            ui.set_search_status(format!("{} replaced", result.count).into());
        }
        Err(error) => ui.set_search_status(error.into()),
    }
}

fn selection(ui: &AppWindow) -> history::Selection {
    history::Selection {
        anchor: ui.get_anchor_offset(),
        cursor: ui.get_cursor_offset(),
    }
}
fn bind_virtual_gutter(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_visible_line_numbers(move |top, bottom, width, height, _, _, _, _, _| {
        use i_slint_core::{
            item_tree::ItemRc, items::TextInput, lengths::LogicalSize,
            textlayout::sharedparley::with_text_input_layout, window::WindowInner,
        };
        let Some(ui) = weak.upgrade() else {
            return slint::ModelRc::default();
        };
        if !ui.get_show_lines() || width <= 0.0 || height <= 0.0 {
            return slint::ModelRc::default();
        }
        let window = WindowInner::from_pub(ui.window());
        let adapter = window.window_adapter();
        let scale = ui.window().scale_factor();
        let root = ItemRc::new_root(window.component());
        let mut rows = Vec::new();
        root.visit_descendants(|item| {
            if let Some(input) =
                i_slint_core::items::ItemRef::downcast_pin::<TextInput>(item.borrow())
            {
                if !input.single_line() {
                    rows = with_text_input_layout(
                        adapter.renderer(),
                        input,
                        item,
                        LogicalSize::new(width, height),
                        |layout| {
                            layout
                                .visible_paragraph_starts(top * scale, bottom * scale)
                                .into_iter()
                                .map(|(number, y)| VisibleLine {
                                    number: number as i32,
                                    y_position: y / scale,
                                })
                                .collect()
                        },
                    )
                    .unwrap_or_default();
                    return std::ops::ControlFlow::Break(());
                }
            }
            std::ops::ControlFlow::Continue(())
        });
        slint::ModelRc::new(slint::VecModel::from(rows))
    });
}

fn bind_line_metrics(ui: &AppWindow) {
    bind_virtual_gutter(ui);
    let weak = ui.as_weak();

    ui.on_editor_line_height(move |family, weight, pixel_size| {
        let Some(ui) = weak.upgrade() else {
            return 0.0;
        };

        let adapter = i_slint_core::window::WindowInner::from_pub(ui.window()).window_adapter();
        let font = i_slint_core::graphics::FontRequest {
            family: Some(family),
            weight: Some(weight),
            pixel_size: Some(i_slint_core::lengths::LogicalLength::new(pixel_size)),
            ..Default::default()
        };

        adapter
            .renderer()
            .text_line_height(font)
            .map_or(0.0, |height| height.get())
    });
}

fn bind_context_menu(ui: &AppWindow) {
    use i_slint_core::{item_tree::ItemRc, items::TextInput, window::WindowInner};
    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let weak = ui.as_weak();
    root.visit_descendants(|item| {
        if let Some(input) = i_slint_core::items::ItemRef::downcast_pin::<TextInput>(item.borrow())
        {
            if !input.single_line() {
                let weak = weak.clone();
                input.on_context_menu(move |position| {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_open_context_menu(position.x, position.y);
                    }
                });
                return std::ops::ControlFlow::Break(());
            }
        }
        std::ops::ControlFlow::Continue(())
    });
}

fn bind_font_picker(ui: &AppWindow, automatic: slint::SharedString, automatic_weight: i32) {
    ui.set_automatic_font(automatic.clone());
    let weak = ui.as_weak();
    ui.on_font_menu_requested(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let current = ui.get_font_override();
        let mut families = font::monospace_families();
        if !current.is_empty() && !families.iter().any(|name| name == current.as_str()) {
            families.push(current.to_string());
            families.sort_by_cached_key(|name| name.to_lowercase());
        }
        let index = families
            .iter()
            .position(|name| name == current.as_str())
            .map_or(0, |index| index as i32 + 1);
        let mut options = vec![slint::SharedString::from("Automatic (system / terminal)")];
        options.extend(families.into_iter().map(slint::SharedString::from));
        ui.set_font_families(slint::ModelRc::new(slint::VecModel::from(options)));
        ui.set_font_index(index);
        ui.set_font_dialog_open(true);
    });
    let weak = ui.as_weak();
    ui.on_font_picked(move |index| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if index == 0 {
            ui.set_font_override("".into());
            ui.set_editor_font(automatic.clone());
            ui.set_editor_font_weight(automatic_weight);
        } else if let Some(family) = usize::try_from(index)
            .ok()
            .and_then(|index| ui.get_font_families().row_data(index))
        {
            ui.set_font_override(family.clone());
            ui.set_editor_font(family);
            ui.set_editor_font_weight(400);
        }
    });
}

fn bind_editor(ui: &AppWindow, state: &Rc<RefCell<Document>>) {
    bind_context_menu(ui);
    let search = Rc::new(RefCell::new(search::SearchCache::default()));
    let worker = Rc::new(search_worker::Worker::new(ui));
    let syntax_worker = Rc::new(syntax::Worker::new(ui));
    let weak = ui.as_weak();
    ui.on_lines_visibility_changed(move || {
        if let Some(ui) = weak.upgrade() {
            update_lines(&ui);
        }
    });

    let weak = ui.as_weak();
    let syntax_jobs = syntax_worker.clone();
    ui.on_syntax_changed(move || {
        if let Some(ui) = weak.upgrade() {
            syntax::configure(&ui);
            syntax_jobs.submit(&ui);
        }
    });
    syntax::configure(ui);
    syntax_worker.submit(ui);

    let weak = ui.as_weak();
    ui.on_indent_lines(move |reverse| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let selected = selection(&ui);
        if !reverse && selected.anchor == selected.cursor {
            ui.invoke_insert_at_caret("\t".into());
            return;
        }
        let original = ui.get_document_text();
        let (text, selected) = indent::indent(&original, selected, reverse);
        if text == original.as_str() {
            return;
        }
        ui.set_document_text(text.into());
        ui.invoke_select_range(selected.anchor, selected.cursor);
        ui.invoke_edited();
    });

    let history = Rc::new(RefCell::new(history::History::new(ui.get_document_text())));
    let weak = ui.as_weak();
    let doc = state.clone();
    let edits = history.clone();
    let syntax_jobs = syntax_worker.clone();
    ui.on_edited(move || {
        if let Some(ui) = weak.upgrade() {
            let edit = edits
                .borrow_mut()
                .record(ui.get_document_text(), selection(&ui));
            update_lines_edit(&ui, edit);
            refresh_content(&ui, &doc.borrow());
            syntax_jobs.submit(&ui);
        }
    });
    let weak = ui.as_weak();
    let edits = history.clone();
    ui.on_cursor_moved(move || {
        if let Some(ui) = weak.upgrade() {
            if edits
                .borrow_mut()
                .selection(&ui.get_document_text(), selection(&ui))
            {
                update_position(&ui);
            }
        }
    });
    let weak = ui.as_weak();
    let edits = history.clone();
    let matches = search.clone();
    let jobs = worker.clone();
    let syntax_jobs = syntax_worker.clone();
    ui.on_history_reset(move || {
        if let Some(ui) = weak.upgrade() {
            *edits.borrow_mut() = history::History::new(ui.get_document_text());
            matches.borrow_mut().clear();
            jobs.clear();
            syntax_jobs.submit(&ui);
        }
    });
    let weak = ui.as_weak();
    let edits = history.clone();
    let doc = state.clone();
    let syntax_jobs = syntax_worker;
    ui.on_history_command(move |redo| {
        let result = edits.borrow_mut().step(redo);
        if let (Some(ui), Some((text, selection))) = (weak.upgrade(), result) {
            ui.set_document_text(text);
            update_lines(&ui);
            ui.invoke_select_range(selection.anchor, selection.cursor);
            refresh_content(&ui, &doc.borrow());
            syntax_jobs.submit(&ui);
        }
    });
    let weak = ui.as_weak();
    ui.on_insert_at_caret(move |inserted| {
        if let Some(ui) = weak.upgrade() {
            let text = ui.get_document_text();
            let selection = selection(&ui);
            let start = selection.anchor.min(selection.cursor).max(0) as usize;
            let end = selection.anchor.max(selection.cursor).max(0) as usize;
            ui.set_document_text(text.replaced_range(start..end, &inserted));
            let cursor = (start + inserted.len()) as i32;
            ui.invoke_select_range(cursor, cursor);
            ui.invoke_edited();
        }
    });
    let matches = search.clone();
    let jobs = worker.clone();
    let weak = ui.as_weak();
    ui.on_find_next(move |backwards| {
        if let Some(ui) = weak.upgrade() {
            if ui.get_document_text().len() >= search_worker::BACKGROUND_THRESHOLD {
                jobs.submit(&ui, search_worker::Operation::Find(backwards));
            } else {
                jobs.clear();
                find(&ui, backwards, &mut matches.borrow_mut());
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_replace_text(move |all| {
        if let Some(ui) = weak.upgrade() {
            if all && ui.get_document_text().len() >= search_worker::BACKGROUND_THRESHOLD {
                worker.submit(&ui, search_worker::Operation::ReplaceAll);
            } else {
                worker.clear();
                replace(&ui, all);
            }
        }
    });
}

fn arguments() -> Result<Option<PathBuf>, String> {
    let mut path = None;
    let mut positional = false;
    for arg in std::env::args_os().skip(1) {
        if !positional && arg == "--" {
            positional = true;
            continue;
        }
        if !positional && (arg == "--help" || arg == "-h") {
            println!("RPad — a small Material 3 text editor\n\nUsage: rpad [FILE | FOLDER]\n       rpad -- [FILE]\n       sudo rpad /etc/systemd/zram-generator.conf\n\n-h, --help     Show help\n-V, --version  Show version");
            std::process::exit(0);
        }
        if !positional && (arg == "--version" || arg == "-V") {
            println!("RPad {}", env!("CARGO_PKG_VERSION"));
            std::process::exit(0);
        }
        if !positional && arg.to_string_lossy().starts_with('-') {
            return Err(format!("Unknown option: {}", arg.to_string_lossy()));
        }
        if path.is_some() {
            return Err("Open one file per window: rpad [FILE]".into());
        }
        path = Some(PathBuf::from(arg));
    }
    Ok(path)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = arguments().unwrap_or_else(|error| {
        eprintln!("rpad: {error}");
        std::process::exit(2)
    });
    scheduling::lower_priority();
    theme::prepare_sudo_display();
    let folder = path.as_ref().filter(|path| path.is_dir()).cloned();
    let path = path.filter(|_| folder.is_none());
    let initial = if let Some(path) = path {
        Document::open(&path).unwrap_or_else(|error| {
            eprintln!("rpad: {}: {error}", path.display());
            std::process::exit(1)
        })
    } else {
        Document::default()
    };
    let ui = AppWindow::new()?;
    i_slint_core::api::set_xdg_app_id("rpad")?;
    bind_line_metrics(&ui);
    if let Some(font) = font::detect_ui() {
        ui.set_ui_font(font.family.into());
    }

    if let Some(font) = font::detect() {
        ui.set_editor_font(font.family.into());
        ui.set_editor_font_weight(font.weight);
    }
    bind_font_picker(&ui, ui.get_editor_font(), ui.get_editor_font_weight());
    keymap::bind_ui(&ui);
    keymap::install(&ui, keymap::Keymap::default());
    bind_minimap(&ui);

    let settings_path = settings::path();
    let mut saved_settings =
        settings::Settings::load(&settings_path, settings::Settings::capture(&ui));
    saved_settings.apply(&ui);
    let window_settings = Rc::new(RefCell::new(saved_settings.clone()));
    let timer_settings = window_settings.clone();

    let settings_timer = slint::Timer::default();
    let settings_ui = ui.as_weak();
    let timer_path = settings_path.clone();
    settings_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(500),
        move || {
            let Some(ui) = settings_ui.upgrade() else {
                return;
            };
            let current =
                settings::Settings::capture_preserving_window(&ui, &timer_settings.borrow());
            *timer_settings.borrow_mut() = current.clone();

            if current == saved_settings {
                return;
            }

            match current.save(&timer_path) {
                Ok(()) => saved_settings = current,
                Err(error) => ui.set_status(format!("Could not save settings: {error}").into()),
            }
        },
    );
    let state = Rc::new(RefCell::new(Document::default()));
    install_document(&ui, &state, initial);
    // File reads and portal queries run away from the event loop. Reapply only changed palettes.
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let mut previous = None;
        let mut reader = theme::Reader::default();
        loop {
            let colors = reader.read();
            if previous.as_ref() != Some(&colors) {
                let first = previous.is_none();
                previous = Some(colors.clone());
                let weak = weak.clone();
                if slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        if !first && ui.get_smooth_caret() && ui.window().is_visible() {
                            cross_fade_theme(&ui);
                        }
                        theme::apply(&ui, &colors);
                    }
                })
                .is_err()
                {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
    bind_editor(&ui, &state);
    let mut recovery = if std::env::var_os("RPAD_DISABLE_RECOVERY").is_none() {
        match recovery::Session::start(&ui, &settings_path) {
            Ok(session) => Some(session),
            Err(error) => {
                eprintln!("rpad: recovery unavailable: {error}");
                None
            }
        }
    } else {
        None
    };
    let controller = controller::Controller::new(&ui, state.clone());
    bind_folder(&ui, &controller);
    if let Some(folder) = folder {
        controller.folder.borrow_mut().open(folder);
        show_folder(&ui, &controller.folder.borrow());
    }
    let handler = controller.clone();
    ui.on_action(move |action| handler.request(&action));
    let handler = controller.clone();
    ui.on_dialog_response(move |response| handler.respond(&response));
    let handler = controller.clone();
    ui.window()
        .on_close_requested(move || handler.close_requested());
    let weak = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(30), move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_select_range(0, 0);
        }
    });
    ui.run()?;
    if let Some(session) = recovery.take() {
        session.finish();
    }
    settings_timer.stop();

    if let Err(error) =
        settings::Settings::capture_preserving_window(&ui, &window_settings.borrow())
            .save(&settings_path)
    {
        eprintln!("rpad: could not save settings: {error}");
    }

    Ok(())
}

#[cfg(test)]
mod editor_tests {
    use super::*;
    use std::time::Duration;
    fn advance(ms: u64) {
        // Flush reactive Timer::running changes before moving the mock clock.
        i_slint_backend_testing::mock_elapsed_time(Duration::ZERO);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
    }
    slint::slint! {
        import { AnimatedLineNumber } from "ui/line-number.slint";
        export component NumberFadeTest inherits Window {
            width: 100px; height: 40px;
            in-out property <bool> shown: true;
            in-out property <bool> animated: true;
            out property <float> alpha: number.opacity;
            number := AnimatedLineNumber { text: "2"; shown: root.shown; animated: root.animated; }
        }
    }

    mod frame_pacing {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/vendor/i-slint-backend-winit/frame_pacing.rs"
        ));
    }

    #[test]
    #[ignore = "requires a display and SLINT_EMIT_DEBUG_INFO=1"]
    fn real_font_gutter_matches_editor_line_positions() {
        use i_slint_backend_testing::ElementHandle;

        let ui = AppWindow::new().unwrap();
        bind_line_metrics(&ui);
        ui.set_smooth_caret(false);
        ui.show().unwrap();

        let test_ui = ui.clone_strong();
        slint::Timer::single_shot(std::time::Duration::from_millis(100), move || {
            let ui = test_ui;
            let mut fonts = vec![
                ("JetBrains Mono Nerd Font".to_owned(), 400),
                ("Noto Sans Mono".to_owned(), 400),
                ("DejaVu Sans Mono".to_owned(), 400),
                ("Liberation Mono".to_owned(), 400),
                ("Missing RPad Font".to_owned(), 400),
            ];
            if let Some(font) = font::detect() {
                fonts.push((font.family, font.weight));
            }

            for (family, weight) in fonts {
                ui.set_editor_font(family.clone().into());
                ui.set_editor_font_weight(weight);

                for size in [13, 16, 19] {
                    ui.set_font_pixels(size);

                    for wrap in [false, true] {
                        ui.set_wrap_lines(wrap);
                        let lines: Vec<String> = (1..=40)
                            .map(|line| {
                                if line % 3 == 0 {
                                    String::new()
                                } else if wrap && line % 5 == 0 {
                                    "A long wrapped line with spaces. ".repeat(12)
                                } else {
                                    format!("{line} 🦀")
                                }
                            })
                            .collect();
                        let lines = std::env::var_os("RPAD_TEST_DOCUMENT")
                            .map(|path| {
                                std::fs::read_to_string(path)
                                    .unwrap()
                                    .split('\n')
                                    .map(str::to_owned)
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or(lines);
                        let text = lines.join("\n");
                        ui.set_document_text(text.clone().into());
                        update_lines(&ui);
                        ui.invoke_select_range(0, 0);
                        ui.window().take_snapshot().unwrap();
                        let numbers: Vec<_> =
                            ElementHandle::find_by_element_id(&ui, "AppWindow::number").collect();
                        assert!(!numbers.is_empty());
                        let editor = ElementHandle::find_by_element_id(&ui, "AppWindow::editor")
                            .next()
                            .unwrap();
                        let mut offset = 0;

                        for (number, line) in numbers.iter().zip(&lines) {
                            ui.invoke_select_range(offset, offset);
                            let number_y = number.absolute_position().y;
                            let text_y = editor.absolute_position().y + ui.get_caret_y();
                            assert!((number_y - text_y).abs() < 1.1,
                            "{family}, {size}px, wrap={wrap}, offset={offset}: gutter={number_y}, text={text_y}");
                            offset += line.len() as i32 + 1;
                        }

                        let last_start = (text.len() - lines.last().unwrap().len()) as i32;
                        ui.invoke_select_range(last_start, last_start);
                        ui.window().take_snapshot().unwrap();
                        let last_number =
                            ElementHandle::find_by_element_id(&ui, "AppWindow::number")
                                .last()
                                .unwrap();
                        let last_text_y = editor.absolute_position().y + ui.get_caret_y();
                        assert!(
                            (last_number.absolute_position().y - last_text_y).abs() < 1.1,
                            "last row drift: {family}, {size}px, wrap={wrap}"
                        );
                    }
                }
            }

            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop().unwrap();

        ui.hide().unwrap();
    }

    #[test]
    #[ignore = "requires a display"]
    fn real_paragraph_cache_matches_fresh_render_after_edits_and_style_changes() {
        let ui = AppWindow::new().unwrap();
        ui.set_smooth_caret(false);
        ui.set_show_lines(false);
        ui.set_document_name("sample.lua".into());
        bind_line_metrics(&ui);
        let state = Rc::new(RefCell::new(Document::default()));
        bind_editor(&ui, &state);
        ui.show().unwrap();
        let test_ui = ui.clone_strong();
        slint::Timer::single_shot(Duration::from_millis(100), move || {
            let ui = test_ui;
            let adapter = i_slint_core::window::WindowInner::from_pub(ui.window()).window_adapter();
            let cache = adapter.renderer().text_layout_cache().unwrap();
            for font in ["Noto Sans Mono", "DejaVu Sans Mono"] {
                ui.set_editor_font(font.into());
                for size in [13, 19] {
                    ui.set_font_pixels(size);
                    for wrap in [true, false] {
                        ui.set_wrap_lines(wrap);
                        for dark in [false, true] {
                            ui.set_dark_theme(dark);
                            for prefix in ["--[[", "-- comment", "local emoji = '🦀ğ'", ""] {
                                let original = format!(
                                    "{prefix}\n\tlocal value = 42\n--]]\n{}\nنص عربي\n",
                                    "long wrapped text ".repeat(30)
                                );
                                ui.set_document_text(original.into());
                                ui.invoke_select_range(3, 20);
                                ui.window().take_snapshot().unwrap();
                                let warm = ui.window().take_snapshot().unwrap();
                                let (entries, bytes, order, _) = cache.paragraph_memo_usage();
                                assert!(entries <= 4096 && bytes <= 32 * 1024 * 1024);
                                assert!(order <= entries * 4 + 64);
                                cache.clear_all();
                                ui.window().request_redraw();
                                let fresh = ui.window().take_snapshot().unwrap();
                                assert_eq!(
                                    warm.as_slice(),
                                    fresh.as_slice(),
                                    "{font} {size} wrap={wrap} dark={dark} prefix={prefix}"
                                );
                            }
                        }
                    }
                }
            }
            // Exercise eviction beyond both the entry and estimated byte budgets.
            let large = (0..5000)
                .map(|index| format!("local cached_name_{index} = {index} -- cache budget test\n"))
                .collect::<String>();
            ui.set_document_text(large.clone().into());
            ui.window().take_snapshot().unwrap();
            ui.set_document_text(format!("-- changed prefix\n{large}").into());
            ui.invoke_select_range(0, 0);
            let warm = ui.window().take_snapshot().unwrap();
            let (entries, bytes, order, _) = cache.paragraph_memo_usage();
            assert!(entries <= 4096 && bytes <= 32 * 1024 * 1024);
            assert!(order <= entries * 4 + 64);
            cache.clear_all();
            assert_eq!(cache.paragraph_memo_usage(), (0, 0, 0, 0));
            ui.window().request_redraw();
            let fresh = ui.window().take_snapshot().unwrap();
            assert_eq!(warm.as_slice(), fresh.as_slice());
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop().unwrap();
        ui.hide().unwrap();
    }

    #[test]
    #[ignore = "requires a display and RPAD_PERF_FILE"]
    #[rustfmt::skip]
    fn large_file_paged_layout_navigation()
    {
        let ui = AppWindow::new().unwrap();
        ui.set_smooth_caret(false);
        bind_line_metrics(&ui);
        let state = Rc::new(RefCell::new(Document::default()));
        bind_editor(&ui, &state);
        let path = std::path::PathBuf::from(std::env::var("RPAD_PERF_FILE").unwrap());
        let started = std::time::Instant::now();
        let document = Document::open(&path).unwrap();
        install_document(&ui, &state, document);
        ui.show().unwrap();
        let test_ui = ui.clone_strong();
        slint::Timer::single_shot(Duration::from_millis(100), move || {
            let ui = test_ui;
            let text = ui.get_document_text();
            eprintln!("large-file first-frame elapsed: {:?}", started.elapsed());
            for offset in [0, text.len() / 2, text.len()]
            {
                let mut boundary = offset;
                while !text.is_char_boundary(boundary)
                {
                    boundary -= 1;
                }
                ui.invoke_select_range(boundary as i32, boundary as i32);
                ui.window().take_snapshot().unwrap();
                eprintln!("large-file cursor={boundary} elapsed={:?}", started.elapsed());
            }
            ui.set_wrap_lines(false);
            ui.window().take_snapshot().unwrap();
            ui.set_wrap_lines(true);
            ui.window().take_snapshot().unwrap();
            assert_eq!(ui.get_document_text(), text);
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop().unwrap();
        ui.hide().unwrap();
    }

    #[test]
    #[ignore = "requires a display; reports full edit-to-snapshot timing"]
    fn editor_performance_sample() {
        let ui = AppWindow::new().unwrap();
        ui.set_smooth_caret(false);
        ui.set_document_name("sample.lua".into());
        ui.set_document_path("sample.lua".into());
        ui.set_show_lines(false);
        bind_line_metrics(&ui);
        let state = Rc::new(RefCell::new(Document::default()));
        bind_editor(&ui, &state);
        let count = std::env::var("RPAD_PERF_LINES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(1000);
        let original = (0..count)
            .map(|line| format!("local value_{line} = {line} -- cached paragraph\n"))
            .collect::<String>();
        ui.set_document_text(original.clone().into());
        ui.invoke_history_reset();
        update_lines(&ui);
        ui.show().unwrap();
        let test_ui = ui.clone_strong();
        slint::Timer::single_shot(Duration::from_millis(100), move || {
            let ui = test_ui;
            ui.window().take_snapshot().unwrap();
            let mut samples = Vec::new();
            for round in 0..12 {
                let changed = format!("local changed = {round}\n{original}");
                let started = std::time::Instant::now();
                ui.set_document_text(changed.into());
                ui.invoke_select_range(5, 5);
                ui.invoke_edited();
                ui.window().take_snapshot().unwrap();
                samples.push(started.elapsed().as_secs_f64() * 1000.);
            }
            samples.sort_by(f64::total_cmp);
            ui.set_search_text("local".into());
            let started = std::time::Instant::now();
            for _ in 0..500 {
                ui.invoke_find_next(false);
            }
            eprintln!(
                "RPAD_PERF lines={count} edit_snapshot_median_ms={:.3} find_500_ms={:.3}",
                samples[samples.len() / 2],
                started.elapsed().as_secs_f64() * 1000.
            );
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop().unwrap();
        ui.hide().unwrap();
    }

    #[test]
    #[ignore = "requires a display and SLINT_EMIT_DEBUG_INFO=1"]
    fn real_tabs_syntax_colors_and_block_indent() {
        let ui = AppWindow::new().unwrap();
        let original = "a\tb\nab\tc\n\tlocal value = 42\n-- comment\n";
        ui.set_document_name("test.lua".into());
        ui.set_document_path("test.lua".into());
        ui.set_document_text(original.into());
        ui.set_smooth_caret(false);
        bind_line_metrics(&ui);
        let mut document = Document::default();
        document.path = Some("test.lua".into());
        let state = Rc::new(RefCell::new(document));
        bind_editor(&ui, &state);
        update_lines(&ui);
        ui.show().unwrap();
        let test_ui = ui.clone_strong();
        slint::Timer::single_shot(Duration::from_millis(100), move || {
            let ui = test_ui;
            ui.invoke_select_range(1, 1);
            let cell = ui.get_caret_x();
            ui.invoke_select_range(2, 2);
            let stop = ui.get_caret_x();
            assert!(
                (stop - cell * 4.).abs() < 0.2,
                "tab={stop}, space cell={cell}"
            );
            ui.invoke_select_range(7, 7);
            assert!((ui.get_caret_x() - stop).abs() < 0.2);
            ui.invoke_select_range(10, 10);
            assert!((ui.get_caret_x() - stop).abs() < 0.2);
            ui.invoke_select_range(0, 0);
            let snapshot = ui.window().take_snapshot().unwrap();
            let mut cache = i_slint_core::syntax_highlight::SyntaxCache::default();
            let spans = cache.update(&original.into(), "test.lua".into(), true);
            let mut matched = std::collections::HashSet::new();
            for color in spans
                .iter()
                .flat_map(|line| line.iter().map(|span| span.color))
            {
                if snapshot.as_slice().iter().any(|pixel| {
                    pixel.r.abs_diff(color.red()) < 3
                        && pixel.g.abs_diff(color.green()) < 3
                        && pixel.b.abs_diff(color.blue()) < 3
                }) {
                    matched.insert((color.red(), color.green(), color.blue()));
                }
            }
            assert!(
                matched.len() >= 2,
                "syntax colors not rendered: {matched:?}"
            );
            assert_eq!(ui.get_document_text().as_str(), original);
            ui.invoke_select_range(0, 3);
            ui.invoke_indent_lines(false);
            assert!(ui.get_document_text().starts_with("\ta\tb"));
            ui.invoke_history_command(false);
            assert_eq!(ui.get_document_text().as_str(), original);
            ui.invoke_history_command(true);
            ui.window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                    text: slint::platform::Key::Backtab.into(),
                });
            assert_eq!(ui.get_document_text().as_str(), original);
            // Tabs must paint exactly like blank spaces, not a missing-glyph box.
            ui.set_document_text("\t\t\t\t".into());
            ui.invoke_select_range(0, 0);
            let tabs = ui.window().take_snapshot().unwrap();
            ui.set_document_text("                ".into());
            ui.invoke_select_range(0, 0);
            let spaces = ui.window().take_snapshot().unwrap();
            let origin = i_slint_backend_testing::ElementHandle::find_by_element_id(
                &ui,
                "AppWindow::editor",
            )
            .next()
            .unwrap()
            .absolute_position();
            let scale = ui.window().scale_factor();
            let left = (origin.x * scale) as usize + 3;
            let top = (origin.y * scale) as usize;
            let width = tabs.width() as usize;
            for y in top..top + (ui.get_font_pixels() as f32 * 1.5 * scale) as usize {
                for x in left..left + (cell * 16. * scale) as usize - 4 {
                    assert_eq!(
                        tabs.as_slice()[y * width + x],
                        spaces.as_slice()[y * width + x],
                        "tab paints ink at {x},{y}"
                    );
                }
            }
            ui.set_document_text("\t\t\t\t".into());
            ui.invoke_select_range(2, 4);
            let selected_tabs = ui.window().take_snapshot().unwrap();
            assert_eq!(ui.get_document_text().as_str(), "\t\t\t\t");
            ui.set_document_text("                ".into());
            ui.invoke_select_range(8, 16);
            let selected_spaces = ui.window().take_snapshot().unwrap();
            for tab in 0..4 {
                let mut different = 0;
                let start = (origin.x * scale + cell * 4. * tab as f32 * scale) as usize + 1;
                let end = (origin.x * scale + cell * 4. * (tab + 1) as f32 * scale) as usize - 1;
                for y in top..top + (ui.get_font_pixels() as f32 * 1.5 * scale) as usize {
                    for x in start..end {
                        different += usize::from(
                            selected_tabs.as_slice()[y * width + x]
                                != selected_spaces.as_slice()[y * width + x],
                        );
                    }
                }
                if tab < 2 {
                    assert_eq!(different, 0, "unselected tab {tab} is marked");
                } else {
                    assert!(
                        different > 8,
                        "selected tab {tab} has no arrow: {different}"
                    );
                }
            }
            ui.set_document_text("\t\t\t\t".into());
            ui.invoke_select_range(4, 2);
            let backwards = ui.window().take_snapshot().unwrap();
            for y in top..top + (ui.get_font_pixels() as f32 * 1.5 * scale) as usize {
                for x in left..left + (cell * 16. * scale) as usize - 4 {
                    assert_eq!(
                        backwards.as_slice()[y * width + x],
                        selected_tabs.as_slice()[y * width + x]
                    );
                }
            }
            if let Some(path) = std::env::var_os("RPAD_TAB_MARKER_CAPTURE") {
                let mut image =
                    format!("P6\n{} {}\n255\n", backwards.width(), backwards.height()).into_bytes();
                for pixel in backwards.as_slice() {
                    image.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
                }
                std::fs::write(path, image).unwrap();
            }
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop().unwrap();
        ui.hide().unwrap();
    }

    #[test]
    fn editor_context_menu_and_font_picker_preserve_state() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let state = Rc::new(RefCell::new(Document::default()));
        bind_editor(&ui, &state);
        ui.set_document_text("hello world".into());
        ui.invoke_select_range(0, 5);
        ui.invoke_open_context_menu(100., 100.);
        assert_eq!(ui.get_menu(), 4);
        assert_eq!((ui.get_anchor_offset(), ui.get_cursor_offset()), (0, 5));

        bind_font_picker(&ui, "Automatic Mono".into(), 500);
        ui.set_font_families(slint::ModelRc::new(slint::VecModel::from(vec![
            "Automatic".into(),
            "Test Mono".into(),
        ])));
        ui.invoke_font_picked(1);
        assert_eq!(ui.get_editor_font(), "Test Mono");
        assert_eq!(ui.get_font_override(), "Test Mono");
        let settings = settings::Settings::capture(&ui);
        ui.invoke_font_picked(0);
        assert_eq!(ui.get_editor_font(), "Automatic Mono");
        assert_eq!(ui.get_editor_font_weight(), 500);
        settings.apply(&ui);
        assert_eq!(ui.get_editor_font(), "Test Mono");
    }

    #[test]
    fn display_refresh_interval_never_exceeds_180_fps() {
        let render_interval = |refresh| frame_pacing::render_interval_with_limit(refresh, 180_000);
        assert_eq!(render_interval(Some(60_000)).as_nanos(), 16_666_667);
        assert_eq!(render_interval(Some(120_000)).as_nanos(), 8_333_334);
        assert_eq!(render_interval(Some(180_000)).as_nanos(), 5_555_556);
        assert_eq!(
            render_interval(Some(240_000)),
            render_interval(Some(180_000))
        );
        assert_eq!(render_interval(Some(59_940)).as_nanos(), 16_683_351);
        assert_eq!(render_interval(None), render_interval(Some(60_000)));
        assert_eq!(render_interval(Some(0)), render_interval(None));
        assert_eq!(
            frame_pacing::render_interval_with_limit(Some(500_000), 500_000).as_nanos(),
            2_000_000
        );
        assert_eq!(
            frame_pacing::render_interval_with_limit(Some(240_000), u32::MAX).as_nanos(),
            4_166_667
        );
        // Keep the actual environment-aware path covered as well.
        assert!(frame_pacing::render_interval(None).as_nanos() > 0);
    }

    #[test]
    fn find_button_toggles_but_shortcut_open_keeps_search_visible() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        ui.invoke_toggle_find();
        assert!(ui.get_find_open());
        ui.invoke_open_find();
        assert!(ui.get_find_open());
        ui.invoke_toggle_find();
        assert!(!ui.get_find_open());
    }

    #[test]
    fn number_fades_in_slowly_and_fades_out_quickly() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = NumberFadeTest::new().unwrap();
        ui.show().unwrap();
        assert_eq!(ui.get_alpha(), 0.);
        advance(1);
        advance(1);
        advance(45);
        let early = ui.get_alpha();
        advance(45);
        let middle = ui.get_alpha();
        assert!(early > 0. && early < middle && middle < 0.5);
        assert!(middle - early > early, "fade-in must accelerate");
        advance(200);
        assert_eq!(ui.get_alpha(), 1.);
        ui.set_shown(false);
        advance(45);
        let leaving = ui.get_alpha();
        assert!(leaving > 0. && leaving < 1.);
        assert!(
            1. - leaving > early,
            "fade-out must start faster than fade-in"
        );
        advance(200);
        assert_eq!(ui.get_alpha(), 0.);
        ui.hide().unwrap();
    }

    #[test]
    fn disabling_number_animation_finishes_active_and_future_fades() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = NumberFadeTest::new().unwrap();
        ui.show().unwrap();
        advance(45);
        ui.set_animated(false);
        advance(1);
        assert_eq!(ui.get_alpha(), 1.);

        ui.set_shown(false);
        advance(1);
        assert_eq!(ui.get_alpha(), 0.);

        ui.set_shown(true);
        advance(1);
        assert_eq!(ui.get_alpha(), 1.);
        ui.hide().unwrap();
    }

    #[test]
    fn rapid_numbers_animate_even_before_their_first_opacity_read() {
        i_slint_backend_testing::init_no_event_loop();
        let mut numbers = Vec::new();
        for _ in 0..5 {
            let ui = NumberFadeTest::new().unwrap();
            ui.show().unwrap();
            numbers.push(ui);
            advance(25);
        }
        // A late first render must see five different intermediate opacities,
        // never a skipped transition caused by a lazily evaluated binding.
        let alphas: Vec<_> = numbers.iter().map(NumberFadeTest::get_alpha).collect();
        assert!(alphas.iter().all(|a| *a > 0. && *a < 1.), "{alphas:?}");
        assert!(alphas.windows(2).all(|pair| pair[0] > pair[1]));
        advance(200);
        for number in numbers {
            assert_eq!(number.get_alpha(), 1.);
            number.hide().unwrap();
        }
    }

    #[test]
    fn deleted_numbers_stay_until_faded_and_rapid_reinsert_is_preserved() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        ui.set_document_text("one\ntwo\nthree".into());
        update_lines(&ui);
        let handle = ui.get_document_lines();
        ui.set_document_text("one".into());
        update_lines(&ui);
        assert_eq!(handle.row_count(), 3);
        assert!(!handle.row_data(1).unwrap().shown);
        advance(90);
        assert_eq!(handle.row_count(), 3);
        ui.set_document_text("one\ntwo".into());
        update_lines(&ui);
        assert!(handle.row_data(1).unwrap().shown);
        advance(120);
        assert_eq!(
            handle.row_count(),
            3,
            "old removal must not truncate a newer fade"
        );
        advance(100);
        assert_eq!(handle.row_count(), 2);
        ui.set_document_text("ONE\ntwo".into());
        update_lines(&ui);
        assert_eq!(
            handle,
            ui.get_document_lines(),
            "typing must keep the same model"
        );
    }

    #[test]
    fn character_fades_keep_separate_ages_and_deleted_text_never_brightens() {
        use i_slint_core::items::text_fade::TextFadeState;
        let mut effects = TextFadeState::default();
        effects.record("", "a", 0, Some(0..0));
        effects.record("a", "ab", 40, Some(1..1));
        assert_eq!(effects.insertions.len(), 2);
        assert!(effects.insertions[0].opacity(80) > effects.insertions[1].opacity(80));
        assert!((effects.insertions[0].opacity(90) - 0.25).abs() < 0.001);
        let opacity_at_delete = effects.insertions[1].opacity(80);
        effects.record("ab", "a", 80, Some(1..2));
        assert_eq!(effects.insertions.len(), 1);
        let ghost = &effects.deletions[0];
        assert_eq!(&ghost.text[ghost.range.clone()], "b");
        let frozen = ghost.insertions.iter().find(|i| i.range == (1..2)).unwrap();
        assert_eq!(frozen.opacity(ghost.started), opacity_at_delete);
        assert!(ghost.opacity(125) < 1. && ghost.opacity(125) > 0.);
        effects.prune(260);
        assert!(effects.insertions.is_empty() && effects.deletions.is_empty());
    }

    #[test]
    fn character_fade_offsets_follow_unicode_edits_and_repeated_characters() {
        use i_slint_core::items::text_fade::TextFadeState;
        let mut effects = TextFadeState::default();
        effects.record("", "ğab", 0, Some(0..0));
        effects.record("ğab", "öğab", 10, Some(0..0));
        assert_eq!(effects.insertions[0].range, 2..6);
        assert_eq!(effects.insertions[1].range, 0..2);
        for insertion in &effects.insertions {
            assert!("öğab".get(insertion.range.clone()).is_some());
        }
        effects.clear();
        effects.record("aaa", "aaaa", 20, Some(0..0));
        assert_eq!(
            effects.insertions[0].range,
            0..1,
            "fade the typed a, not the last a"
        );
        effects.clear();
        assert!(effects.insertions.is_empty() && effects.deletions.is_empty());
    }

    #[test]
    fn zero_width_disables_native_caret_without_disabling_editing_geometry() {
        i_slint_backend_testing::init_no_event_loop();
        let input = Box::pin(i_slint_core::items::TextInput::default());
        input.enabled.set(true);
        input.cursor_visible.set(true);
        input.text.set("text".into());
        input
            .text_cursor_width
            .set(i_slint_core::lengths::LogicalLength::new(0.));
        assert!(input
            .as_ref()
            .visual_representation()
            .cursor_position
            .is_none());
        input
            .text_cursor_width
            .set(i_slint_core::lengths::LogicalLength::new(2.));
        assert_eq!(
            input.as_ref().visual_representation().cursor_position,
            Some(0)
        );
    }

    #[test]
    fn closing_folder_rows_leave_before_they_are_removed() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let row = |path: &str| SideRow {
            path: path.into(),
            ..Default::default()
        };
        let paths = |model: &slint::VecModel<SideRow>| -> Vec<(String, bool)> {
            model
                .iter()
                .map(|r| (r.path.to_string(), r.leaving))
                .collect()
        };
        let model = Rc::new(slint::VecModel::from(vec![
            row("a"),
            row("a/1"),
            row("a/2"),
            row("b"),
        ]));
        ui.set_tree(model.clone().into());

        // Closing "a" keeps its row and marks its children, which go once the timer fires.
        sync_rows(&ui, &model, vec![row("a"), row("b")]);
        let leaving = |p: &str, l: bool| (p.to_owned(), l);
        assert_eq!(
            paths(&model),
            [
                leaving("a", false),
                leaving("a/1", true),
                leaving("a/2", true),
                leaving("b", false)
            ]
        );
        // Opening it again before then brings the same rows back.
        sync_rows(
            &ui,
            &model,
            vec![row("a"), row("a/1"), row("a/2"), row("b")],
        );
        assert!(model.iter().all(|r| !r.leaving));
        sync_rows(&ui, &model, vec![row("a"), row("b"), row("b/1")]);
        advance(300);
        assert_eq!(
            paths(&model),
            [
                leaving("a", false),
                leaving("b", false),
                leaving("b/1", false)
            ]
        );

        // Without smooth animations rows go at once.
        ui.set_smooth_caret(false);
        sync_rows(&ui, &model, vec![row("b")]);
        assert_eq!(paths(&model), [leaving("b", false)]);
    }

    #[test]
    fn caret_advances_on_frames_shorter_than_eight_milliseconds() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        ui.show().unwrap();
        ui.invoke_focus_editor();
        advance(1);
        ui.invoke_move_caret(100., 50.);
        let before = ui.get_smooth_x();

        advance(5);

        assert!(ui.get_smooth_x() > before);
        assert!(ui.get_smooth_x() < 100.);
        ui.set_smooth_caret(false);
        advance(1);
        assert_eq!(ui.get_smooth_x(), 100.);
        ui.hide().unwrap();
    }

    #[test]
    fn typing_replacement_undo_document_switch_and_caret_animation() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let state = Rc::new(RefCell::new(Document::default()));
        bind_editor(&ui, &state);
        ui.window().set_size(slint::LogicalSize::new(980.0, 700.0));
        ui.show().unwrap();
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
        ui.invoke_focus_editor();
        advance(1);
        assert!(ui.get_caret_focused(), "editor should have focus");
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: "alpha beta alpha".into(),
            });
        advance(1);
        assert_eq!(ui.get_document_text(), "alpha beta alpha");
        assert!(ui.get_dirty());
        ui.set_search_text("alpha".into());
        ui.set_replacement_text("Türkçe".into());
        replace(&ui, true);
        advance(1);
        assert_eq!(ui.get_document_text(), "Türkçe beta Türkçe");
        ui.invoke_edit_command("undo".into());
        advance(1);
        assert_eq!(ui.get_document_text(), "alpha beta alpha");
        ui.invoke_edit_command("redo".into());
        advance(1);
        assert_eq!(ui.get_document_text(), "Türkçe beta Türkçe");
        ui.invoke_select_range(0, 0);
        advance(100);
        let origin = ui.get_smooth_x();
        ui.invoke_select_range(7, 7);
        let target = ui.get_caret_x();
        assert!(target > origin);
        let immediate = ui.get_smooth_x();
        assert!(immediate < target, "caret should not teleport");
        advance(40);
        let halfway = ui.get_smooth_x();
        assert!(
            halfway > immediate && halfway < target,
            "caret must interpolate: origin={origin} immediate={immediate} halfway={halfway} target={target}"
        );
        advance(220);
        assert!((ui.get_smooth_x() - target).abs() < 0.1);

        // Horizontal and vertical moves must have the same normalized response.
        let x0 = ui.get_smooth_x();
        let y0 = ui.get_smooth_y();
        ui.invoke_move_caret(x0 + 80., y0 + 24.);
        advance(8);
        let x_fraction = (ui.get_smooth_x() - x0) / 80.;
        let y_fraction = (ui.get_smooth_y() - y0) / 24.;
        assert!(x_fraction > 0. && x_fraction < 1.);
        assert!((x_fraction - y_fraction).abs() < 0.0001);
        let x_previous = ui.get_smooth_x();
        let y_previous = ui.get_smooth_y();
        ui.invoke_move_caret(x0 - 40., y0 - 48.);
        assert_eq!(ui.get_smooth_x(), x_previous);
        assert_eq!(ui.get_smooth_y(), y_previous);
        advance(8);
        assert!(ui.get_smooth_x() < x_previous && ui.get_smooth_y() < y_previous);
        advance(300);
        assert!((ui.get_smooth_y() - ui.get_caret_y()).abs() < 0.01);

        // Exercise real line navigation, not just synthetic coordinates.
        ui.invoke_insert_at_caret("\nsecond line\nthird line".into());
        ui.invoke_select_range(0, 0);
        advance(300);
        let old_y = ui.get_smooth_y();
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: slint::platform::Key::DownArrow.into(),
            });
        let down_target = ui.get_caret_y();
        assert!(down_target > old_y);
        assert_eq!(ui.get_smooth_y(), old_y);
        advance(8);
        let down_step = ui.get_smooth_y();
        assert!(down_step > old_y && down_step < down_target);
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: slint::platform::Key::UpArrow.into(),
            });
        assert_eq!(ui.get_smooth_y(), down_step);
        advance(8);
        assert!(ui.get_smooth_y() < down_step);
        advance(300);
        advance(600);
        advance(600);
        advance(180);
        let alpha = ui.get_blink();
        assert!(
            alpha > 0.08 && alpha < 1.,
            "blink must fade through intermediate opacity: {alpha}"
        );
        ui.invoke_insert_at_caret("\tfirst\r\n".into());
        ui.set_search_text("first".into());
        ui.set_replacement_text("second".into());
        replace(&ui, true);
        advance(1);
        assert!(ui.get_document_text().contains("\tsecond\r\n"));
        ui.invoke_edit_command("undo".into());
        advance(1);
        assert!(ui.get_document_text().contains("\tfirst\r\n"));
        install_document(&ui, &state, Document::default());
        advance(1);
        ui.invoke_edit_command("undo".into());
        advance(1);
        assert_eq!(
            ui.get_document_text(),
            "",
            "undo must not leak the preceding document"
        );
        ui.hide().unwrap();
    }

    #[test]
    fn replace_highlights_result_and_reports_status() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        let state = Rc::new(RefCell::new(Document::default()));
        bind_editor(&ui, &state);
        ui.window().set_size(slint::LogicalSize::new(980.0, 700.0));
        ui.show().unwrap();
        advance(1);

        // Spaces and tabs must be replaced just like any other substring.
        ui.set_document_text("a b\tc\td".into());
        ui.set_search_text(" ".into());
        ui.set_replacement_text("X".into());
        replace(&ui, true);
        advance(1);
        assert_eq!(ui.get_document_text(), "aXb\tc\td");

        // Single replace must highlight the just-replaced region (start..end),
        // not collapse to a bare caret.
        ui.set_document_text("a b\tc".into());
        ui.set_search_text("\t".into());
        ui.set_replacement_text("Y".into());
        ui.invoke_select_range(3, 4);
        replace(&ui, false);
        advance(1);
        assert_eq!(ui.get_document_text(), "a bYc");
        assert_eq!((ui.get_anchor_offset(), ui.get_cursor_offset()), (3, 4));
        assert_eq!(ui.get_search_status(), "1 replaced");

        // Replace all must highlight the first replacement and report a count.
        ui.set_document_text("a\tb".into());
        ui.set_search_text("\t".into());
        ui.set_replacement_text("Z".into());
        replace(&ui, true);
        advance(1);
        assert_eq!(ui.get_document_text(), "aZb");
        assert_eq!((ui.get_anchor_offset(), ui.get_cursor_offset()), (1, 2));
        assert_eq!(ui.get_search_status(), "1 replaced");

        // Replace all reports the real match count.
        ui.set_document_text("alpha beta alpha".into());
        ui.set_search_text("alpha".into());
        ui.set_replacement_text("Q".into());
        replace(&ui, true);
        advance(1);
        assert_eq!(ui.get_document_text(), "Q beta Q");
        assert_eq!((ui.get_anchor_offset(), ui.get_cursor_offset()), (0, 1));
        assert_eq!(ui.get_search_status(), "2 replaced");

        // A single replace when the selection does not match reports no match.
        ui.set_document_text("hello".into());
        ui.set_search_text("x".into());
        ui.set_replacement_text("y".into());
        ui.invoke_select_range(0, 1);
        replace(&ui, false);
        advance(1);
        assert_eq!(ui.get_document_text(), "hello");
        assert_eq!(ui.get_search_status(), "No match");

        ui.hide().unwrap();
    }
}
