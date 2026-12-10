//! Project-scoped GitHub authentication backed by the GitHub CLI (`gh`).
//!
//! SOCode never stores GitHub tokens or implements its own OAuth flow. The
//! GitHub CLI remains the credential store; SOCode stores only non-secret
//! account references (host, optional numeric GitHub user id, and login) per
//! project and passes tokens only to the child subprocess environment of the
//! operation that needs them.

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fmt,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

/// Default GitHub host.
pub const DEFAULT_GITHUB_HOST: &str = "github.com";

/// An authentication token held briefly in memory for a single subprocess.
/// Never serialized, never printed in debug/display output, and never persisted.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SecretToken(String);

impl SecretToken {
    pub(crate) fn new(raw: String) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(Self(trimmed.to_owned()))
        }
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Removes any accidental occurrence of `token` from text (errors, logs, UI).
pub(crate) fn sanitize_secret(text: &str, token: &SecretToken) -> String {
    let secret = token.expose();
    if secret.is_empty() || !text.contains(secret) {
        return text.to_owned();
    }
    text.replace(secret, "[REDACTED]")
}

/// Removes any token-like substring if `token` is present; otherwise returns `text`.
#[allow(dead_code)]
pub(crate) fn sanitize_optional_secret(text: &str, token: Option<&SecretToken>) -> String {
    match token {
        Some(token) => sanitize_secret(text, token),
        None => text.to_owned(),
    }
}

/// Authentication health of one GitHub CLI account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountState {
    SignedIn,
    ExpiredOrRevoked,
    Error,
}

impl AccountState {
    pub fn is_signed_in(self) -> bool {
        matches!(self, Self::SignedIn)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SignedIn => "Signed in",
            Self::ExpiredOrRevoked => "Expired or revoked",
            Self::Error => "Authentication error",
        }
    }
}

/// A GitHub account known to the GitHub CLI. Contains no secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubAccount {
    pub host: String,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<u64>,
    pub active: bool,
    pub state: AccountState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

impl GitHubAccount {
    /// Non-secret stable reference for persisting as a project's chosen account.
    pub fn reference(&self) -> ProjectGitHubAccount {
        ProjectGitHubAccount {
            host: self.host.clone(),
            user_id: self.user_id,
            login: self.login.clone(),
        }
    }
}

/// Non-secret reference to the GitHub account chosen for one project.
/// Stored in local workspace settings (never in `.socode/`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGitHubAccount {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<u64>,
    pub login: String,
}

impl ProjectGitHubAccount {
    /// Validates and normalizes the host (lowercased) and login (trimmed).
    pub fn normalized(self) -> Result<Self, String> {
        let host = validate_host(&self.host)?;
        let login = validate_login(&self.login)?;
        Ok(Self {
            host,
            user_id: self.user_id,
            login,
        })
    }

    /// Whether this project reference refers to `account`.
    /// Prefers `(host, user_id)` when both numeric user ids are known, falling
    /// back to case-insensitive `(host, login)`.
    pub fn matches_account(&self, account: &GitHubAccount) -> bool {
        if !self.host.eq_ignore_ascii_case(&account.host) {
            return false;
        }
        if let (Some(a), Some(b)) = (self.user_id, account.user_id) {
            return a == b;
        }
        self.login.eq_ignore_ascii_case(&account.login)
    }

    /// Human-readable label (`@login` on github.com, `@login (host)` on Enterprise).
    pub fn display_label(&self) -> String {
        if self.host.eq_ignore_ascii_case(DEFAULT_GITHUB_HOST) {
            format!("@{}", self.login)
        } else {
            format!("@{} ({})", self.login, self.host)
        }
    }
}

/// Result of querying the GitHub CLI for known accounts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountList {
    pub gh_installed: bool,
    pub accounts: Vec<GitHubAccount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Validates a GitHub hostname (`github.com` or an Enterprise host).
pub fn validate_host(host: &str) -> Result<String, String> {
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty()
        || host.starts_with('-')
        || host.contains('/')
        || host.contains('\\')
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("Invalid GitHub host: {host}"));
    }
    Ok(host)
}

/// Validates a GitHub username/login.
pub fn validate_login(login: &str) -> Result<String, String> {
    let login = login.trim();
    if login.is_empty()
        || login.starts_with('-')
        || login.contains('/')
        || login.contains('\\')
        || login.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("Invalid GitHub account login: {login}"));
    }
    Ok(login.to_owned())
}

