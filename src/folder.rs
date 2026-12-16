// The open folder: a lazily expanded file tree and a plain-text search over it.
use std::{
    fs,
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
/// `cancelled` is polled between files so a newer search can take over.
pub fn search(root: &Path, needle: &str, cancelled: &dyn Fn() -> bool) -> (Vec<Hit>, bool) {
    let mut hits = Vec::new();
    if needle.is_empty() {
        return (hits, false);
    }
    let lower = needle.to_lowercase();
    let ignored = ignored_names(root);
    let mut stack = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in list(&dir, 0).into_iter().rev() {
            if entry.dir {
                if !ignored.contains(&entry.name) && !entry.path.is_symlink() {
                    stack.push(entry.path);
                }
            } else {
                files.push(entry.path);
            }
        }
        // Entries were pushed in reverse, so popping visits them in tree order.
        while let Some(path) = files.pop() {
            if cancelled() {
                return (hits, false);
            }
            if fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_FILE) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else { continue };
            if bytes[..bytes.len().min(8192)].contains(&0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            for (n, line) in text.split('\n').enumerate() {
                let line = line.strip_suffix('\r').unwrap_or(line);
                let Some(start) = find_ignore_case(line, &lower) else { continue };
                if hits.len() == MAX_HITS {
                    return (hits, true);
                }
                hits.push(Hit {
                    path: path.clone(),
                    line: n + 1,
                    start,
                    end: start + match_len(&line[start..], needle),
                    preview: preview(line, start),
                });
            }
        }
    }
    (hits, false)
}

/// The line from its first non-blank character, or from a few characters
/// before the match with a leading "…" when the match sits far to the right,
/// so the narrow sidebar row still shows it.
fn preview(line: &str, start: usize) -> String {
    const BEFORE: usize = 12;
    let trimmed = line.len() - line.trim_start().len();
    let lead = line[trimmed..start].chars().count();
    let text = if lead > BEFORE + 4 {
        let skip = line[trimmed..start].char_indices().nth(lead - BEFORE).map_or(start, |(i, _)| trimmed + i);
        format!("…{}", &line[skip..])
    } else {
        line[trimmed..].to_string()
    };
    text.chars().take(200).collect()
}

fn find_ignore_case(line: &str, lower: &str) -> Option<usize> {
    if line.is_ascii() && lower.is_ascii() {
        return line
            .as_bytes()
            .windows(lower.len())
            .position(|window| window.eq_ignore_ascii_case(lower.as_bytes()));
    }
    line.char_indices()
        .map(|(i, _)| i)
        .find(|&i| line[i..].to_lowercase().starts_with(lower))
}

/// Bytes of `line` (starting at a match) that the needle covers, counted in chars.
fn match_len(line: &str, needle: &str) -> usize {
    let count = needle.chars().count();
    line.char_indices().nth(count).map_or(line.len(), |(i, _)| i)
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
        let names = |tree: &Tree| tree.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&tree), ["src", "A.md", "b.txt"]);
        tree.toggle(0);
        assert_eq!(names(&tree), ["src", "deep", "main.rs", "A.md", "b.txt"]);
        assert_eq!(tree.entries[2].depth, 1);
        tree.toggle(1);
        fs::write(dir.path().join("src/new.rs"), "").unwrap();
        tree.refresh();
        assert_eq!(names(&tree), ["src", "deep", "main.rs", "new.rs", "A.md", "b.txt"]);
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
        fs::write(dir.path().join("src/a.rs"), "\u{feff}one\r\n  let Needle = 1;\r\n").unwrap();
        let (hits, more) = search(dir.path(), "needle", &|| false);
        assert!(!more);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].line, hits[0].start, hits[0].end), (2, 6, 12));
        assert_eq!(hits[0].preview, "let Needle = 1;");
        let loaded = "one\n  let Needle = 1;\n";
        let at = offset(loaded, 2, 6);
        assert_eq!(&loaded[at..at + 6], "Needle");
        let (hits, _) = search(dir.path(), "ÄB", &|| false);
        assert!(hits.is_empty());
        fs::write(dir.path().join("u.txt"), "xx äb yy").unwrap();
        let (hits, _) = search(dir.path(), "ÄB", &|| false);
        assert_eq!((hits[0].start, hits[0].end), (3, 6));
        let long = "    let first_argument_value = needle;";
        assert_eq!(preview(long, long.find("needle").unwrap()), "…ent_value = needle;");
    }
}
