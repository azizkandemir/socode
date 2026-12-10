//! Cloning a remote repository into a new folder, for the Clone Repository
//! dialog. Git authenticates as it does in a terminal (credential helpers, SSH
//! keys and agent); nothing here stores or asks for a credential.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The error of a clone its `cancel` flag stopped.
pub const CLONE_CANCELLED: &str = "Cancelled";

const NO_GIT: &str = "Git is not installed or not on your PATH.";
const INVALID_URL: &str = "Enter an HTTPS or SSH repository URL.";

/// A step of a running clone ("Receiving objects") and how far along it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloneProgress {
    pub step: String,
    pub percent: u8,
}

/// The folder Git names a clone of `url`: its last segment without `.git`.
pub fn clone_folder_name(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let name = url.rsplit(['/', ':']).next()?;
    (!matches!(name, "" | "." | "..")).then(|| name.to_owned())
}

/// Why `url` cannot be cloned, when it is not an HTTPS (`https://`, `http://`),
/// SSH (`ssh://`, `user@host:path`), `git://` or `file://` repository address.
/// Anything else is refused, as Git would run a command for some of it
/// (`ext::`) or read it as an option.
pub fn clone_url_check(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("Enter a repository URL.".into());
    }
    let lower = url.to_ascii_lowercase();
    let scheme = ["https://", "http://", "ssh://", "git://", "file://"]
        .into_iter()
        .find(|scheme| lower.starts_with(scheme));
    let (host, path) = match scheme {
        Some(scheme) => {
            let rest = &url[scheme.len()..];
            rest.split_once('/').unwrap_or((rest, ""))
        }
        // The SSH short form, `user@host:path`. Another scheme (`ftp://`) and
        // `transport::address` are not it.
        None => match url.split_once(':') {
            Some((host, path))
                if !host.contains('/') && !path.starts_with(':') && !url.contains("://") =>
            {
                (host, path)
            }
            _ => ("", ""),
        },
    };
    // ssh would read a host that starts with a dash as one of its options.
    let host_ok = match scheme {
        Some("file://") => true,
        _ => !host.is_empty() && !host.rsplit('@').next().unwrap_or(host).starts_with('-'),
    };
    let plain =
        !url.starts_with('-') && !url.contains(|c: char| c.is_whitespace() || c.is_control());
    if plain && host_ok && !path.trim_matches('/').is_empty() {
        Ok(())
    } else {
        Err(INVALID_URL.into())
    }
}

/// The folder `name` in `parent` that a clone would make. An error when `name`
/// is not one folder name, `parent` is not a folder, or something is already
/// there: a clone never writes into what exists.
pub fn clone_destination(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if matches!(name, "" | "." | "..") || name.contains(['/', '\\']) {
        return Err("Enter a folder name without slashes.".into());
    }
    if !parent.is_dir() {
        return Err(format!("{} is not a folder.", parent.display()));
    }
    let dest = parent.join(name);
    // A link to nothing is something too.
    if dest.symlink_metadata().is_ok() {
        return Err(format!("{name} already exists in {}.", parent.display()));
    }
    Ok(dest)
}

