//! The file list behind Quick Open: every file under a folder, and a fuzzy
//! matcher to rank them against what's typed.

use std::path::{Path, PathBuf};

use crate::file_tree::is_hidden_name;

/// Stop walking past this many files, so a huge folder can't stall Quick Open.
pub const MAX_FILES: usize = 50_000;

/// Files under `root` as paths relative to it, sorted for display.
///
/// The paths keep their real OS bytes: a file whose name isn't valid UTF-8
/// still opens and can be searched. Callers that show a name to the user
/// render it with `to_string_lossy` at the edge.
///
/// Hidden files and folders are skipped unless `show_hidden`; `.git` always
/// is. Symlinked folders aren't followed, so a link loop can't trap the walk.
pub fn list_files(root: &Path, show_hidden: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&relative)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // The hidden check only looks for a leading dot, which lossy
            // conversion preserves exactly; the path itself stays OS-accurate.
            if name == std::ffi::OsStr::new(".git")
                || (!show_hidden && is_hidden_name(&name.to_string_lossy(), kind.is_dir()))
            {
                continue;
            }
            let path = relative.join(&name);
            if kind.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
                if files.len() >= MAX_FILES {
                    // Sort the way the old string list did, so the default
                    // Quick Open order doesn't change.
                    files.sort_by_cached_key(|path| path.to_string_lossy().into_owned());
                    return files;
                }
            }
        }
    }
    files.sort_by_cached_key(|path| path.to_string_lossy().into_owned());
    files
}

/// Scores `candidate` against `query`: every query character has to show up
/// in order (ignoring case). Higher is better. `None` when it doesn't match.
pub fn score(query: &str, candidate: &str) -> Option<i64> {
    let file_start = candidate.rfind('/').map_or(0, |i| i + 1);
    let lower: Vec<char> = candidate.chars().map(fold_case).collect();
    let chars: Vec<(usize, char)> = candidate.char_indices().collect();
    let mut total = 0i64;
    let mut index = 0;
    let mut previous: Option<usize> = None;
    for q in query.chars().map(fold_case) {
        if q.is_whitespace() {
            continue;
        }
        let found = (index..lower.len()).find(|&i| lower[i] == q)?;
        let byte = chars[found].0;
        let mut points = 1;
        if previous == Some(found.wrapping_sub(1)) {
            points += 6;
        }
        let at_word_start = found == 0 || matches!(chars[found - 1].1, '/' | '_' | '-' | '.' | ' ');
        if at_word_start {
            points += 4;
        }
        if byte >= file_start {
            points += 3;
        }
        total += points;
        previous = Some(found);
        index = found + 1;
    }
    // Shorter paths win ties.
    Some(total * 1000 - candidate.len() as i64)
}

/// One character in, one out, so positions in the folded text match the original.
fn fold_case(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// The best `limit` matches for `query`, best first. An empty query keeps the
/// list's order.
///
/// Scoring runs on the name as the user sees it (lossy), but the real path
/// comes back, so confirming a match still opens the file it came from.
pub fn rank<'a>(query: &str, files: &'a [PathBuf], limit: usize) -> Vec<&'a PathBuf> {
    if query.trim().is_empty() {
        return files.iter().take(limit).collect();
    }
    let mut scored: Vec<(i64, &PathBuf)> = files
        .iter()
        .filter_map(|file| {
            let shown = file.to_string_lossy();
            score(query, &shown).map(|points| (points, file))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_string_lossy().cmp(&b.1.to_string_lossy()))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, file)| file)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn shown(paths: &[&PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    fn shown_list(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    fn path_string(parts: &[&str]) -> String {
        parts
            .iter()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn matches_in_order_ignoring_case() {
        assert!(score("wsmod", "src/workspace/mod.rs").is_some());
        assert!(score("WSMOD", "src/workspace/mod.rs").is_some());
        assert!(score("domws", "src/workspace/mod.rs").is_none());
    }

    #[test]
    fn file_names_and_word_starts_rank_first() {
        let list = files(&["src/main.rs", "docs/maintenance/notes.md", "src/domain.rs"]);
        assert_eq!(shown(&rank("main", &list, 10))[0], "src/main.rs");

        let list = files(&[
            "src/workspace/tab_strip.rs",
            "src/tab_color.rs",
            "src/storage.rs",
        ]);
        assert_eq!(shown(&rank("tabc", &list, 10))[0], "src/tab_color.rs");
    }

    #[test]
    fn empty_query_keeps_order_and_limit_caps_results() {
        let list = files(&["a", "b", "c"]);
        assert_eq!(shown(&rank("", &list, 2)), ["a", "b"]);
        assert!(rank("zzz", &list, 10).is_empty());
    }

    #[test]
    fn walks_folders_skipping_hidden_and_git() {
        let root = std::env::temp_dir().join(format!("agentcode-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["src/nested", ".git", "node_modules/pkg", ".config"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "README.md",
            "src/main.rs",
            "src/nested/deep.rs",
            ".git/HEAD",
            "node_modules/pkg/index.js",
            ".config/x",
            ".env",
        ] {
            std::fs::write(root.join(file), "").unwrap();
        }

        assert_eq!(
            shown_list(&list_files(&root, false)),
            [
                "README.md".to_owned(),
                path_string(&["src", "main.rs"]),
                path_string(&["src", "nested", "deep.rs"]),
            ]
        );
        let all = shown_list(&list_files(&root, true));
        let node_modules_index = path_string(&["node_modules", "pkg", "index.js"]);
        let git_prefix = format!(".git{}", std::path::MAIN_SEPARATOR);
        assert!(
            all.iter().any(|i| i == ".env") && all.iter().any(|i| i == &node_modules_index)
        );
        assert!(!all.iter().any(|file| file.starts_with(&git_prefix)));
    }

    /// A name that isn't valid UTF-8 has to survive listing as a real path, or
    /// Quick Open and Find in Files can only ever show a spelling that doesn't
    /// exist on disk.
    #[cfg(unix)]
    #[test]
    fn names_that_are_not_utf8_stay_usable_paths() {
        use std::os::unix::ffi::OsStrExt as _;

        let root =
            std::env::temp_dir().join(format!("agentcode-index-nonutf8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let name = std::ffi::OsStr::from_bytes(b"caf\xFF.rs");
        std::fs::write(root.join(name), "hit\n").unwrap();
        std::fs::write(root.join("plain.rs"), "hit\n").unwrap();

        let listed = list_files(&root, false);
        assert!(
            listed.contains(&PathBuf::from(name)),
            "the real path must be listed: {listed:?}"
        );

        // The real path opens the file; the lossy spelling it would have had
        // before does not exist.
        assert!(root.join(name).is_file());
        assert!(!root.join(name.to_string_lossy().as_ref()).exists());

        // Scoring runs on the displayed name, but the returned path is the one
        // that can be opened.
        let best = rank("caf", &listed, 10);
        assert!(
            best.iter().any(|path| path.as_os_str() == name),
            "ranking must return the openable path"
        );
    }
}
