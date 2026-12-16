// Rebindable application shortcuts. Clipboard keys stay with the text input.
use crate::{AppWindow, ShortcutRow};
use slint::ComponentHandle;
use std::cell::RefCell;

thread_local! {
    static CURRENT: RefCell<Keymap> = RefCell::new(Keymap::default());
}

pub fn current() -> Keymap {
    CURRENT.with(|map| map.borrow().clone())
}

/// Makes `map` the live key map and shows it in the menus and the dialog.
pub fn install(ui: &AppWindow, map: Keymap) {
    let rows: Vec<ShortcutRow> = COMMANDS
        .iter()
        .zip(&map.keys)
        .map(|((id, label, _), keys)| ShortcutRow {
            id: (*id).into(),
            label: (*label).into(),
            keys: display(keys).into(),
        })
        .collect();
    CURRENT.with(|current| *current.borrow_mut() = map);
    ui.set_shortcuts(slint::ModelRc::new(slint::VecModel::from(rows)));
    ui.set_shortcut_revision(ui.get_shortcut_revision().wrapping_add(1));
}

pub fn bind_ui(ui: &AppWindow) {
    ui.on_key_combo(|text, control, alt, shift, meta| {
        combo(&text, control, alt, shift, meta).into()
    });
    ui.on_command_for(|keys| CURRENT.with(|map| map.borrow().command(&keys).into()));
    ui.on_keys_for(|command, _| CURRENT.with(|map| display(map.borrow().keys(&command)).into()));
    let weak = ui.as_weak();
    ui.on_bind_shortcut(move |command, keys| {
        let Some(ui) = weak.upgrade() else { return };
        let mut map = current();
        let lost = map.bind(&command, &keys);
        install(&ui, map);
        if let Some(lost) = lost {
            let label = COMMANDS
                .iter()
                .find(|(id, _, _)| *id == lost)
                .map_or("", |c| c.1);
            ui.set_status(format!("{} moved from {label}", display(&keys)).into());
        }
    });
    let weak = ui.as_weak();
    ui.on_reset_shortcuts(move || {
        if let Some(ui) = weak.upgrade() {
            install(&ui, Keymap::default());
        }
    });
}

/// (command, menu label, default keys). Keys use the canonical form that
/// `combo` produces, so a recorded binding matches the next press exactly.
pub const COMMANDS: &[(&str, &str, &str)] = &[
    ("new", "New", "Ctrl+N"),
    ("open", "Open…", "Ctrl+O"),
    ("open-folder", "Open folder…", "Ctrl+Shift+O"),
    ("save", "Save", "Ctrl+S"),
    ("save-as", "Save as…", "Ctrl+Shift+S"),
    ("quit", "Quit", "Ctrl+Q"),
    ("undo", "Undo", "Ctrl+Z"),
    ("redo", "Redo", "Ctrl+Shift+Z"),
    ("find", "Find / replace", "Ctrl+F"),
    ("search-folder", "Search in folder", "Ctrl+Shift+F"),
    ("sidebar", "Sidebar", "Ctrl+B"),
    ("minimap", "Minimap", "Ctrl+M"),
    ("wrap", "Word wrap", "Alt+Z"),
    ("larger", "Larger text", "Ctrl+Plus"),
    ("smaller", "Smaller text", "Ctrl+Minus"),
    ("reset-size", "Reset text size", "Ctrl+0"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    keys: Vec<String>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self {
            keys: COMMANDS
                .iter()
                .map(|(_, _, keys)| (*keys).to_owned())
                .collect(),
        }
    }
}

fn index(command: &str) -> Option<usize> {
    COMMANDS.iter().position(|(id, _, _)| *id == command)
}

impl Keymap {
    pub fn keys(&self, command: &str) -> &str {
        index(command).map_or("", |i| self.keys[i].as_str())
    }

    pub fn command(&self, keys: &str) -> &'static str {
        if keys.is_empty() {
            return "";
        }
        if let Some(i) = self.keys.iter().position(|bound| bound == keys) {
            return COMMANDS[i].0;
        }
        // Long-standing aliases, unless something else has claimed them.
        match keys {
            "Ctrl+Y" => "redo",
            "Ctrl+H" => "find",
            _ => "",
        }
    }

    /// Binds `keys` to `command` and returns the command that lost them.
    pub fn bind(&mut self, command: &str, keys: &str) -> Option<&'static str> {
        let target = index(command)?;
        let previous = self
            .keys
            .iter()
            .position(|bound| !keys.is_empty() && bound == keys)
            .filter(|&i| i != target);
        if let Some(i) = previous {
            self.keys[i].clear();
        }
        self.keys[target] = keys.to_owned();
        previous.map(|i| COMMANDS[i].0)
    }

    /// Only bindings that differ from the defaults are stored.
    pub fn changed(&self) -> impl Iterator<Item = (&'static str, &str)> {
        COMMANDS
            .iter()
            .zip(&self.keys)
            .filter(|((_, _, default), keys)| *default != keys.as_str())
            .map(|((id, _, _), keys)| (*id, keys.as_str()))
    }
}

