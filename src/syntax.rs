use crate::AppWindow;
use i_slint_core::{item_tree::ItemRc, items::TextInput, window::WindowInner};
use slint::ComponentHandle;
use std::ops::ControlFlow;

pub fn configure(ui: &AppWindow) {
    configure_filename(ui, ui.get_document_name());
}

pub fn configure_filename(ui: &AppWindow, filename: slint::SharedString) {
    let dark = ui.get_dark_theme();
    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());

    root.visit_descendants(|item| {
        if let Some(input) = i_slint_core::items::ItemRef::downcast_pin::<TextInput>(item.borrow())
        {
            if !input.single_line() {
                input.enable_async_syntax();
                input.set_syntax(filename.clone(), dark);
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    });
    ui.window().request_redraw();
}

use i_slint_core::syntax_highlight::{SyntaxCache, ASYNC_THRESHOLD};
use slint::SharedString;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc, Arc,
};

struct Job {
    generation: u64,
    text: SharedString,
    filename: SharedString,
    dark: bool,
}

pub struct Worker {
    sender: mpsc::Sender<Option<Job>>,
    generation: Arc<AtomicU64>,
}

impl Worker {
    pub fn new(ui: &AppWindow) -> Self {
        let (sender, receiver) = mpsc::channel::<Option<Job>>();
        let generation = Arc::new(AtomicU64::new(0));
        let current = generation.clone();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let mut cache = SyntaxCache::default();
            while let Ok(mut message) = receiver.recv() {
                for next in receiver.try_iter() {
                    message = next;
                }
                let Some(job) = message else {
                    cache = SyntaxCache::default();
                    continue;
                };
                if job.generation != current.load(Ordering::Relaxed) {
                    continue;
                }
                let spans = cache.update(&job.text, job.filename.clone(), job.dark);
                if job.generation != current.load(Ordering::Relaxed) {
                    continue;
                }
                let current = current.clone();
                let weak = weak.clone();
                if slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else {
                        return;
                    };
                    if job.generation != current.load(Ordering::Relaxed)
                        || !crate::edit::same_snapshot(&ui.get_document_text(), &job.text)
                        || ui.get_document_name() != job.filename
                        || ui.get_dark_theme() != job.dark
                    {
                        return;
                    }
                    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
                    root.visit_descendants(|item| {
                        if let Some(input) =
                            i_slint_core::items::ItemRef::downcast_pin::<TextInput>(item.borrow())
                        {
                            if !input.single_line() {
                                input.set_async_syntax_result(
                                    job.text.clone(),
                                    job.filename.clone(),
                                    job.dark,
                                    spans.clone(),
                                );
                                return ControlFlow::Break(());
                            }
                        }
                        ControlFlow::Continue(())
                    });
                    ui.window().request_redraw();
                })
                .is_err()
                {
                    break;
                }
            }
        });
        Self { sender, generation }
    }

    pub fn submit(&self, ui: &AppWindow) {
        let generation = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let text = ui.get_document_text();
        if text.len() < ASYNC_THRESHOLD {
            let _ = self.sender.send(None);
            let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
            root.visit_descendants(|item| {
                if let Some(input) =
                    i_slint_core::items::ItemRef::downcast_pin::<TextInput>(item.borrow())
                {
                    if !input.single_line() {
                        input.clear_async_syntax_result();
                        return ControlFlow::Break(());
                    }
                }
                ControlFlow::Continue(())
            });
            return;
        }
        let _ = self.sender.send(Some(Job {
            generation,
            text,
            filename: ui.get_document_name(),
            dark: ui.get_dark_theme(),
        }));
    }
}

