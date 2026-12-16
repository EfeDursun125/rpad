# Changelog

## 0.2.0

- Open a folder in a sidebar with a file tree, search across its files and replace in one file or all, with undo.
- Skip devices, pipes and links that leave the folder when searching it, and keep case-insensitive matching linear on long lines.
- Add a VS Code style minimap, a code font picker and rebindable shortcuts.
- Highlight Slint files.
- Add Material 3 motion to panels, menus, dialogs, the folder tree and theme changes, with a ripple on presses.
- Add thin outlines to menus, dialogs, the sidebar and the find bar.
- Fade letters in and out and glide the caret in the find, replace and folder search fields.
- Tighten spacing, menu corners and alignment across the interface.

## 0.1.8

- Save hard-linked files in place instead of refusing, so every link keeps the new contents.
- Remove abandoned recovery sessions that never wrote a snapshot.
- Name the original file when an untitled launch offers its recovered text.
- Snapshot documents of 8 MiB or more every 20 seconds instead of every two.
- Keep search offsets on UTF-8 boundaries in the foreground path as well.
- Apply the undo history limits after redo.
- Take the About dialog's version from the package version.

## 0.1.7

- Add a right-click editing menu and persistent installed-font picker with preview.
- Add incremental Tree-sitter highlighting for Rust, C/C++, C#, Go, Java, JavaScript, TypeScript and Python; improve Syntect colors for other languages.
- Move large-document search, replace-all and syntax parsing to background workers.
- Add bounded piece-table editing, viewport-only line numbers for very large documents and fewer text copies.
- Add crash recovery, safer atomic saves and Linux xattr/POSIX ACL and Windows DACL preservation.
- Allow an optional monitor-aware FPS override and fix replacement selection.
- Correct dependency lockfile and compilation compatibility with Slint's no-std core.

## 0.1.5

- Read files asynchronously in chunks and report load progress.
- Avoid retaining a duplicate copy of the source file bytes.
- Keep syntax highlighting enabled for large documents.

## 0.1.4

- Maintenance and performance refinements.

## 0.1.3

- Avoid starting line-number animations while loading an existing document.
- Poll the WGPU device after presenting frames so completed GPU resources can be reclaimed.

## 0.1.2

- Highlight Lua function calls and logical operators.
- Preserve the last normal window dimensions when closing a maximized or fullscreen window.
- Set the Wayland application identity so window decorations use the RPad icon.
- Add syntax highlighting for Pawn, SourcePawn, GDScript, Java, C# and CMake alongside other common formats.
- Use four-column tab stops and show faint arrows for selected tabs.
- Reuse shaped paragraphs, line breaking, syntax states and search matches across edits.
- Update line numbers incrementally and avoid repeated history size scans.
- Read the Windows theme directly through the registry.

## 0.1.1

- Match line-number spacing to the renderer's fractional font metrics, including wrapped lines.
- Verify alignment with multiple fonts, blank lines and fractional display scaling.
- Build release packages with optimization level 3, fat LTO and one codegen unit.

## 0.1.0

- Compact Material 3 text editor built with Rust and Slint.
- System theme tracking, red accent fallback and terminal font detection.
- Smooth text caret, character fades and line-number opacity animations.
- UTF-8, BOM, LF/CRLF, atomic saving and external file change detection.
- Find/replace, undo/redo, line numbers and text size controls.
- Opening files from the terminal, sudo session support and desktop installation.