/// `text` without the user and password of the URLs in it. A URL runs to the
/// next space or quote and everything before its last `@` goes, so a password
/// with a slash in it is hidden too.
fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"'))
            .unwrap_or(tail.len());
        let (url, after) = tail.split_at(end);
        match url.rfind('@') {
            Some(host) => {
                out.push_str("***");
                out.push_str(&url[host..]);
            }
            None => out.push_str(url),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// A progress meter line of Git's ("Receiving objects:  45% (9/20)").
fn progress(line: &str) -> Option<CloneProgress> {
    let (step, percent) = line.split_once('%')?.0.rsplit_once(':')?;
    let step = step.strip_prefix("remote:").unwrap_or(step).trim();
    let percent = percent.trim().parse::<u8>().ok().filter(|p| *p <= 100)?;
    (!step.is_empty()).then(|| CloneProgress {
        step: step.to_owned(),
        percent,
    })
}

/// What Git's output for a failed clone means, with its own line after it.
/// Git runs with `LC_ALL=C` here, so its messages are the English ones.
fn explain(output: &str) -> String {
    let output = redact(output);
    let lower = output.to_lowercase();
    let says = |texts: &[&str]| texts.iter().any(|text| lower.contains(text));
    let summary = if says(&[
        "no space left on device",
        "disk quota exceeded",
        "not enough space",
    ]) {
        "There is not enough disk space to clone the repository."
    } else if says(&["host key verification failed"]) {
        "The server's SSH host key is not trusted yet. Connect to it once in a terminal to accept the key."
    } else if says(&[
        "authentication failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "invalid username or password",
        // ssh names the methods it tried: "Permission denied (publickey)".
        "permission denied (",
        "returned error: 401",
        "returned error: 403",
    ]) {
        "Authentication failed. Check the URL, and that your Git credential helper or SSH key can read this repository."
    } else if says(&[
        "repository not found",
        "' not found",
        "could not be found",
        "does not appear to be a git repository",
        "returned error: 404",
    ]) {
        "Repository not found, or you do not have access to it."
    } else if says(&[
        "could not resolve host",
        "connection refused",
        "connection timed out",
        "operation timed out",
        "network is unreachable",
        "no route to host",
        "failed to connect to",
        "connection reset",
    ]) {
        "Could not reach the server. Check the URL and your connection."
    } else if says(&["permission denied"]) {
        "SOCode is not allowed to write to that folder."
    } else {
        ""
    };
    // Progress meters end in `\r`; the failure is Git's first `fatal:` line.
    let lines = || {
        output
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|line| !line.is_empty())
    };
    let detail = lines()
        .find(|line| line.starts_with("fatal:"))
        .or_else(|| lines().next_back())
        .unwrap_or("Git could not clone the repository.");
    if summary.is_empty() {
        detail.to_owned()
    } else {
        format!("{summary}\n{detail}")
    }
}

/// Git as found on `search_path`, which is also its PATH: credential helpers
/// and `ssh` are often only on the login shell's.
fn command(search_path: String) -> Result<Command, String> {
    if super::shell::which_in_path(&search_path, "git").is_none() {
        return Err(NO_GIT.into());
    }
    let mut command = super::git_cmd_on(search_path);
    // English messages whatever the user's locale: `explain` reads them.
    command.env("LC_ALL", "C").stdin(Stdio::null());
    Ok(command)
}

