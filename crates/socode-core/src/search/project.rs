//! Project content search: ripgrep's walker and searcher, in process. Every
//! core reads files at once, `.gitignore` is honoured the way VS Code and
//! ripgrep honour it, and binary files (any NUL byte) are skipped. Files are
//! read through `file_cache`, so a project searched once is searched again
//! from memory.
use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{sinks::Lossy, BinaryDetection, SearcherBuilder};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

use super::file_cache;
const MAX_MATCHES: usize = 500;
/// The most characters of a matching line kept as its preview.
pub(crate) const PREVIEW_CHARS: usize = 240;
/// How many of those come before the match.
pub(crate) const PREVIEW_LEAD: usize = 60;

/// `line` cut to a window around the match at `column` (1-based, in
/// characters), with … where text was left out. A minified bundle is one
/// line of megabytes; nothing may hand that to the text shaper.
fn clip_preview(line: &str, column: u32) -> String {
    if line.char_indices().nth(PREVIEW_CHARS).is_none() {
        return line.to_owned();
    }
    let at = (column.max(1) as usize - 1).saturating_sub(PREVIEW_LEAD);
    let mut chars = line.char_indices().skip(at);
    let Some((from, _)) = chars.next() else {
        return String::new();
    };
    let to = line[from..]
        .char_indices()
        .nth(PREVIEW_CHARS)
        .map_or(line.len(), |(i, _)| from + i);
    format!(
        "{}{}{}",
        if from > 0 { "…" } else { "" },
        &line[from..to],
        if to < line.len() { "…" } else { "" }
    )
}
/// Files larger than this are not read: dumps, databases and logs, never
/// code anyone searches.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct SearchOptions {
    pub cwd: String,
    pub query: String,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub whole_word: bool,
    #[serde(default)]
    pub regex: bool,
    pub include: Option<String>,
    pub exclude: Option<String>,
    #[serde(default)]
    pub search_id: String,
    /// Search the files `.gitignore` hides too (dependency and build folders
    /// stay out).
    #[serde(default)]
    pub include_ignored: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SearchMatch {
    pub path: String,
    pub relative: String,
    pub line: u32,
    pub column: u32,
    pub preview: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub matches: Vec<SearchMatch>,
    pub truncated: bool,
}

/// Byte ranges for the first highlighted match in each project-search preview.
/// Compile once for the complete result set, away from the UI's paint path.
pub fn preview_ranges(
    matches: &[SearchMatch],
    options: &SearchOptions,
) -> Vec<Option<std::ops::Range<usize>>> {
    let pattern = if options.regex {
        options.query.trim().to_owned()
    } else {
        regex::escape(options.query.trim())
    };
    let matcher = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .ok();
    matches
        .iter()
        .map(|m| {
            matcher
                .as_ref()?
                .find(m.preview.trim_end())
                .map(|found| found.range())
        })
        .collect()
}

pub fn search_project(
    root: &Path,
    options: &SearchOptions,
    cancel: &AtomicBool,
) -> Result<SearchResult, String> {
    search_project_streaming(root, options, cancel, &|_| {})
}

/// [`search_project`], calling `found` with each file's matches as soon as
/// that file is searched, from the searching threads, in no particular
/// order. The result returned at the end holds them all, sorted.
pub fn search_project_streaming(
    root: &Path,
    options: &SearchOptions,
    cancel: &AtomicBool,
    found: &(dyn Fn(&[SearchMatch]) + Sync),
) -> Result<SearchResult, String> {
    search_with(root, options, cancel, found, 0)
}

/// A search of one project on `threads` threads (0: as many as the walk
/// chooses for a search that runs alone).
fn search_with(
    root: &Path,
    options: &SearchOptions,
    cancel: &AtomicBool,
    found: &(dyn Fn(&[SearchMatch]) + Sync),
    threads: usize,
) -> Result<SearchResult, String> {
    let expanded = crate::scm::expand_home(root);
    let root = expanded.as_path();
    let query = options.query.trim();
    if query.is_empty() || cancel.load(Ordering::Acquire) || !crate::files::is_indexable_root(root)
    {
        return Ok(SearchResult {
            matches: Vec::new(),
            truncated: false,
        });
    }

    walk_search(root, options, query, cancel, found, threads)
}