/// Canonical name for a key press, or "" when it can't be a shortcut:
/// plain typing needs Ctrl, Alt or Super; F-keys may stand alone.
pub fn combo(text: &str, control: bool, alt: bool, shift: bool, meta: bool) -> String {
    use slint::platform::Key;
    let mut chars = text.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return String::new();
    };
    let function = (1..=12).find(|n| {
        let key = match n {
            1 => Key::F1,
            2 => Key::F2,
            3 => Key::F3,
            4 => Key::F4,
            5 => Key::F5,
            6 => Key::F6,
            7 => Key::F7,
            8 => Key::F8,
            9 => Key::F9,
            10 => Key::F10,
            11 => Key::F11,
            _ => Key::F12,
        };
        char::from(key) == ch
    });
    let named = [
        (Key::Backspace, "Backspace"),
        (Key::Delete, "Delete"),
        (Key::Return, "Enter"),
        (Key::Insert, "Insert"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
        (Key::LeftArrow, "Left"),
        (Key::RightArrow, "Right"),
        (Key::UpArrow, "Up"),
        (Key::DownArrow, "Down"),
    ]
    .into_iter()
    .find(|(key, _)| char::from(*key) == ch)
    .map(|(_, name)| name);
    let key = if let Some(n) = function {
        format!("F{n}")
    } else if let Some(name) = named {
        name.to_owned()
    } else {
        match ch {
            '+' | '=' => "Plus".into(),
            '-' | '_' => "Minus".into(),
            ' ' => "Space".into(),
            // Control characters and the private-use range hold keys we don't name.
            c if c.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&c) => return String::new(),
            c => c.to_uppercase().collect(),
        }
    };
    if function.is_none() && !(control || alt || meta) {
        return String::new();
    }
    let mut out = String::new();
    for (held, name) in [
        (control, "Ctrl+"),
        (alt, "Alt+"),
        (meta, "Super+"),
        (shift, "Shift+"),
    ] {
        if held {
            out.push_str(name);
        }
    }
    out.push_str(&key);
    out
}

/// "Ctrl+Shift+S" as the menus show it: "Ctrl + Shift + S".
pub fn display(keys: &str) -> String {
    keys.split('+')
        .map(|part| if part == "Minus" { "−" } else { part })
        .collect::<Vec<_>>()
        .join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presses_map_to_canonical_names() {
        assert_eq!(combo("s", true, false, false, false), "Ctrl+S");
        assert_eq!(combo("S", true, false, true, false), "Ctrl+Shift+S");
        assert_eq!(combo("=", true, false, false, false), "Ctrl+Plus");
        assert_eq!(combo("+", true, false, true, false), "Ctrl+Shift+Plus");
        assert_eq!(combo("z", false, true, false, false), "Alt+Z");
        assert_eq!(combo("a", false, false, false, false), "");
        let f5: char = slint::platform::Key::F5.into();
        assert_eq!(combo(&f5.to_string(), false, false, false, false), "F5");
        let escape: char = slint::platform::Key::Escape.into();
        assert_eq!(combo(&escape.to_string(), true, false, false, false), "");
        assert_eq!(display("Ctrl+Minus"), "Ctrl + −");
    }

    #[test]
    fn rebinding_moves_keys_and_keeps_aliases_free() {
        let mut map = Keymap::default();
        assert_eq!(map.command("Ctrl+S"), "save");
        assert_eq!(map.bind("find", "Ctrl+S"), Some("save"));
        assert_eq!(map.command("Ctrl+S"), "find");
        assert_eq!(map.keys("save"), "");
        assert_eq!(map.command("Ctrl+Y"), "redo");
        map.bind("new", "Ctrl+Y");
        assert_eq!(map.command("Ctrl+Y"), "new");
        let changed: Vec<_> = map.changed().collect();
        assert_eq!(
            changed,
            [("new", "Ctrl+Y"), ("save", ""), ("find", "Ctrl+S")]
        );
    }
}
