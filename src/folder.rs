// The open folder: a lazily expanded file tree and a plain-text search over it.
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub dir: bool,
    pub expanded: bool,
}

/// Directory entries, folders first, each group sorted by name without case.
pub fn list(dir: &Path, depth: usize) -> Vec<Entry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = read
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name() != ".git")
        .map(|entry| {
            let path = entry.path();
            Entry {
                name: entry.file_name().to_string_lossy().into_owned(),
                // Follows symlinks, so a linked folder expands like a real one.
                dir: path.is_dir(),
                path,
                depth,
                expanded: false,
            }
        })
        .collect();
    entries.sort_by_cached_key(|entry| (!entry.dir, entry.name.to_lowercase()));
    entries
}

#[derive(Default)]
pub struct Tree {
    pub root: Option<PathBuf>,
    pub entries: Vec<Entry>,
}

impl Tree {
    pub fn open(&mut self, root: PathBuf) {
        // Canonical, like a loaded document's path, so the two compare equal.
        let root = fs::canonicalize(&root).unwrap_or(root);
        self.entries = list(&root, 0);
        self.root = Some(root);
    }

    pub fn toggle(&mut self, index: usize) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        if !entry.dir {
            return;
        }
        let depth = entry.depth;
        if entry.expanded {
            let end = self.entries[index + 1..]
                .iter()
                .position(|child| child.depth <= depth)
                .map_or(self.entries.len(), |n| index + 1 + n);
            self.entries.drain(index + 1..end);
            self.entries[index].expanded = false;
        } else {
            let children = list(&entry.path, depth + 1);
            self.entries[index].expanded = true;
            self.entries.splice(index + 1..index + 1, children);
        }
    }

    /// Re-reads every expanded folder, keeping what was open.
    pub fn refresh(&mut self) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let open: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|entry| entry.expanded)
            .map(|entry| entry.path.clone())
            .collect();
        self.entries = list(&root, 0);
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].dir && open.contains(&self.entries[i].path) {
                self.toggle(i);
            }
            i += 1;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub path: PathBuf,
    /// 1-based line and the byte range of the match within that line.
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub preview: String,
}

pub const MAX_HITS: usize = 1000;
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// Folder names from the root .gitignore that are plain names ("target",
/// "/node_modules/"); patterns with wildcards are left alone.
fn ignored_names(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join(".gitignore"))
        .unwrap_or_default()
        .lines()
        .map(|line| line.trim().trim_matches('/'))
        .filter(|name| {
            !name.is_empty()
                && !name.starts_with(['#', '!'])
                && !name.contains(['*', '?', '[', '/', '\\'])
        })
        .map(str::to_owned)
        .collect()
}

/// Case-insensitive search for `needle` in the text files under `root`.
/// `open` is the document in the editor: its unsaved text is searched in
/// place of the file on disk, so results match what a replace will change.
/// `cancelled` is polled between files so a newer search can take over.
pub fn search(
    root: &Path,
    needle: &str,
    open: Option<(&Path, &str)>,
    cancelled: &dyn Fn() -> bool,
) -> (Vec<Hit>, bool) {
    let mut hits = Vec::new();
    if needle.is_empty() {
        return (hits, false);
    }
    let lower = fold(needle);
    let ignored = ignored_names(root);
    let base = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut stack = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in list(&dir, 0).into_iter().rev() {
            if entry.dir {
                if !ignored.contains(&entry.name) && !entry.path.is_symlink() {
                    stack.push(entry.path);
                }
            } else if !entry.path.is_symlink() || inside(&base, &entry.path) {
                // A linked file is searched only when it points into the folder,
                // so a replace can never write to a file outside it.
                files.push(entry.path);
            }
        }
        // Entries were pushed in reverse, so popping visits them in tree order.
        while let Some(path) = files.pop() {
            if cancelled() {
                return (hits, false);
            }
            let loaded;
            let text = match open {
                Some((open, text)) if is_same(&path, open) => text,
                _ => {
                    let Some(bytes) = read_regular(&path) else {
                        continue;
                    };
                    if bytes[..bytes.len().min(8192)].contains(&0) {
                        continue;
                    }
                    loaded = String::from_utf8_lossy(&bytes).into_owned();
                    loaded.strip_prefix('\u{feff}').unwrap_or(&loaded)
                }
            };
            for (n, line) in text.split('\n').enumerate() {
                if cancelled() {
                    return (hits, false);
                }
                let line = line.strip_suffix('\r').unwrap_or(line);
                for (start, end) in matches(line, needle, &lower) {
                    if hits.len() == MAX_HITS {
                        return (hits, true);
                    }
                    hits.push(Hit {
                        path: path.clone(),
                        line: n + 1,
                        start,
                        end,
                        preview: preview(line, start),
                    });
                }
            }
        }
    }
    (hits, false)
}