/// The most threads searches use together: what a single walk chooses for
/// itself, the cores up to twelve.
fn search_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |cores| cores.get())
        .min(12)
}

/// How `projects` searches share `threads` threads: how many of them run at
/// once, and the threads each of those gets. Together they never use more
/// than `threads`, however many projects there are.
fn share_threads(projects: usize, threads: usize) -> (usize, usize) {
    let threads = threads.max(1);
    let at_once = projects.clamp(1, threads);
    (at_once, threads / at_once)
}

/// Searches several projects, each the folder its options name as `cwd`,
/// and gives their results in the same order. They run side by side and
/// share the threads one search would use: a few projects split them, and
/// more projects than threads wait their turn on one thread each, so many
/// open projects do not start many times the threads the machine has.
pub fn search_projects(
    searches: &[SearchOptions],
    cancel: &AtomicBool,
) -> Vec<Result<SearchResult, String>> {
    let (at_once, threads) = share_threads(searches.len(), search_threads());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<Mutex<Option<Result<SearchResult, String>>>> =
        searches.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        let (next, results) = (&next, &results);
        let workers: Vec<_> = (0..at_once.min(searches.len()))
            .map(|_| {
                scope.spawn(move || loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(options) = searches.get(index) else {
                        break;
                    };
                    let result =
                        search_with(Path::new(&options.cwd), options, cancel, &|_| {}, threads);
                    *results[index].lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
                })
            })
            .collect();
        // A search that panicked leaves its result missing; the others'
        // results stay.
        for worker in workers {
            let _ = worker.join();
        }
    });
    results
        .into_iter()
        .map(|result| {
            result
                .into_inner()
                .unwrap_or_else(|p| p.into_inner())
                .unwrap_or_else(|| Err("search failed".into()))
        })
        .collect()
}

/// Reads every file a search of `root` would read into memory, so the first
/// search finds them there. Run it in the background when a search is
/// likely (the search palette opening); a second call for a project already
/// read only lists it again.
pub fn warm_project(root: &Path, include_ignored: bool, cancel: &AtomicBool) {
    let expanded = crate::scm::expand_home(root);
    let root = expanded.as_path();
    if !crate::files::is_indexable_root(root) {
        return;
    }
    // One warm-up per project at a time, and none again soon after one: the
    // palette opens often, and searches keep what they read anyway.
    let key = (root.to_path_buf(), include_ignored);
    {
        let mut warming = WARMING.lock().unwrap_or_else(|p| p.into_inner());
        match warming.get(&key) {
            Some(None) => return,
            Some(Some(done)) if done.elapsed() < WARM_AGAIN_AFTER => return,
            _ => {}
        }
        warming.insert(key.clone(), None);
    }
    walker(root, include_ignored, None)
        .build_parallel()
        .run(|| {
            Box::new(move |entry| {
                if cancel.load(Ordering::Relaxed) {
                    return WalkState::Quit;
                }
                if let Ok(entry) = entry {
                    if let Some(metadata) = searched_file(&entry) {
                        let _ = file_cache::read(entry.path(), &metadata);
                    }
                }
                WalkState::Continue
            })
        });
    let mut warming = WARMING.lock().unwrap_or_else(|p| p.into_inner());
    if cancel.load(Ordering::Relaxed) {
        warming.remove(&key);
    } else {
        warming.insert(key, Some(std::time::Instant::now()));
    }
}

/// Projects being warmed (None) or warmed at a time.
type Warming = HashMap<(PathBuf, bool), Option<std::time::Instant>>;
static WARMING: LazyLock<Mutex<Warming>> = LazyLock::new(Default::default);
const WARM_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether the walk goes into a folder. `.git` never; a folder holding a
/// Python environment (`pyvenv.cfg`) never, whatever it is called; and when
/// ignored files are searched too, dependency and build folders stay out by
/// name, since `.gitignore` no longer keeps them out.
fn enters(dir: &Path, include_ignored: bool) -> bool {
    let name = dir.file_name().and_then(|name| name.to_str()).unwrap_or("");
    if name == ".git" || dir.join("pyvenv.cfg").is_file() || crate::files::is_private_dir(dir) {
        return false;
    }
    !(include_ignored && crate::files::skip_walk_dir_name(name))
}