/// Arguments to pass to `gh` in an interactive terminal to add or
/// reauthenticate a GitHub account.
pub fn login_args(host: Option<&str>) -> Result<Vec<String>, String> {
    let mut args = vec!["auth".to_owned(), "login".to_owned()];
    if let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) {
        let host = validate_host(host)?;
        args.push("--hostname".to_owned());
        args.push(host);
    }
    Ok(args)
}

/// How `gh` is launched for account management and token lookups.
/// Production uses the GUI search path; tests may point at a fake `gh` binary
/// and isolated `GH_CONFIG_DIR`.
#[derive(Clone, Debug, Default)]
pub(crate) struct GhEnv {
    pub binary: Option<PathBuf>,
    pub path_env: Option<String>,
    pub config_dir: Option<PathBuf>,
}

impl GhEnv {
    fn resolve_binary(&self) -> Option<PathBuf> {
        if let Some(binary) = &self.binary {
            return Some(binary.clone());
        }
        crate::scm::shell::resolve_gui_binary("gh")
    }

    fn command(&self, args: &[&str]) -> Result<Command, String> {
        let program = self
            .resolve_binary()
            .ok_or_else(|| "GitHub CLI (`gh`) is not installed.".to_string())?;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_PAGER", "cat")
            .env("GIT_PAGER", "cat");
        if let Some(path) = &self.path_env {
            cmd.env("PATH", path);
        } else {
            crate::scm::shell::apply_gui_env(&mut cmd);
        }
        // Clear token/host overrides so account listing and token lookup read
        // from gh's own account store instead of ambient env variables.
        for key in ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GH_HOST"] {
            cmd.env_remove(key);
        }
        if let Some(config_dir) = &self.config_dir {
            cmd.env("GH_CONFIG_DIR", config_dir);
        }
        crate::process::configure_child(&mut cmd);
        Ok(cmd)
    }

    fn output(&self, args: &[&str], extra_envs: &[(&str, &str)]) -> Result<Output, String> {
        let mut cmd = self.command(args)?;
        for (k, v) in extra_envs {
            cmd.env(k, v);
        }
        crate::process::output(&mut cmd).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "GitHub CLI (`gh`) is not installed.".to_string()
            } else {
                error.to_string()
            }
        })
    }
}

/// Lists every GitHub account known to the GitHub CLI across all hosts, along
/// with each account's status and (when reachable) numeric GitHub user id.
pub fn list_accounts() -> AccountList {
    list_accounts_in(&GhEnv::default(), true)
}

/// Lists accounts without issuing per-account API enrichment calls.
pub fn list_accounts_fast() -> AccountList {
    list_accounts_in(&GhEnv::default(), false)
}

pub(crate) fn list_accounts_in(env: &GhEnv, enrich_profile: bool) -> AccountList {
    if env.resolve_binary().is_none() {
        return AccountList {
            gh_installed: false,
            accounts: Vec::new(),
            error: Some("GitHub CLI (`gh`) is not installed.".into()),
        };
    }
    let output = match env.output(&["auth", "status", "--json", "hosts"], &[]) {
        Ok(output) => output,
        Err(error) => {
            return AccountList {
                gh_installed: true,
                accounts: Vec::new(),
                error: Some(error),
            };
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut accounts = match parse_auth_status_hosts(&stdout) {
        Ok(accounts) => accounts,
        Err(error) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let message = if !output.status.success() && !stderr.is_empty() {
                stderr
            } else {
                error
            };
            return AccountList {
                gh_installed: true,
                accounts: Vec::new(),
                error: Some(message),
            };
        }
    };
    if enrich_profile {
        enrich_accounts_in(env, &mut accounts);
    }
    sort_accounts(&mut accounts);
    AccountList {
        gh_installed: true,
        accounts,
        error: None,
    }
}

/// Disconnects a single GitHub account from the GitHub CLI without affecting
/// other accounts or switching the active account of another host.
pub fn logout_account(host: &str, login: &str) -> Result<(), String> {
    logout_account_in(&GhEnv::default(), host, login)
}

pub(crate) fn logout_account_in(env: &GhEnv, host: &str, login: &str) -> Result<(), String> {
    let host = validate_host(host)?;
    let login = validate_login(login)?;
    let output = env.output(
        &["auth", "logout", "--hostname", &host, "--user", &login],
        &[],
    )?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !stderr.is_empty() {
        Err(stderr)
    } else if !stdout.is_empty() {
        Err(stdout)
    } else {
        Err(format!("Could not disconnect @{login} ({host})."))
    }
}

/// Reads the token for one `(host, login)` pair from the GitHub CLI without
/// switching the globally active account.
pub(crate) fn read_account_token_in(
    env: &GhEnv,
    host: &str,
    login: &str,
) -> Result<SecretToken, String> {
    let host = validate_host(host)?;
    let login = validate_login(login)?;
    let output = env.output(
        &["auth", "token", "--hostname", &host, "--user", &login],
        &[],
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let detail = if stderr.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        } else {
            stderr
        };
        return Err(detail);
    }
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    SecretToken::new(stdout)
        .ok_or_else(|| format!("GitHub CLI returned an empty token for @{login} ({host})."))
}