#[cfg(test)]
mod tests {
    use i_slint_core::syntax_highlight::SyntaxCache;
    #[test]
    fn common_language_symbols_receive_context_colors() {
        for (file, source, names) in [
            (
                "sample.cpp",
                "struct Widget { int count; }; void run() { Widget item; item.count = 42; }",
                ["Widget", "count", "run"],
            ),
            (
                "sample.c",
                "struct Widget { int count; }; void run(void) { struct Widget item; }",
                ["Widget", "count", "run"],
            ),
            (
                "sample.py",
                "class Widget:\n    def run(self, count):\n        return count",
                ["Widget", "run", "count"],
            ),
            (
                "sample.js",
                "class Widget { run(count) { return count; } }",
                ["Widget", "run", "count"],
            ),
            (
                "sample.ts",
                "class Widget { run(count: number): number { return count; } }",
                ["Widget", "run", "count"],
            ),
            (
                "sample.cs",
                "class Widget { int count; void run() {} }",
                ["Widget", "run", "count"],
            ),
            (
                "sample.java",
                "class Widget { int count; void run() {} }",
                ["Widget", "run", "count"],
            ),
            (
                "sample.go",
                "package demo\ntype Widget struct { count int }\nfunc run() {}",
                ["Widget", "run", "count"],
            ),
            (
                "sample.lua",
                "local Widget = {}; function run(count) return count end",
                ["Widget", "run", "count"],
            ),
        ] {
            for dark in [false, true] {
                let mut cache = SyntaxCache::default();
                let spans = cache.update(&source.into(), file.into(), dark);
                for name in names {
                    assert!(
                        source.lines().enumerate().any(|(row, line)| {
                            line.find(name).is_some_and(|offset| {
                                spans[row].iter().any(|span| span.range.contains(&offset))
                            })
                        }),
                        "{file}: {name}"
                    );
                }
                let changed = source.replace("count", "total");
                let incremental = cache.update(&changed.as_str().into(), file.into(), dark);
                let fresh =
                    SyntaxCache::default().update(&changed.as_str().into(), file.into(), dark);
                assert_eq!(incremental, fresh, "{file}");
            }
        }
    }

    #[test]
    fn rust_symbols_are_colored_by_context_and_updates_match_fresh_parse() {
        let source = "#[derive(Clone, Copy, Debug)]\npub struct Entity { index: i32 }\nthread_local! { static ENGINE_TABLE: OnceCell<EngineTable> = const { Cell::new(None) }; }\nfn example(x: Entity) { let text = \"Entity null()\"; null(); }\n// Entity null()";
        for dark in [false, true] {
            let mut cache = SyntaxCache::default();
            let spans = cache.update(&source.into(), "ffi.rs".into(), dark);
            let color = |line: usize, token: &str| {
                let offset = source.lines().nth(line).unwrap().find(token).unwrap();
                spans[line]
                    .iter()
                    .find(|span| span.range.contains(&offset))
                    .unwrap_or_else(|| panic!("uncolored {token}"))
                    .color
            };
            for (line, token) in [
                (0, "derive"),
                (0, "Clone"),
                (0, "Copy"),
                (0, "Debug"),
                (1, "Entity"),
                (1, "index"),
                (1, "i32"),
                (2, "thread_local"),
                (2, "ENGINE_TABLE"),
                (2, "OnceCell"),
                (2, "EngineTable"),
                (3, "example"),
                (3, "null"),
            ] {
                color(line, token);
            }
            assert_ne!(color(1, "Entity"), color(1, "index"));
            assert_ne!(color(2, "thread_local"), color(2, "OnceCell"));
            assert_eq!(color(4, "Entity"), color(4, "null"));
            assert_eq!(color(3, "Entity null()"), color(3, "null"));
            let edited = source
                .replace("index: i32", "değer: u64")
                .replace("OnceCell", "Cell");
            let incremental = cache.update(&edited.as_str().into(), "ffi.rs".into(), dark);
            let fresh =
                SyntaxCache::default().update(&edited.as_str().into(), "ffi.rs".into(), dark);
            assert_eq!(incremental, fresh);
        }
    }

    #[test]
    fn lua_calls_and_logical_operators_are_colored() {
        let text = "if IsPlayerBot(id) and not IsPlayerInHeroSelectionControl(id) or Check() then\n-- Hidden() and not or\nlocal s = \"Hidden() and not or\"";
        for dark in [false, true] {
            let mut cache = SyntaxCache::default();
            let spans = cache.update(&text.into(), "test.lua".into(), dark);
            for token in [
                "IsPlayerBot",
                "and",
                "not",
                "IsPlayerInHeroSelectionControl",
                "or",
                "Check",
            ] {
                let offset = text.find(token).unwrap();
                assert!(
                    spans[0].iter().any(|span| span.range.contains(&offset)),
                    "{token} dark={dark}"
                );
            }
            for line in [1, 2] {
                let source = text.lines().nth(line).unwrap();
                let offset = source.find("Hidden").unwrap();
                let color = spans[line]
                    .iter()
                    .find(|span| span.range.contains(&offset))
                    .unwrap()
                    .color;
                let operator = source.find("and").unwrap();
                assert_eq!(
                    spans[line]
                        .iter()
                        .find(|span| span.range.contains(&operator))
                        .unwrap()
                        .color,
                    color
                );
            }
        }
    }