/// The walk over the files a search reads. Folders that `exclude` leaves out
/// are not entered.
fn walker(root: &Path, include_ignored: bool, exclude: Option<Gitignore>) -> WalkBuilder {
    let respect = !include_ignored;
    let top = root.to_path_buf();
    let mut walk = WalkBuilder::new(root);
    walk.hidden(false)
        .git_ignore(respect)
        .git_exclude(respect)
        .git_global(respect)
        .ignore(respect)
        .parents(respect)
        // A folder that is not a repository still has its `.gitignore` read.
        .require_git(false)
        .max_filesize(Some(MAX_FILE_BYTES))
        .filter_entry(move |entry| {
            if !entry.file_type().is_some_and(|kind| kind.is_dir()) || entry.depth() == 0 {
                return true;
            }
            let excluded = exclude.as_ref().is_some_and(|exclude| {
                (entry.path().strip_prefix(&top)).is_ok_and(|relative| {
                    exclude
                        .matched_path_or_any_parents(relative, true)
                        .is_ignore()
                })
            });
            !excluded && enters(entry.path(), include_ignored)
        });
    walk
}

/// The metadata of a walked entry that is a file to search.
fn searched_file(entry: &ignore::DirEntry) -> Option<std::fs::Metadata> {
    if !entry.file_type().is_some_and(|kind| kind.is_file()) || entry.file_name() == ".DS_Store" {
        return None;
    }
    entry.metadata().ok()
}

fn walk_search(
    root: &Path,
    options: &SearchOptions,
    query: &str,
    cancel: &AtomicBool,
    report: &(dyn Fn(&[SearchMatch]) + Sync),
    threads: usize,
) -> Result<SearchResult, String> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(!options.case_sensitive)
        .word(options.whole_word)
        .fixed_strings(!options.regex)
        .line_terminator(Some(b'\n'))
        .build(query)
        .map_err(|error| error.to_string())?;
    let filters = PathFilters::new(&options.include, &options.exclude)?;

    let found = Mutex::new(Vec::new());
    let full = AtomicBool::new(false);
    let (matcher, found, full, filters) = (&matcher, &found, &full, &filters);
    walker(root, options.include_ignored, filters.exclude.clone())
        .threads(threads)
        .build_parallel()
        .run(|| {
            // Binary files never reach the searcher: a NUL byte anywhere
            // marks one (see `file_cache`).
            let mut searcher = SearcherBuilder::new()
                .binary_detection(BinaryDetection::none())
                .line_number(true)
                .build();
            Box::new(move |entry| {
                if cancel.load(Ordering::Relaxed) || full.load(Ordering::Relaxed) {
                    return WalkState::Quit;
                }
                let Ok(entry) = entry else {
                    return WalkState::Continue;
                };
                let Some(metadata) = searched_file(&entry) else {
                    return WalkState::Continue;
                };
                let path = entry.path();
                let Ok(relative) = path.strip_prefix(root) else {
                    return WalkState::Continue;
                };
                if !filters.allow(relative) {
                    return WalkState::Continue;
                }
                let relative = relative.to_string_lossy().replace('\\', "/");
                let Some(file_cache::Contents::Text(text)) = file_cache::read(path, &metadata)
                else {
                    return WalkState::Continue;
                };
                let mut lines: Vec<(u32, u32, String)> = Vec::new();
                let sink = Lossy(|number, line: &str| {
                    let line = line.trim_end_matches(['\n', '\r']);
                    let column = matcher
                        .find(line.as_bytes())
                        .ok()
                        .flatten()
                        .and_then(|found| line.get(..found.start()))
                        .map_or(1, |before| before.chars().count() as u32 + 1);
                    lines.push((number as u32, column, clip_preview(line, column)));
                    Ok(lines.len() < MAX_MATCHES && !cancel.load(Ordering::Relaxed))
                });
                if searcher.search_slice(matcher, &text, sink).is_err() || lines.is_empty() {
                    return WalkState::Continue;
                }
                let shown = crate::scm::path_to_js(path);
                let file: Vec<SearchMatch> = lines
                    .into_iter()
                    .map(|(line, column, preview)| SearchMatch {
                        path: shown.clone(),
                        relative: relative.clone(),
                        line,
                        column,
                        preview,
                    })
                    .collect();
                if !cancel.load(Ordering::Relaxed) {
                    report(&file);
                }
                let mut found = found
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                found.extend(file);
                if found.len() >= MAX_MATCHES {
                    full.store(true, Ordering::Relaxed);
                    return WalkState::Quit;
                }
                WalkState::Continue
            })
        });

    if cancel.load(Ordering::Acquire) {
        return Ok(SearchResult {
            matches: Vec::new(),
            truncated: false,
        });
    }
    let mut matches = std::mem::take(&mut *found.lock().unwrap_or_else(|p| p.into_inner()));
    // Files finish in whatever order the threads reach them; the list reads
    // by path and line.
    matches.sort_by(|a, b| a.relative.cmp(&b.relative).then(a.line.cmp(&b.line)));
    let truncated = full.load(Ordering::Relaxed) || matches.len() > MAX_MATCHES;
    matches.truncate(MAX_MATCHES);
    Ok(SearchResult { matches, truncated })
}