/// The bytes of a regular file of at most `MAX_FILE` bytes. Devices, pipes and
/// sockets (or links to them) are skipped: reading one can block forever or
/// never end. The file is opened without blocking and checked again once open,
/// so swapping in a pipe after the first check doesn't help either.
fn read_regular(path: &Path) -> Option<Vec<u8>> {
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE).then_some(bytes)
}

/// Whether `path`, links resolved, lies inside the canonical folder `base`.
pub fn inside(base: &Path, path: &Path) -> bool {
    fs::canonicalize(path).is_ok_and(|path| path.starts_with(base))
}

/// The line from its first non-blank character, or from a few characters
/// before the match with a leading "…" when the match sits far to the right,
/// so the narrow sidebar row still shows it.
fn preview(line: &str, start: usize) -> String {
    const BEFORE: usize = 12;
    let trimmed = line.len() - line.trim_start().len();
    let lead = line[trimmed..start].chars().count();
    let text = if lead > BEFORE + 4 {
        let skip = line[trimmed..start]
            .char_indices()
            .nth(lead - BEFORE)
            .map_or(start, |(i, _)| trimmed + i);
        format!("…{}", &line[skip..])
    } else {
        line[trimmed..].to_string()
    };
    text.chars().take(200).collect()
}

/// Whether two paths name the same file; `open` is already canonical.
pub fn is_same(path: &Path, open: &Path) -> bool {
    path == open
        || (path.file_name() == open.file_name()
            && fs::canonicalize(path).is_ok_and(|path| path == open))
}