/// Env var name `gh` reads for tokens on `host`.
pub(crate) fn token_env_var_for_host(host: &str) -> &'static str {
    if host.eq_ignore_ascii_case(DEFAULT_GITHUB_HOST) {
        "GH_TOKEN"
    } else {
        "GH_ENTERPRISE_TOKEN"
    }
}

/// Fetches numeric `user_id` and `avatar_url` for signed-in accounts using
/// each account's own token in an isolated child subprocess.
fn enrich_accounts_in(env: &GhEnv, accounts: &mut [GitHubAccount]) {
    let targets: Vec<(usize, String, String)> = accounts
        .iter()
        .enumerate()
        .filter(|(_, account)| account.state.is_signed_in() && account.user_id.is_none())
        .map(|(ix, account)| (ix, account.host.clone(), account.login.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    let profiles: Vec<(usize, Option<UserProfile>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .into_iter()
            .map(|(ix, host, login)| {
                scope.spawn(move || (ix, fetch_user_profile_in(env, &host, &login)))
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect()
    });
    for (ix, profile) in profiles {
        if let Some(profile) = profile {
            if let Some(account) = accounts.get_mut(ix) {
                account.user_id = Some(profile.id);
                if !profile.avatar_url.is_empty() {
                    account.avatar_url = Some(profile.avatar_url);
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct UserProfile {
    id: u64,
    #[serde(default)]
    avatar_url: String,
}

fn fetch_user_profile_in(env: &GhEnv, host: &str, login: &str) -> Option<UserProfile> {
    let token = read_account_token_in(env, host, login).ok()?;
    let token_var = token_env_var_for_host(host);
    let output = env
        .output(
            &["api", "--hostname", host, "user"],
            &[(token_var, token.expose())],
        )
        .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice::<UserProfile>(&output.stdout).ok()
}

#[derive(Deserialize)]
struct GhAuthStatusJson {
    #[serde(default)]
    hosts: HashMap<String, Vec<GhAuthHostEntry>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhAuthHostEntry {
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    host: String,
    #[serde(default)]
    login: String,
    #[serde(default)]
    token_source: Option<String>,
    #[serde(default)]
    git_protocol: Option<String>,
    #[serde(default)]
    scopes: Option<String>,
}

/// Parses `gh auth status --json hosts` output into structured accounts.
/// Never reads or retains any token fields even if present.
pub(crate) fn parse_auth_status_hosts(json: &str) -> Result<Vec<GitHubAccount>, String> {
    let trimmed = json.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let parsed: GhAuthStatusJson = serde_json::from_str(trimmed)
        .map_err(|error| format!("Could not read GitHub CLI accounts: {error}"))?;
    let mut accounts = Vec::new();
    for (host_key, entries) in parsed.hosts {
        for entry in entries {
            let raw_host = if entry.host.trim().is_empty() {
                host_key.as_str()
            } else {
                entry.host.as_str()
            };
            let Ok(host) = validate_host(raw_host) else {
                continue;
            };
            let Ok(login) = validate_login(&entry.login) else {
                continue;
            };
            let error = entry
                .error
                .map(|e| e.trim().to_owned())
                .filter(|e| !e.is_empty());
            let state = classify_account_state(&entry.state, error.as_deref());
            let scopes = entry
                .scopes
                .as_deref()
                .map(parse_scopes)
                .unwrap_or_default();
            accounts.push(GitHubAccount {
                host,
                login,
                user_id: None,
                active: entry.active,
                state,
                error,
                token_source: entry
                    .token_source
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
                git_protocol: entry
                    .git_protocol
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                scopes,
                avatar_url: None,
            });
        }
    }
    sort_accounts(&mut accounts);
    Ok(accounts)
}

fn parse_scopes(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|part| part.trim().trim_matches('\'').trim_matches('"').trim())
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn classify_account_state(state: &str, error: Option<&str>) -> AccountState {
    if state.eq_ignore_ascii_case("success") {
        return AccountState::SignedIn;
    }
    if let Some(error) = error {
        let lower = error.to_ascii_lowercase();
        if lower.contains("expired")
            || lower.contains("revoked")
            || lower.contains("invalid")
            || lower.contains("401")
            || lower.contains("bad credentials")
            || lower.contains("unauthorized")
            || lower.contains("failed to log in")
            || lower.contains("re-authenticate")
            || lower.contains("reauthenticate")
            || lower.contains("token")
        {
            return AccountState::ExpiredOrRevoked;
        }
    }
    AccountState::Error
}

fn sort_accounts(accounts: &mut [GitHubAccount]) {
    accounts.sort_by(|a, b| {
        let a_default = !a.host.eq_ignore_ascii_case(DEFAULT_GITHUB_HOST);
        let b_default = !b.host.eq_ignore_ascii_case(DEFAULT_GITHUB_HOST);
        a_default
            .cmp(&b_default)
            .then_with(|| a.host.cmp(&b.host))
            .then_with(|| b.active.cmp(&a.active))
            .then_with(|| {
                a.login
                    .to_ascii_lowercase()
                    .cmp(&b.login.to_ascii_lowercase())
            })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::{fs, path::Path};

    #[cfg(unix)]
    fn write_fake_gh(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("gh");
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[test]
    fn parses_multiple_hosts_and_account_states() {
        let json = r#"{
            "hosts": {
                "ghe.example.com": [
                    {
                        "state": "success",
                        "active": true,
                        "host": "ghe.example.com",
                        "login": "work-user",
                        "tokenSource": "keyring",
                        "gitProtocol": "https",
                        "scopes": "'repo', 'read:org'"
                    }
                ],
                "github.com": [
                    {
                        "state": "error",
                        "error": "The token in keyring is invalid (HTTP 401: Bad credentials)",
                        "active": false,
                        "host": "github.com",
                        "login": "expired-user",
                        "tokenSource": "keyring",
                        "gitProtocol": "ssh"
                    },
                    {
                        "state": "success",
                        "active": true,
                        "host": "github.com",
                        "login": "personal-user",
                        "tokenSource": "keyring",
                        "gitProtocol": "https",
                        "scopes": "repo, workflow"
                    }
                ]
            }
        }"#;

        let accounts = parse_auth_status_hosts(json).unwrap();
        assert_eq!(accounts.len(), 3);

        // github.com accounts sort first, active first.
        assert_eq!(accounts[0].host, "github.com");
        assert_eq!(accounts[0].login, "personal-user");
        assert!(accounts[0].active);
        assert_eq!(accounts[0].state, AccountState::SignedIn);
        assert_eq!(accounts[0].scopes, vec!["repo", "workflow"]);

        assert_eq!(accounts[1].host, "github.com");
        assert_eq!(accounts[1].login, "expired-user");
        assert!(!accounts[1].active);
        assert_eq!(accounts[1].state, AccountState::ExpiredOrRevoked);
        assert!(accounts[1].error.as_deref().unwrap().contains("401"));

        assert_eq!(accounts[2].host, "ghe.example.com");
        assert_eq!(accounts[2].login, "work-user");
        assert!(accounts[2].active);
        assert_eq!(accounts[2].state, AccountState::SignedIn);
        assert_eq!(accounts[2].scopes, vec!["repo", "read:org"]);
    }

    #[test]
    fn secret_token_redacts_debug_display_and_errors() {
        let token = SecretToken::new("gho_super_secret_test_token_12345\n".into()).unwrap();
        assert_eq!(format!("{token:?}"), "[REDACTED]");
        assert_eq!(format!("{token}"), "[REDACTED]");
        let raw = "remote: failed with gho_super_secret_test_token_12345 in output";
        let sanitized = sanitize_secret(raw, &token);
        assert!(!sanitized.contains("gho_super_secret_test_token_12345"));
        assert!(sanitized.contains("[REDACTED]"));
    }

    #[test]
    fn project_reference_matches_by_user_id_before_login() {
        let saved = ProjectGitHubAccount {
            host: "github.com".into(),
            user_id: Some(42),
            login: "old-handle".into(),
        };
        let renamed = GitHubAccount {
            host: "github.com".into(),
            login: "new-handle".into(),
            user_id: Some(42),
            active: true,
            state: AccountState::SignedIn,
            error: None,
            token_source: None,
            git_protocol: None,
            scopes: Vec::new(),
            avatar_url: None,
        };
        let other = GitHubAccount {
            user_id: Some(99),
            login: "old-handle".into(),
            ..renamed.clone()
        };
        assert!(saved.matches_account(&renamed));
        assert!(!saved.matches_account(&other));
    }

    #[test]
    fn login_args_validates_host() {
        assert_eq!(login_args(None).unwrap(), vec!["auth", "login"]);
        assert_eq!(
            login_args(Some("GHE.Example.COM")).unwrap(),
            vec!["auth", "login", "--hostname", "ghe.example.com"]
        );
        assert!(login_args(Some("--bad")).is_err());
        assert!(login_args(Some("host/path")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn fake_gh_lists_enriches_and_logs_out_one_account_without_switching() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let log_file = dir.path().join("calls.log");
        fs::write(state_dir.join("alice.present"), "1").unwrap();
        fs::write(state_dir.join("bob.present"), "1").unwrap();

        let script = format!(
            r#"
STATE="{state}"
LOG="{log}"
echo "$*" >> "$LOG"
if [ "$1" = "auth" ] && [ "$2" = "switch" ]; then
  echo "switch must never be called" >&2
  exit 99
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  printf '{{"hosts":{{"github.com":['
  FIRST=1
  if [ -f "$STATE/alice.present" ]; then
    printf '{{"state":"success","active":true,"host":"github.com","login":"alice","tokenSource":"keyring","gitProtocol":"https"}}'
    FIRST=0
  fi
  if [ -f "$STATE/bob.present" ]; then
    if [ "$FIRST" = "0" ]; then printf ','; fi
    printf '{{"state":"success","active":false,"host":"github.com","login":"bob","tokenSource":"keyring","gitProtocol":"https"}}'
  fi
  printf ']}}}}\n'
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  if [ "$6" = "alice" ] && [ -f "$STATE/alice.present" ]; then
    echo "gho_fake_alice_token"
    exit 0
  fi
  if [ "$6" = "bob" ] && [ -f "$STATE/bob.present" ]; then
    echo "gho_fake_bob_token"
    exit 0
  fi
  echo "account not found" >&2
  exit 1
fi
if [ "$1" = "api" ] && [ "$4" = "user" ]; then
  if [ "${{GH_TOKEN:-}}" = "gho_fake_alice_token" ]; then
    echo '{{"id":101,"login":"alice","avatar_url":"https://example.invalid/alice.png"}}'
    exit 0
  fi
  if [ "${{GH_TOKEN:-}}" = "gho_fake_bob_token" ]; then
    echo '{{"id":202,"login":"bob","avatar_url":"https://example.invalid/bob.png"}}'
    exit 0
  fi
  exit 1
fi
if [ "$1" = "auth" ] && [ "$2" = "logout" ]; then
  if [ "$6" = "bob" ]; then
    rm -f "$STATE/bob.present"
    exit 0
  fi
  exit 1
fi
exit 1
"#,
            state = state_dir.display(),
            log = log_file.display()
        );
        let gh = write_fake_gh(dir.path(), &script);
        let path_env = format!("{}:/bin:/usr/bin", dir.path().display());
        let env = GhEnv {
            binary: Some(gh),
            path_env: Some(path_env),
            config_dir: Some(state_dir.clone()),
        };

        let listed = list_accounts_in(&env, true);
        assert!(listed.gh_installed);
        assert!(listed.error.is_none());
        assert_eq!(listed.accounts.len(), 2);
        assert_eq!(listed.accounts[0].login, "alice");
        assert_eq!(listed.accounts[0].user_id, Some(101));
        assert_eq!(
            listed.accounts[0].avatar_url.as_deref(),
            Some("https://example.invalid/alice.png")
        );
        assert_eq!(listed.accounts[1].login, "bob");
        assert_eq!(listed.accounts[1].user_id, Some(202));

        // Serialized accounts and project references must never contain tokens.
        let serialized = serde_json::to_string(&listed).unwrap();
        assert!(!serialized.contains("gho_fake_alice_token"));
        assert!(!serialized.contains("gho_fake_bob_token"));

        // Disconnecting bob leaves alice untouched.
        logout_account_in(&env, "github.com", "bob").unwrap();
        let after = list_accounts_in(&env, false);
        assert_eq!(after.accounts.len(), 1);
        assert_eq!(after.accounts[0].login, "alice");

        // Never invoked gh auth switch.
        let calls = fs::read_to_string(&log_file).unwrap();
        assert!(!calls.contains("auth switch"));
    }
}
