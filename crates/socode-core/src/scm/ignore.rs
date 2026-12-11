//! Ignoring files for this clone only: `.git/info/exclude` works as a
//! `.gitignore` that is never committed or shared.
use super::*;
use std::collections::HashSet;
use std::path::PathBuf;

/// One exclude line naming exactly `path` (relative to the repository's top
/// folder): anchored there, with the pattern characters taken literally.
fn exclude_line(path: &str) -> String {
    let mut line = String::with_capacity(path.len() + 2);
    line.push('/');
    for ch in path.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[') {
            line.push('\\');
        }
        line.push(ch);
    }
    // A trailing space is dropped unless escaped.
    if line.ends_with(' ') {
        line.insert(line.len() - 1, '\\');
    }
    line
}

/// Hide `paths` (relative to `cwd`) from Git in this clone only, by adding
/// them to `.git/info/exclude`. A path ending in `/` is a folder, hidden with
/// everything in it. Only files Git does not track yet are hidden this way;
/// a path already listed is not added twice.
pub fn ignore_locally(cwd: &Path, paths: &[String]) -> Result<(), String> {
    let root = expand_home(cwd);
    if !git_is_work_tree(&root) {
        return Err("Not a git repository".into());
    }
    if paths.is_empty() {
        return Ok(());
    }
    let prefix = git_stdout(&root, &["rev-parse", "--show-prefix"]).unwrap_or_default();
    let mut lines = Vec::with_capacity(paths.len());
    for path in paths {
        let (path, folder) = match path.strip_suffix('/') {
            Some(path) => (path, "/"),
            None => (path.as_str(), ""),
        };
        let relative = resolve_repo_path(&root, path)?;
        if relative.contains('\n') {
            return Err("A file name with a line break cannot be ignored".into());
        }
        lines.push(exclude_line(&format!("{prefix}{relative}")) + folder);
    }
    // Worktrees share the main checkout's file; git knows where it is.
    let file = git_stdout(&root, &["rev-parse", "--git-path", "info/exclude"])
        .filter(|path| !path.is_empty())
        .ok_or("Could not find the repository's exclude file")?;
    let file = root.join(PathBuf::from(file));
    let mut text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("Could not read {}: {error}", file.display())),
    };
    let known: HashSet<String> = text
        .lines()
        .map(|line| line.trim_end().to_owned())
        .collect();
    lines.retain(|line| !known.contains(line));
    lines.dedup();
    if lines.is_empty() {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for line in &lines {
        text.push_str(line);
        text.push('\n');
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
    }
    std::fs::write(&file, text)
        .map_err(|error| format!("Could not write {}: {error}", file.display()))
}