/// Lower case, one character at a time, so the folded text lines up with the
/// characters it came from.
fn fold(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// Byte ranges of the non-overlapping matches in one line, left to right. A
/// match starts on a character of the line; its length is the needle's length
/// in characters. Linear in the line's length, however long the line is.
fn matches(line: &str, needle: &str, lower: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    if lower.is_empty() {
        return found;
    }
    if line.is_ascii() && lower.is_ascii() {
        let mut from = 0;
        while let Some(relative) = line.as_bytes()[from..]
            .windows(lower.len())
            .position(|window| window.eq_ignore_ascii_case(lower.as_bytes()))
        {
            let start = from + relative;
            let end = start + match_len(&line[start..], needle);
            found.push((start, end));
            from = end.max(start + 1);
        }
        return found;
    }
    // The line folded once. Matches come in order, so one pass over the line's
    // characters, kept level with the folded text, maps them back.
    let folded = fold(line);
    let folded_len = |ch: char| ch.to_lowercase().map(char::len_utf8).sum::<usize>();
    let mut chars = line.char_indices().peekable();
    // Where the folding of the character `chars` is on starts.
    let mut folded_at = 0;
    let mut from = 0;
    while let Some(relative) = folded[from..].find(lower) {
        let at = from + relative;
        while folded_at < at {
            let Some((_, ch)) = chars.next() else { break };
            folded_at += folded_len(ch);
        }
        let start = match chars.peek() {
            Some(&(start, _)) if folded_at == at => start,
            // Starts inside one character's folding: try the next folded character.
            _ => {
                from = at + folded[at..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
        };
        let end = start + match_len(&line[start..], needle);
        found.push((start, end));
        while let Some(&(next, ch)) = chars.peek() {
            if next >= end.max(start + 1) {
                break;
            }
            chars.next();
            folded_at += folded_len(ch);
        }
        from = folded_at;
    }
    found
}

/// Replaces the matches the search would list in `text`: every one, or only
/// the one at `only` (1-based line, byte column). Lines keep their endings.
/// Returns the new text and how many matches were replaced.
pub fn replace_text(
    text: &str,
    needle: &str,
    replacement: &str,
    only: Option<(usize, usize)>,
) -> (String, usize) {
    let lower = fold(needle);
    let mut out = String::with_capacity(text.len());
    let mut count = 0;
    for (n, chunk) in text.split_inclusive('\n').enumerate() {
        let body = chunk.strip_suffix('\n').unwrap_or(chunk);
        let line = body.strip_suffix('\r').unwrap_or(body);
        let mut last = 0;
        for (start, end) in matches(line, needle, &lower) {
            if only.is_some_and(|only| only != (n + 1, start)) {
                continue;
            }
            out.push_str(&line[last..start]);
            out.push_str(replacement);
            last = end;
            count += 1;
        }
        out.push_str(&chunk[last..]);
    }
    (out, count)
}

/// What a replace on disk changed: each file as saved and its text before,
/// so the change can be put back while nobody else has touched the file.
pub type Undo = Vec<(crate::document::Document, slint::SharedString)>;

/// Replaces matches in a file on disk the way saving it in the editor would:
/// encoding, BOM and line endings are kept, and the write is refused if the
/// file changes between reading and writing.
pub fn replace_in_file(
    base: &Path,
    path: &Path,
    needle: &str,
    replacement: &str,
    only: Option<(usize, usize)>,
) -> std::io::Result<Option<(crate::document::Document, slint::SharedString, usize)>> {
    let mut document = crate::document::Document::open(path)?;
    // The opened path has its links resolved: refuse one that left the folder
    // since the search (a file or folder swapped for a link).
    if !document
        .path
        .as_deref()
        .is_some_and(|opened| opened.starts_with(base))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Outside the open folder",
        ));
    }
    let before = document.text.clone();
    let (text, count) = replace_text(&before, needle, replacement, only);
    if count == 0 {
        return Ok(None);
    }
    let destination = document.path.clone().unwrap_or_else(|| path.to_path_buf());
    document.save_snapshot(&destination, text.into())?;
    Ok(Some((document, before, count)))
}

/// Puts files back as they were before a replace. A file that changed since
/// is left alone. Returns how many were restored and how many were skipped.
pub fn undo(changes: Undo) -> (usize, usize) {
    let (mut restored, mut skipped) = (0, 0);
    for (mut document, before) in changes {
        let Some(path) = document.path.clone() else {
            continue;
        };
        match document.save_snapshot(&path, before) {
            Ok(()) => restored += 1,
            Err(_) => skipped += 1,
        }
    }
    (restored, skipped)
}

/// Bytes of `line` (starting at a match) that the needle covers, counted in chars.
fn match_len(line: &str, needle: &str) -> usize {
    let count = needle.chars().count();
    line.char_indices()
        .nth(count)
        .map_or(line.len(), |(i, _)| i)
}