    #[test]
    fn new_language_tokens_and_multiline_edits_match_fresh_parse() {
        for (file, text, tokens) in [
            ("plugin.sma", "public plugin_init() { new value = 42; server_print(\"hello\"); }", ["public", "42", "hello"]),
            ("plugin.sp", "public Action OnClientCommand(int client) { PrintToChat(client, \"hello\"); return Plugin_Handled; }", ["public", "int", "hello"]),
            ("player.gd", "@export var speed: float = 42.0; var label = \"hello\"", ["@export", "float", "hello"]),
            ("Example.java", "public class Example { int value = 42; String name = \"hello\"; }", ["public", "42", "hello"]),
            ("Example.cs", "public class Example { int value = 42; string name = \"hello\"; }", ["public", "42", "hello"]),
            ("test.glsl", "uniform sampler2D tex; vec3 color = vec3(1.0);", ["sampler2D", "vec3", "1.0"]),
            ("test.wgsl", "fn main() -> @position vec4 { let x: f32 = 1.0f; }", ["fn", "vec4", "1.0f"]),
            ("test.gdshader", "shader_type light; uniform vec3 base_color : color = vec3(1.0);", ["shader_type", "light", "vec3"]),
            ("app.slint", "export component App inherits Window { in property <length> gap: 12px; }", ["component", "length", "12px"]),
        ] {
            for dark in [false, true] {
                let mut cache = SyntaxCache::default();
                let spans = cache.update(&text.into(), file.into(), dark);
                for token in tokens {
                    let offset = text.find(token).unwrap();
                    assert!(spans[0].iter().any(|span| span.range.contains(&offset)), "{file}: {token}");
                }
                let (original, changed) = if file.ends_with(".gd") {
                    (format!("\"\"\"start\nbody\n\"\"\"\n{text}"), format!("# start\nbody\n\"\"\"\n{text}"))
                } else {
                    (format!("/* start\nbody\n*/\n{text}"), format!("// start\nbody\n*/\n{text}"))
                };
                cache.update(&original.into(), file.into(), dark);
                let incremental = cache.update(&changed.clone().into(), file.into(), dark);
                let fresh = SyntaxCache::default().update(&changed.into(), file.into(), dark);
                assert_eq!(incremental, fresh, "{file} dark={dark}");
            }
        }
    }

    #[test]
    fn slint_dashed_names_units_and_interpolation_are_colored() {
        let text = "label := Text { font-size: 13px; color: #ff8800; text: \"n: \\{root.count} items\"; }\nfoo <=> bar.in-out-value; @children";
        let lines: Vec<&str> = text.split('\n').collect();
        for dark in [false, true] {
            let spans = SyntaxCache::default().update(&text.into(), "app.slint".into(), dark);
            let span_of = |line: usize, token: &str| {
                let start = lines[line].find(token).unwrap();
                spans[line]
                    .iter()
                    .find(|span| span.range.contains(&start))
                    .unwrap_or_else(|| panic!("{token} has no color"))
                    .clone()
            };
            // A dashed name is one token, not two names around a minus sign.
            for (line, token) in [
                (0, "font-size"),
                (0, "13px"),
                (0, "#ff8800"),
                (1, "in-out-value"),
                (1, "<=>"),
                (1, "@children"),
            ] {
                assert_eq!(span_of(line, token).range.len(), token.len(), "{token}");
            }
            // The interpolated expression is code, not string text.
            assert_ne!(span_of(0, "root").color, span_of(0, "items").color);
        }
    }

    #[test]
    fn cmake_names_and_bracket_states_are_cached_correctly() {
        for name in [
            "CMakeLists.txt",
            "CMAKELists.TXT",
            "nested/CMakeLists.txt",
            "module.cmake",
            "module.CMAKE",
        ] {
            let mut cache = SyntaxCache::default();
            for original in [
                "#[=[comment\nbody\n]=]\nset(VALUE \"${NAME}\")",
                "[==[string\nbody\n]==]\nmessage(STATUS \"hello\")",
            ] {
                let spans = cache.update(&original.into(), name.into(), true);
                assert!(!spans[1].is_empty(), "{name}");
                let changed = original.replacen("body", "changed", 1);
                let incremental = cache.update(&changed.clone().into(), name.into(), true);
                let fresh = SyntaxCache::default().update(&changed.into(), name.into(), true);
                assert_eq!(incremental, fresh);
                assert!(spans
                    .last()
                    .unwrap()
                    .iter()
                    .any(|span| span.range.start == 0));
            }
        }
    }