/// Run `command` to fill `dest`, a folder made here. Nothing was there before,
/// so removing it after a failure or a cancel deletes none of the user's files.
fn into_new_folder(
    command: Command,
    dest: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(CloneProgress),
) -> Result<(), String> {
    // Fails when anything is there, so the folder is ours from its first moment.
    std::fs::create_dir(dest)
        .map_err(|error| format!("Could not create {}: {error}", dest.display()))?;
    let cancelled = || cancel.load(Ordering::Relaxed);
    let ran = crate::worktree::live(
        command,
        &mut || cancelled().then(|| CLONE_CANCELLED.to_owned()),
        &mut |line| {
            if let Some(progress) = progress(line) {
                on_progress(progress);
            }
        },
    );
    let result = match ran {
        // A cancel that lands as Git ends still wins: nobody waits for this clone.
        _ if cancelled() => Err(CLONE_CANCELLED.to_owned()),
        Ok(_) => Ok(()),
        Err(error) => Err(explain(&error)),
    };
    if result.is_err() {
        // A process of the stopped Git may still be writing for a moment.
        for _ in 0..5 {
            if std::fs::remove_dir_all(dest).is_ok() || !dest.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    result
}

/// Clone `url` into the new folder `name` of `parent` and return that folder.
/// Blocks until Git ends: call it on a background executor. Setting `cancel`
/// stops Git and removes the folder; the error is then [`CLONE_CANCELLED`].
pub fn clone_repository(
    url: &str,
    parent: &Path,
    name: &str,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(CloneProgress),
) -> Result<PathBuf, String> {
    let url = url.trim();
    clone_url_check(url)?;
    let dest = clone_destination(parent, name)?;
    // Git would find the folder made below at a `file://` address of it and
    // clone that empty folder with success.
    let local = url
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file://"))
        .map(|_| Path::new(&url[7..]));
    if local == Some(dest.as_path()) {
        return Err(explain("fatal: repository not found"));
    }
    let mut command = command(super::shell::gui_search_path())?;
    // The credential helper may be `gh`, which picks its account from the
    // environment a shell in that folder would set.
    super::shell::apply_gh_env(&mut command, parent);
    // Arguments, never a shell line: the URL cannot run anything, and `--`
    // keeps it from being read as an option.
    command
        .current_dir(parent)
        .args(["clone", "--progress", "--"])
        .arg(url)
        .arg(&dest);
    into_new_folder(command, &dest, cancel, on_progress)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::fixture;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn file_url(path: &Path) -> String {
        format!("file://{}", path.display())
    }

    fn clone_into(url: &str, parent: &Path, name: &str) -> Result<PathBuf, String> {
        clone_repository(url, parent, name, &AtomicBool::new(false), &mut |_| {})
    }

    #[test]
    fn folder_names_are_the_last_url_segment_without_dot_git() {
        for (url, name) in [
            ("https://github.com/owner/repo.git", "repo"),
            ("https://github.com/owner/repo", "repo"),
            ("https://github.com/owner/repo/", "repo"),
            ("https://github.com/owner/repo.git/", "repo"),
            ("  https://github.com/owner/repo.git  ", "repo"),
            ("git@github.com:owner/repo.git", "repo"),
            ("git@example.com:repo.git", "repo"),
            ("ssh://git@example.com:2222/group/sub/repo.git", "repo"),
            ("https://dev.azure.com/org/project/_git/my.repo", "my.repo"),
        ] {
            assert_eq!(clone_folder_name(url).as_deref(), Some(name), "{url}");
        }
        for url in ["", "   ", "https://", "git@example.com:", "https://x/.."] {
            assert_eq!(clone_folder_name(url), None, "{url:?}");
        }
    }

    #[test]
    fn https_and_ssh_addresses_are_accepted() {
        for url in [
            "https://github.com/owner/repo.git",
            "http://example.com/repo",
            "HTTPS://github.com/owner/repo",
            "ssh://git@example.com:2222/group/repo.git",
            "git://example.com/repo.git",
            "file:///srv/git/repo.git",
            "git@github.com:owner/repo.git",
            "git@example.com:/srv/git/repo.git",
            "example.com:repo",
            " https://github.com/owner/repo.git ",
        ] {
            assert_eq!(clone_url_check(url), Ok(()), "{url}");
        }
    }

    #[test]
    fn other_addresses_are_refused() {
        assert_eq!(clone_url_check("  "), Err("Enter a repository URL.".into()));
        for url in [
            "repo",
            "owner/repo",
            "/srv/git/repo",
            "https://github.com",
            "https://github.com/",
            "https:///repo",
            "ftp://example.com/repo.git",
            "ext::sh -c 'touch /tmp/x'",
            "ext::touch",
            "--upload-pack=touch /tmp/x",
            "-u@example.com:repo",
            "ssh://-oProxyCommand=x/repo",
            "git@-oProxyCommand=x:repo",
            "https://example.com/a b",
            "git@example.com:",
            ":repo",
        ] {
            assert_eq!(
                clone_url_check(url),
                Err("Enter an HTTPS or SSH repository URL.".into()),
                "{url}"
            );
        }
    }

    #[test]
    fn a_destination_is_one_new_folder_in_an_existing_parent() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path();
        assert_eq!(clone_destination(parent, " repo "), Ok(parent.join("repo")));
        for name in ["", "  ", ".", "..", "a/b", "../x", "repo/"] {
            assert_eq!(
                clone_destination(parent, name),
                Err("Enter a folder name without slashes.".into()),
                "{name:?}"
            );
        }
        std::fs::create_dir(parent.join("taken")).unwrap();
        std::fs::write(parent.join("file"), "").unwrap();
        for name in ["taken", "file"] {
            assert_eq!(
                clone_destination(parent, name),
                Err(format!("{name} already exists in {}.", parent.display())),
            );
        }
        let missing = parent.join("missing");
        assert_eq!(
            clone_destination(&missing, "repo"),
            Err(format!("{} is not a folder.", missing.display())),
        );
    }

    #[test]
    fn credentials_in_urls_are_hidden() {
        assert_eq!(
            redact("fatal: unable to access 'https://me:s3cret@example.com/a/b.git/': x"),
            "fatal: unable to access 'https://***@example.com/a/b.git/': x"
        );
        // An unescaped slash in the password still hides all of it.
        assert_eq!(
            redact("https://me:to/ken@example.com/repo and ssh://git@host/x"),
            "https://***@example.com/repo and ssh://***@host/x"
        );
        for plain in [
            "fatal: repository 'https://example.com/a/b.git/' not found",
            "git@github.com: Permission denied (publickey).",
            "",
        ] {
            assert_eq!(redact(plain), plain);
        }
    }

    #[test]
    fn progress_lines_give_a_step_and_a_percent() {
        let step = |step: &str, percent| {
            Some(CloneProgress {
                step: step.into(),
                percent,
            })
        };
        assert_eq!(
            progress("Receiving objects:  45% (9/20), 1.2 MiB | 600 KiB/s"),
            step("Receiving objects", 45)
        );
        assert_eq!(
            progress("remote: Counting objects: 100% (5/5), done."),
            step("Counting objects", 100)
        );
        assert_eq!(
            progress("Updating files: 100% (20/20), done."),
            step("Updating files", 100)
        );
        for line in [
            "Cloning into 'repo'...",
            "remote: Enumerating objects: 5, done.",
            "Resolving deltas: x% (1/2)",
            "Receiving objects: 300% (9/3)",
            ": 5%",
            "",
        ] {
            assert_eq!(progress(line), None, "{line:?}");
        }
    }

    #[test]
    fn git_failures_are_explained_with_gits_own_line() {
        let cases = [
            (
                "Cloning into 'x'...\nfatal: could not read Username for 'https://github.com': terminal prompts disabled",
                "Authentication failed.",
            ),
            (
                "fatal: Authentication failed for 'https://example.com/a.git/'",
                "Authentication failed.",
            ),
            (
                "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                "Authentication failed.",
            ),
            (
                "fatal: unable to access 'https://example.com/a.git/': The requested URL returned error: 403",
                "Authentication failed.",
            ),
            (
                "remote: Repository not found.\nfatal: repository 'https://github.com/a/b.git/' not found",
                "Repository not found,",
            ),
            (
                "ERROR: Repository not found.\nfatal: Could not read from remote repository.",
                "Repository not found,",
            ),
            (
                "fatal: '/srv/none' does not appear to be a git repository",
                "Repository not found,",
            ),
            (
                "fatal: unable to access 'https://nope.invalid/a.git/': Could not resolve host: nope.invalid",
                "Could not reach the server.",
            ),
            (
                "ssh: connect to host example.com port 22: Connection refused\nfatal: Could not read from remote repository.",
                "Could not reach the server.",
            ),
            (
                "Host key verification failed.\nfatal: Could not read from remote repository.",
                "The server's SSH host key is not trusted yet.",
            ),
            (
                "fatal: write error: No space left on device",
                "There is not enough disk space",
            ),
            (
                "error: unable to create file a.txt: Permission denied",
                "SOCode is not allowed to write",
            ),
        ];
        for (output, summary) in cases {
            let explained = explain(output);
            assert!(
                explained.starts_with(summary),
                "{output:?} -> {explained:?}"
            );
        }
        // Git's own line follows, without the URL's credentials.
        assert_eq!(
            explain("Cloning into 'x'...\nfatal: Authentication failed for 'https://me:pw@example.com/a.git/'"),
            "Authentication failed. Check the URL, and that your Git credential helper or SSH key can read this repository.\nfatal: Authentication failed for 'https://***@example.com/a.git/'"
        );
        // What is not recognized is Git's line alone.
        assert_eq!(
            explain("Cloning into 'x'...\nfatal: something https://me:pw@example.com new\n"),
            "fatal: something https://***@example.com new"
        );
        assert_eq!(explain("  "), "Git could not clone the repository.");
    }

    #[test]
    fn a_missing_git_is_reported() {
        let empty = tempfile::tempdir().unwrap();
        let error = command(empty.path().to_string_lossy().into_owned())
            .err()
            .expect("no git on an empty PATH");
        assert_eq!(error, "Git is not installed or not on your PATH.");
    }

    #[test]
    fn a_clone_checks_out_the_repository_and_reports_progress() {
        let (temp, origin, _) = fixture::repo();
        let mut seen = Vec::new();
        let dest = clone_repository(
            &file_url(&origin),
            temp.path(),
            "copy",
            &AtomicBool::new(false),
            &mut |progress| seen.push(progress),
        )
        .unwrap();
        assert_eq!(dest, temp.path().join("copy"));
        assert_eq!(
            std::fs::read_to_string(dest.join("README.md")).unwrap(),
            "hello\n"
        );
        assert!(dest.join(".git").is_dir());
        assert!(!seen.is_empty(), "Git's progress meters are reported");
        assert!(
            seen.iter().all(|p| !p.step.is_empty() && p.percent <= 100),
            "{seen:?}"
        );
    }

    #[test]
    fn an_existing_destination_is_refused_and_left_alone() {
        let (temp, origin, _) = fixture::repo();
        let taken = temp.path().join("taken");
        std::fs::create_dir(&taken).unwrap();
        std::fs::write(taken.join("notes.txt"), "mine").unwrap();
        let error = clone_into(&file_url(&origin), temp.path(), "taken").unwrap_err();
        assert_eq!(
            error,
            format!("taken already exists in {}.", temp.path().display())
        );
        assert_eq!(
            std::fs::read_to_string(taken.join("notes.txt")).unwrap(),
            "mine"
        );
        assert!(!taken.join(".git").exists());
    }

    #[test]
    fn an_invalid_url_starts_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let error = clone_into("ext::touch", temp.path(), "copy").unwrap_err();
        assert_eq!(error, "Enter an HTTPS or SSH repository URL.");
        assert!(!temp.path().join("copy").exists());
    }

    #[test]
    fn a_missing_local_repository_at_the_destination_is_not_cloned_from_itself() {
        // Git finds the folder a clone makes at a `file://` address of it, and
        // would clone that empty folder with success.
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        for url in [
            format!("file://{}", base.join("repo").display()),
            format!("FILE://{}/", base.join("repo").display()),
        ] {
            let error = clone_repository(&url, &base, "repo", &AtomicBool::new(false), &mut |_| {})
                .unwrap_err();
            assert!(error.starts_with("Repository not found"), "{error}");
            assert!(!base.join("repo").exists(), "{url}");
        }
    }

    #[test]
    fn a_failed_clone_leaves_no_folder_behind() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("no-such-repo");
        let error = clone_into(&file_url(&missing), temp.path(), "copy").unwrap_err();
        assert!(
            error.starts_with("Repository not found,"),
            "the failure is explained: {error}"
        );
        assert!(!temp.path().join("copy").exists());
    }

    #[test]
    fn a_clone_cancelled_before_it_ends_is_removed() {
        let (temp, origin, _) = fixture::repo();
        let error = clone_repository(
            &file_url(&origin),
            temp.path(),
            "copy",
            &AtomicBool::new(true),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(error, CLONE_CANCELLED);
        assert!(!temp.path().join("copy").exists());
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_stops_a_running_git_and_removes_its_folder() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("copy");
        let marker = dest.join("partial");
        // A Git that writes into the folder and then hangs, as a slow clone would.
        let mut hanging = command(std::env::var("PATH").unwrap()).unwrap();
        hanging.current_dir(temp.path()).args([
            "-c",
            &format!("alias.hang=!touch '{}'; sleep 30", marker.display()),
            "hang",
        ]);
        let cancel = Arc::new(AtomicBool::new(false));
        let stopper = {
            let (cancel, marker) = (cancel.clone(), marker.clone());
            std::thread::spawn(move || {
                let waited = Instant::now();
                while !marker.exists() && waited.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                cancel.store(true, Ordering::Relaxed);
            })
        };
        let started = Instant::now();
        let error = into_new_folder(hanging, &dest, &cancel, &mut |_| {}).unwrap_err();
        stopper.join().unwrap();
        assert_eq!(error, CLONE_CANCELLED);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "Git was stopped, not waited for: {:?}",
            started.elapsed()
        );
        assert!(!dest.exists(), "the half-made folder is removed");
    }
}