/// Byte offset of a hit in the loaded document (which has LF line ends and no BOM).
pub fn offset(text: &str, line: usize, column: usize) -> usize {
    let start = text
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum::<usize>();
    let mut offset = (start + column).min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_lists_folders_first_and_expands_in_place() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src/deep")).unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join("b.txt"), "").unwrap();
        fs::write(dir.path().join("A.md"), "").unwrap();
        fs::write(dir.path().join("src/main.rs"), "").unwrap();
        let mut tree = Tree::default();
        tree.open(dir.path().to_path_buf());
        let names = |tree: &Tree| {
            tree.entries
                .iter()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&tree), ["src", "A.md", "b.txt"]);
        tree.toggle(0);
        assert_eq!(names(&tree), ["src", "deep", "main.rs", "A.md", "b.txt"]);
        assert_eq!(tree.entries[2].depth, 1);
        tree.toggle(1);
        fs::write(dir.path().join("src/new.rs"), "").unwrap();
        tree.refresh();
        assert_eq!(
            names(&tree),
            ["src", "deep", "main.rs", "new.rs", "A.md", "b.txt"]
        );
        assert!(tree.entries[1].expanded);
        tree.toggle(0);
        assert_eq!(names(&tree), ["src", "A.md", "b.txt"]);
    }

    #[test]
    fn search_skips_ignored_binary_and_finds_offsets() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("target")).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join(".gitignore"), "/target\n*.log\n").unwrap();
        fs::write(dir.path().join("target/out.txt"), "needle").unwrap();
        fs::write(dir.path().join("bin.dat"), b"needle\0").unwrap();
        fs::write(
            dir.path().join("src/a.rs"),
            "\u{feff}one\r\n  let Needle = 1;\r\n",
        )
        .unwrap();
        let (hits, more) = search(dir.path(), "needle", None, &|| false);
        assert!(!more);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].line, hits[0].start, hits[0].end), (2, 6, 12));
        assert_eq!(hits[0].preview, "let Needle = 1;");
        let loaded = "one\n  let Needle = 1;\n";
        let at = offset(loaded, 2, 6);
        assert_eq!(&loaded[at..at + 6], "Needle");
        let (hits, _) = search(dir.path(), "ÄB", None, &|| false);
        assert!(hits.is_empty());
        fs::write(dir.path().join("u.txt"), "xx äb yy").unwrap();
        let (hits, _) = search(dir.path(), "ÄB", None, &|| false);
        assert_eq!((hits[0].start, hits[0].end), (3, 6));
        let long = "    let first_argument_value = needle;";
        assert_eq!(
            preview(long, long.find("needle").unwrap()),
            "…ent_value = needle;"
        );
    }

    #[test]
    fn replace_keeps_line_endings_and_targets_one_match() {
        let text = "one Needle needle\r\ntwo\nneedle";
        assert_eq!(
            replace_text(text, "needle", "x", None),
            ("one x x\r\ntwo\nx".into(), 3)
        );
        assert_eq!(
            replace_text(text, "needle", "x", Some((1, 11))),
            ("one Needle x\r\ntwo\nneedle".into(), 1)
        );
        // A stale position replaces nothing instead of the wrong text.
        assert_eq!(replace_text(text, "needle", "x", Some((2, 0))).1, 0);
        assert_eq!(replace_text("ÄBäb", "äb", "-", None), ("--".into(), 2));
    }

    #[test]
    fn replace_on_disk_lists_every_match_and_undoes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "\u{feff}a Foo foo\r\nfoo\r\n").unwrap();
        let (hits, _) = search(dir.path(), "foo", None, &|| false);
        assert_eq!(
            hits.iter().map(|h| (h.line, h.start)).collect::<Vec<_>>(),
            [(1, 2), (1, 6), (2, 0)]
        );
        let canonical = fs::canonicalize(&file).unwrap();
        let (hits, _) = search(
            dir.path(),
            "foo",
            Some((&canonical, "unsaved foo")),
            &|| false,
        );
        assert_eq!((hits.len(), hits[0].start), (1, 8));

        let base = fs::canonicalize(dir.path()).unwrap();
        let (document, before, count) = replace_in_file(&base, &file, "foo", "bar", None)
            .unwrap()
            .unwrap();
        assert_eq!(count, 3);
        let change = (document, before);
        assert_eq!(
            fs::read(&file).unwrap(),
            "\u{feff}a bar bar\r\nbar\r\n".as_bytes()
        );
        assert!(replace_in_file(&base, &file, "foo", "bar", None)
            .unwrap()
            .is_none());
        assert_eq!(undo(vec![change]), (1, 0));
        assert_eq!(
            fs::read(&file).unwrap(),
            "\u{feff}a Foo foo\r\nfoo\r\n".as_bytes()
        );

        // A file edited after the replace is not overwritten by undo.
        let (document, before, _) = replace_in_file(&base, &file, "foo", "bar", Some((2, 0)))
            .unwrap()
            .unwrap();
        let change = (document, before);
        fs::write(&file, "edited").unwrap();
        assert_eq!(undo(vec![change]), (0, 1));
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited");
    }

    /// Runs a search on another thread and fails instead of hanging.
    #[cfg(unix)]
    fn search_within(root: &Path, needle: &str, seconds: u64) -> Vec<Hit> {
        let (root, needle) = (root.to_path_buf(), needle.to_owned());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(search(&root, &needle, None, &|| false).0);
        });
        rx.recv_timeout(std::time::Duration::from_secs(seconds))
            .expect("search hung")
    }

    #[cfg(unix)]
    #[test]
    fn search_skips_devices_and_pipes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "needle").unwrap();
        // Endless (/dev/zero) and blocking (a pipe with no writer) entries, as links and in place.
        std::os::unix::fs::symlink("/dev/zero", dir.path().join("zero.txt")).unwrap();
        let pipe = std::ffi::CString::new(dir.path().join("pipe.txt").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink(
            dir.path().join("pipe.txt"),
            dir.path().join("pipe-link.txt"),
        )
        .unwrap();
        let hits = search_within(dir.path(), "needle", 10);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.ends_with("a.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn links_leaving_the_folder_are_not_searched_or_replaced() {
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "needle").unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("real.txt"), "needle").unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join("out.txt")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real.txt"), dir.path().join("in.txt")).unwrap();
        let mut found: Vec<String> = search_within(dir.path(), "needle", 10)
            .iter()
            .map(|hit| hit.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        found.sort();
        assert_eq!(found, ["in.txt", "real.txt"]);
        // A replace refuses the link too, should one appear after the search.
        let base = fs::canonicalize(dir.path()).unwrap();
        let refused = replace_in_file(&base, &dir.path().join("out.txt"), "needle", "x", None);
        assert_eq!(
            refused.err().map(|error| error.kind()),
            Some(std::io::ErrorKind::PermissionDenied)
        );
        assert_eq!(fs::read_to_string(&secret).unwrap(), "needle");
    }

    #[test]
    fn matching_is_linear_and_agrees_with_matching_at_every_character() {
        // The plain definition: a match starts wherever the folded rest of the line
        // starts with the folded needle.
        let naive = |line: &str, needle: &str| -> Vec<(usize, usize)> {
            let lower = fold(needle);
            let mut found = Vec::new();
            let mut from = 0;
            for (at, _) in line.char_indices() {
                if at >= from && fold(&line[at..]).starts_with(&lower) {
                    let end = at + match_len(&line[at..], needle);
                    found.push((at, end));
                    from = end.max(at + 1);
                }
            }
            found
        };
        for (line, needle) in [
            ("xx äb yy ÄB", "äb"),
            ("İstanbul istanbul İSTANBUL", "i"),
            ("ΣΑΣ σας", "σ"),
            ("aaaa", "aa"),
            ("şŞş", "ş"),
            ("Straße STRASSE", "straße"),
            ("ascii only", "ş"),
        ] {
            assert_eq!(
                matches(line, needle, &fold(needle)),
                naive(line, needle),
                "{line} / {needle}"
            );
        }
        // A long line with a non-ASCII needle: quadratic matching would not finish
        // here, so the limit leaves room for slow debug builds and busy runners.
        let long = "a".repeat(8 * 1024 * 1024 - 2) + "ş";
        let started = std::time::Instant::now();
        assert_eq!(matches(&long, "Ş", &fold("Ş")).len(), 1);
        assert_eq!(replace_text(&long, "ş", "s", None).1, 1);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn search_stops_between_lines_of_one_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "needle\n".repeat(100)).unwrap();
        let polls = std::cell::Cell::new(0);
        let (hits, more) = search(dir.path(), "needle", None, &|| {
            polls.set(polls.get() + 1);
            polls.get() > 10
        });
        assert!(
            !more && !hits.is_empty() && hits.len() < 100,
            "{}",
            hits.len()
        );
    }
}