#[cfg(test)]
fn find_on_line(line: &str, needle: &str, options: &SearchOptions) -> Option<u32> {
    let matcher = regex::RegexBuilder::new(&regex::escape(needle))
        .case_insensitive(!options.case_sensitive)
        .build()
        .ok()?;
    find_with_matcher(line, &matcher, options.whole_word)
}

#[cfg(test)]
fn find_with_matcher(line: &str, matcher: &regex::Regex, whole_word: bool) -> Option<u32> {
    let result = matcher
        .find_iter(line)
        .find(|m| !whole_word || is_word_boundary(line, m.start(), m.len()))
        .map(|m| (line[..m.start()].chars().count() + 1) as u32);
    result
}

#[cfg(test)]
fn is_word_boundary(line: &str, start: usize, len: usize) -> bool {
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    !line[..start].chars().next_back().is_some_and(word)
        && !line[start + len..].chars().next().is_some_and(word)
}

fn glob_tokens(value: &Option<String>) -> Vec<String> {
    value
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// The "files to include" and "files to exclude" filters of a search. Each
/// is a comma-separated list of globs read the way a `.gitignore` line (and
/// ripgrep's `--glob`) is: `*.rs` is any Rust file, `src` everything in a
/// folder or file of that name, `src/*.rs` only the files right in `src`,
/// `src/**/*.rs` those at any depth below it. They narrow what the walk
/// finds and never bring back a file that is ignored.
struct PathFilters {
    include: Option<Gitignore>,
    exclude: Option<Gitignore>,
}

impl PathFilters {
    fn new(include: &Option<String>, exclude: &Option<String>) -> Result<Self, String> {
        Ok(Self {
            include: glob_set(include)?,
            exclude: glob_set(exclude)?,
        })
    }

    /// Whether the file at `relative` (to the search's root) is searched.
    fn allow(&self, relative: &Path) -> bool {
        let matches = |globs: &Gitignore| {
            globs
                .matched_path_or_any_parents(relative, false)
                .is_ignore()
        };
        self.include.as_ref().is_none_or(matches) && !self.exclude.as_ref().is_some_and(matches)
    }
}

/// The globs of one filter, or None when it names none.
fn glob_set(value: &Option<String>) -> Result<Option<Gitignore>, String> {
    let globs = glob_tokens(value);
    if globs.is_empty() {
        return Ok(None);
    }
    // The paths matched are relative, so the set needs no root of its own.
    let mut builder = GitignoreBuilder::new("");
    for glob in &globs {
        // `./src` is `src` from the root; a leading `!` or `#` is part of a
        // name here, not a negation or a comment.
        let glob = glob.trim_start_matches("./");
        let line = match glob.chars().next() {
            Some('!' | '#') => format!("\\{glob}"),
            _ => glob.to_owned(),
        };
        builder
            .add_line(None, &line)
            .map_err(|error| error.to_string())?;
    }
    builder.build().map(Some).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(query: &str) -> SearchOptions {
        SearchOptions {
            cwd: String::new(),
            query: query.into(),
            case_sensitive: false,
            whole_word: false,
            regex: false,
            include: None,
            exclude: None,
            search_id: String::new(),
            include_ignored: false,
        }
    }
    fn git(root: &Path, args: &[&str]) {
        assert!(std::process::Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    }
    #[test]
    fn git_search_reaches_ignored_files_only_on_request() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        let write = |relative: &str, text: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(".gitignore", ".env\nnode_modules/\nenv/\nlogs/\n");
        write("src/a.rs", "let key = \"zzneedle\";\n");
        write(".env", "KEY=zzneedle\n");
        write("node_modules/pkg/index.js", "zzneedle\n");
        // A Python environment under a name the skip list does not know.
        write("env/pyvenv.cfg", "home = /usr/bin\n");
        write("env/lib/site.py", "zzneedle\n");
        // An ignored folder that is not an environment is still searched.
        write("logs/app.log", "zzneedle\n");
        git(root, &["add", ".gitignore", "src/a.rs"]);
        let found = |include: bool| {
            let mut found: Vec<String> = search_project(
                root,
                &SearchOptions {
                    include_ignored: include,
                    ..options("zzneedle")
                },
                &AtomicBool::new(false),
            )
            .unwrap()
            .matches
            .into_iter()
            .map(|m| m.relative)
            .collect();
            found.sort();
            found
        };
        assert_eq!(found(false), ["src/a.rs"]);
        assert_eq!(
            found(true),
            [".env", "logs/app.log", "src/a.rs"],
            "node_modules and the Python environment stay out"
        );
    }

    #[test]
    fn fallback_finds_literal_content_and_unicode_columns_and_skips_binary() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "first\né🙂 Needle.*\n").unwrap();
        std::fs::write(dir.path().join("binary"), b"\0Needle.*").unwrap();
        let result =
            search_project(dir.path(), &options("needle.*"), &AtomicBool::new(false)).unwrap();
        assert_eq!(result.matches.len(), 1);
        assert_eq!((result.matches[0].line, result.matches[0].column), (2, 4));
        assert!(!result.truncated);
        assert!(
            search_project(dir.path(), &options("absent"), &AtomicBool::new(false))
                .unwrap()
                .matches
                .is_empty()
        );
        assert!(
            search_project(dir.path(), &options("needle"), &AtomicBool::new(true))
                .unwrap()
                .matches
                .is_empty()
        );
    }
    #[test]
    fn search_honors_filters_and_stops_at_the_match_limit() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "--quiet"]);
        std::fs::write(dir.path().join("many.txt"), "needle\n".repeat(2000)).unwrap();
        std::fs::write(dir.path().join("other.rs"), "needle\n").unwrap();
        git(dir.path(), &["add", "."]);
        let cancel = AtomicBool::new(false);
        let mut opts = options("needle");
        opts.include = Some("*.rs".into());
        let found = search_project(dir.path(), &opts, &cancel).unwrap();
        assert_eq!(found.matches.len(), 1);
        assert_eq!(found.matches[0].relative, "other.rs");
        let limited = search_project(dir.path(), &options("needle"), &cancel).unwrap();
        assert_eq!(limited.matches.len(), 500);
        assert!(limited.truncated);
        assert!(limited
            .matches
            .iter()
            .all(|m| m.preview == "needle" && m.line > 0 && m.column == 1));
        // Results read by path, then line.
        assert!(limited
            .matches
            .windows(2)
            .all(|pair| (&pair[0].relative, pair[0].line) < (&pair[1].relative, pair[1].line)));
        assert!(search_project(dir.path(), &options("nothing"), &cancel)
            .unwrap()
            .matches
            .is_empty());
    }
    #[test]
    fn include_and_exclude_filters_are_globs_like_gitignore_lines() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "--quiet"]);
        let write = |relative: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "zzneedle\n").unwrap();
        };
        std::fs::write(root.join(".gitignore"), "ignored.rs\n").unwrap();
        for file in [
            "top.rs",
            "ignored.rs",
            "src/a.rs",
            "src/a.rs.bak",
            "src/deep/b.rs",
            "src/deep/notes.md",
            "docs/src/c.rs",
            "build/out.rs",
            "!odd.txt",
        ] {
            write(file);
        }
        let found = |include: Option<&str>, exclude: Option<&str>| {
            let mut found: Vec<String> = search_project(
                root,
                &SearchOptions {
                    include: include.map(str::to_owned),
                    exclude: exclude.map(str::to_owned),
                    ..options("zzneedle")
                },
                &AtomicBool::new(false),
            )
            .unwrap()
            .matches
            .into_iter()
            .map(|m| m.relative)
            .collect();
            found.sort();
            found
        };
        let rust = [
            "build/out.rs",
            "docs/src/c.rs",
            "src/a.rs",
            "src/deep/b.rs",
            "top.rs",
        ];
        // An extension at any depth, and only that extension.
        assert_eq!(found(Some("*.rs"), None), rust);
        assert_eq!(found(Some("**/*.rs"), None), rust);
        // A path with a slash starts at the root; `*` stays in one folder
        // and `**` crosses them.
        assert_eq!(found(Some("src/*.rs"), None), ["src/a.rs"]);
        assert_eq!(
            found(Some("src/**/*.rs"), None),
            ["src/a.rs", "src/deep/b.rs"]
        );
        assert_eq!(
            found(Some("./src/deep"), None),
            found(Some("src/deep/**"), None)
        );
        assert_eq!(
            found(Some("src/deep"), None),
            ["src/deep/b.rs", "src/deep/notes.md"]
        );
        // A bare name is a folder (or file) of that name anywhere.
        assert_eq!(
            found(Some("src"), None),
            [
                "docs/src/c.rs",
                "src/a.rs",
                "src/a.rs.bak",
                "src/deep/b.rs",
                "src/deep/notes.md"
            ]
        );
        // Several globs, with spaces around the commas.
        assert_eq!(
            found(Some("*.md , top.rs"), None),
            ["src/deep/notes.md", "top.rs"]
        );
        // Excludes take files and whole folders out, also from an include.
        assert_eq!(
            found(Some("*.rs"), Some("build/, src/deep")),
            ["docs/src/c.rs", "src/a.rs", "top.rs"]
        );
        assert_eq!(found(None, Some("*.rs, *.bak, *.md")), ["!odd.txt"]);
        // A leading `!` is part of the name, not a negation.
        assert_eq!(found(Some("!odd.txt"), None), ["!odd.txt"]);
        // An include never brings back a file that is ignored.
        assert!(found(Some("ignored.rs"), None).is_empty());
    }

    #[test]
    fn several_projects_share_the_threads_of_one_search() {
        // A few projects split the threads; none is left without one.
        assert_eq!(share_threads(1, 10), (1, 10));
        assert_eq!(share_threads(2, 10), (2, 5));
        assert_eq!(share_threads(3, 10), (3, 3));
        assert_eq!(share_threads(10, 10), (10, 1));
        // More projects than threads take turns, one thread each.
        assert_eq!(share_threads(40, 10), (10, 1));
        assert_eq!(share_threads(5, 1), (1, 1));
        assert_eq!(share_threads(0, 10), (1, 10));
        assert_eq!(share_threads(3, 0), (1, 1));
        for projects in 1..=64 {
            for threads in 1..=12 {
                let (at_once, each) = share_threads(projects, threads);
                assert!(each >= 1 && at_once * each <= threads);
            }
        }

        // More projects than any machine has threads for: each one's result
        // comes back, in the order asked.
        let dir = tempfile::tempdir().unwrap();
        let searches: Vec<SearchOptions> = (0..30)
            .map(|project| {
                let root = dir.path().join(format!("project-{project}"));
                std::fs::create_dir_all(&root).unwrap();
                for file in 0..=project % 3 {
                    std::fs::write(root.join(format!("{file}.txt")), "zzneedle\n").unwrap();
                }
                SearchOptions {
                    cwd: root.to_string_lossy().into_owned(),
                    ..options("zzneedle")
                }
            })
            .collect();
        let found = search_projects(&searches, &AtomicBool::new(false));
        assert_eq!(found.len(), 30);
        for (project, (result, options)) in found.iter().zip(&searches).enumerate() {
            let matches = &result.as_ref().unwrap().matches;
            assert_eq!(matches.len(), project % 3 + 1, "project {project}");
            assert!(matches.iter().all(|m| m.path.starts_with(&options.cwd)));
        }
        // One project's mistake is its own result; a missing folder is empty.
        let mut broken = searches[0].clone();
        broken.cwd = dir.path().join("gone").to_string_lossy().into_owned();
        let found = search_projects(&[broken, searches[1].clone()], &AtomicBool::new(false));
        assert!(found[0].as_ref().unwrap().matches.is_empty());
        assert_eq!(found[1].as_ref().unwrap().matches.len(), 2);
        assert!(search_projects(&[], &AtomicBool::new(false)).is_empty());
    }

    #[test]
    fn a_huge_line_is_previewed_as_a_short_window_around_the_match() {
        assert_eq!(clip_preview("short line", 3), "short line");
        let line = format!("{}needle{}", "é".repeat(5000), "ü".repeat(5000));
        let preview = clip_preview(&line, 5001);
        assert!(
            preview.chars().count() <= PREVIEW_CHARS + 2,
            "{}",
            preview.chars().count()
        );
        assert!(preview.contains("needle"), "the match stays in view");
        assert!(preview.starts_with('…') && preview.ends_with('…'));
        // A match near the start keeps the start.
        let head = format!("needle{}", "x".repeat(10_000));
        let preview = clip_preview(&head, 1);
        assert!(
            preview.starts_with("needle") && preview.ends_with('…') && !preview.starts_with('…')
        );
        // A column past the end (regex searches report 1) never panics.
        assert!(clip_preview(&"y".repeat(1000), 99_999).is_empty());
        // Searching a repository gives the same short windows.
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "--quiet"]);
        std::fs::write(
            dir.path().join("bundle.min.js"),
            format!("{}needle{}\n", "a".repeat(400_000), "b".repeat(400_000)),
        )
        .unwrap();
        git(dir.path(), &["add", "."]);
        let found =
            search_project(dir.path(), &options("needle"), &AtomicBool::new(false)).unwrap();
        assert_eq!(found.matches.len(), 1);
        let m = &found.matches[0];
        assert!(
            m.preview.chars().count() <= PREVIEW_CHARS + 2,
            "{}",
            m.preview.len()
        );
        assert!(m.preview.contains("needle"));
        assert_eq!(
            m.column, 400_001,
            "opening the file still lands on the match"
        );
    }

    #[test]
    fn matches_arrive_per_file_and_a_second_search_reads_from_memory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.txt"), "needle one\nneedle two\n").unwrap();
        std::fs::write(root.join("b.txt"), "a needle\n").unwrap();
        std::fs::write(root.join("c.txt"), "nothing here\n").unwrap();
        let streamed = Mutex::new(Vec::new());
        let found = search_project_streaming(
            &root,
            &options("needle"),
            &AtomicBool::new(false),
            &|file: &[SearchMatch]| {
                let mut streamed = streamed.lock().unwrap();
                streamed.push((file[0].relative.clone(), file.len()));
            },
        )
        .unwrap();
        let mut streamed = streamed.into_inner().unwrap();
        streamed.sort();
        assert_eq!(streamed, [("a.txt".to_owned(), 2), ("b.txt".to_owned(), 1)]);
        assert_eq!(found.matches.len(), 3);
        // Every file read is kept, even one without a match.
        assert!(file_cache::kept(&root.join("c.txt")));

        // An edited file is read again; the others come from memory.
        std::fs::write(root.join("b.txt"), "no match any more, a longer line\n").unwrap();
        let found = search_project(&root, &options("needle"), &AtomicBool::new(false)).unwrap();
        let files: Vec<_> = found.matches.iter().map(|m| m.relative.as_str()).collect();
        assert_eq!(files, ["a.txt", "a.txt"]);

        // Warming reads a project without searching it.
        std::fs::write(root.join("d.txt"), "warm\n").unwrap();
        warm_project(&root, false, &AtomicBool::new(false));
        assert!(file_cache::kept(&root.join("d.txt")));
    }

    #[test]
    fn regular_expressions_find_their_column_and_a_broken_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.py"), "x = 1\nlet value_42 = f()\n").unwrap();
        let mut opts = options(r"value_\d+");
        opts.regex = true;
        let found = search_project(dir.path(), &opts, &AtomicBool::new(false)).unwrap();
        assert_eq!(found.matches.len(), 1);
        assert_eq!((found.matches[0].line, found.matches[0].column), (2, 5));
        opts.query = "(".into();
        assert!(search_project(dir.path(), &opts, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn whole_word_unicode_does_not_slice_inside_utf8() {
        let mut opts = options("é");
        opts.whole_word = true;
        assert_eq!(find_on_line("café é!", "é", &opts), Some(6));
    }
}