    #[test]
    fn common_formats_and_multiline_state_are_highlighted() {
        for (file, text) in [
            ("test.lua", "-- comment\nlocal value = \"string\"\n"),
            ("test.cpp", "// comment\nint main() { return 42; }"),
            ("test.c", "/* comment */\nint value = 3;"),
            ("test.h", "#define VALUE 1\nstruct Thing {};"),
            ("test.py", "# comment\ndef example():\n    return 'text'"),
            ("test.rs", "// comment\nfn main() { let value = 42; }"),
            ("test.json", "{\"key\": true}"),
            ("test.js", "// comment\nconst value = 42;"),
            ("test.html", "<div class=\"name\">text</div>"),
            ("test.css", "body { color: red; }"),
            ("test.yaml", "key: true\nvalue: 42"),
            ("test.toml", "[section]\nvalue = 42"),
            ("test.sh", "#!/bin/sh\necho \"text\""),
            ("test.go", "package main\nfunc main() { return }"),
            ("test.sma", "#include <amxmodx>\npublic plugin_init() { new Float:value = 42.0; server_print(\"hello\"); }"),
            ("test.sp", "#include <sourcemod>\npublic Action OnClientCommand(int client) { PrintToChat(client, \"hello\"); return Plugin_Handled; }"),
            ("test.gd", "extends Node\n@export var value: int = 42\nfunc _ready():\n    print(\"hello\")"),
            ("test.cs", "using System;\npublic class Example { public string Value = \"hello\"; }"),
            ("CMakeLists.txt", "cmake_minimum_required(VERSION 3.20)\nproject(Example)\nset(NAME \"hello\")"),
            ("module.cmake", "# comment\nset(VALUE 42)\nmessage(STATUS \"${VALUE}\")"),
            ("test.csx", "var value = \"hello\"; Console.WriteLine(value);"),
            ("test.java", "public class Example { int value = 42; }"),
            ("test.rb", "# comment\ndef example\n  42\nend"),
            ("test.php", "<?php echo \"text\"; ?>"),
            ("test.sql", "SELECT * FROM example WHERE value = 42;"),
            ("test.ts", "const value: number = 42;"),
            ("test.md", "# Heading\n**strong**"),
            ("test.glsl", "#version 300 es\nprecision mediump float;\nsampler2D tex;\nvertex {\n    // compute color\n    vec3 color = texture(tex, uv);\n}"),
            ("test.wgsl", "fn main() -> @location(0) vec4 {\n    let x: f32 = 1.5f;\n    /* block */\n    return x * input.position;\n}"),
            ("test.gdshader", "shader_type light;\nrender_mode double_sided;\nuniform sampler2D tex;\nuniform vec3 base_color : color = vec3(1, 0, 0);\nfragment:\n{\n    diffuse = base_color;\n}"),
            ("test.slint", "import { Button } from \"std-widgets.slint\";\nexport component App inherits Window {\n    // comment\n    in-out property <int> count: 42;\n}"),
        ] {
            let mut cache = SyntaxCache::default();
            let spans = cache.update(&text.into(), file.into(), true);
            assert!(spans.iter().any(|line| !line.is_empty()), "{file}");
        }
        let mut cache = SyntaxCache::default();
        cache.update(
            &"/* start\nstill comment\n*/ int value;".into(),
            "test.c".into(),
            true,
        );
        let changed = cache.update(
            &"// start\nstill comment\n*/ int value;".into(),
            "test.c".into(),
            true,
        );
        let mut fresh = SyntaxCache::default();
        let expected = fresh.update(
            &"// start\nstill comment\n*/ int value;".into(),
            "test.c".into(),
            true,
        );
        for (a, b) in changed.iter().zip(expected.iter()) {
            assert_eq!(
                a.iter()
                    .map(|span| (&span.range, span.color))
                    .collect::<Vec<_>>(),
                b.iter()
                    .map(|span| (&span.range, span.color))
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[cfg(test)]
mod cache_tests {
    use i_slint_core::syntax_highlight::SyntaxCache;
    use std::sync::Arc;
    #[test]
    fn unchanged_parser_tail_is_reused_and_plain_text_stays_plain() {
        let mut cache = SyntaxCache::default();
        let before = cache.update(
            &"local a = 1\nprint(a)\nreturn a".into(),
            "test.lua".into(),
            true,
        );
        let changed: slint::SharedString = "local a = 2\nprint(a)\nreturn a".into();
        let after = cache.update(&changed, "test.lua".into(), true);
        assert!(Arc::ptr_eq(&before[1], &after[1]));
        let unchanged = cache.update(&changed, "test.lua".into(), true);
        assert!(Arc::ptr_eq(&after, &unchanged));
        assert!(cache
            .update(&"some plain text".into(), "notes.txt".into(), true)
            .is_empty());
    }
}
