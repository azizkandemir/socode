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
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{OnceLock, RwLock},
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
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

/// How an account's default commit email was obtained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitEmailSource {
    /// Public email returned by `gh api user`.
    PublicProfile,
    /// Derived `<id>+<login>@users.noreply.github.com`.
    GitHubNoreply,
    /// Derived `<id>+<login>@users.noreply.<host>` for a GitHub Enterprise host.
    EnterpriseNoreply,
    /// Neither a public email nor a numeric user id was available.
    Unavailable,
}

/// Default commit author identity resolved from a `GitHubAccount`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedAccountIdentity {
    pub name: String,
    pub email: Option<String>,
    pub email_source: CommitEmailSource,
}

impl GitHubAccount {
    /// Non-secret stable reference for persisting as a project's chosen account.
    pub fn reference(&self) -> ProjectGitHubAccount {
        ProjectGitHubAccount {
            host: self.host.clone(),
            user_id: self.user_id,
            login: self.login.clone(),
            commit_identity: None,
        }
    }

    /// Resolves the default Git commit author name and email for this account:
    /// profile `name` falling back to `login`, and public profile `email`
    /// falling back to the account's noreply address when `user_id` is known.
    pub fn resolved_commit_identity(&self) -> ResolvedAccountIdentity {
        let name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.login)
            .to_owned();
        if let Some(email) = self
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return ResolvedAccountIdentity {
                name,
                email: Some(email.to_owned()),
                email_source: CommitEmailSource::PublicProfile,
            };
        }
        if let Some(id) = self.user_id {
            let host = self.host.trim().to_ascii_lowercase();
            if host.is_empty() || host == DEFAULT_GITHUB_HOST {
                return ResolvedAccountIdentity {
                    name,
                    email: Some(format!(
                        "{id}+{}@users.noreply.{DEFAULT_GITHUB_HOST}",
                        self.login
                    )),
                    email_source: CommitEmailSource::GitHubNoreply,
                };
            }
            return ResolvedAccountIdentity {
                name,
                email: Some(format!("{id}+{}@users.noreply.{host}", self.login)),
                email_source: CommitEmailSource::EnterpriseNoreply,
            };
        }
        ResolvedAccountIdentity {
            name,
            email: None,
            email_source: CommitEmailSource::Unavailable,
        }
    }
}

/// Repository-local Git commit author identity (`user.name` and `user.email`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitIdentity {
    pub name: String,
    pub email: String,
}

impl CommitIdentity {
    /// Validates and trims `name` and `email`.
    pub fn normalized(self) -> Result<Self, String> {
        let name = validate_identity_field("Commit name", &self.name)?;
        let email = validate_identity_field("Commit email", &self.email)?;
        Ok(Self { name, email })
    }
}

fn validate_identity_field(label: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} cannot be empty."));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!("{label} contains invalid control characters."));
    }
    Ok(trimmed.to_owned())
}

/// Repository-local `user.name` and `user.email` as currently configured in Git.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalCommitIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl LocalCommitIdentity {
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.email.is_none()
    }

    pub fn matches(&self, expected: &CommitIdentity) -> bool {
        self.name.as_deref() == Some(expected.name.as_str())
            && self.email.as_deref() == Some(expected.email.as_str())
    }

    pub fn display_summary(&self) -> String {
        match (self.name.as_deref(), self.email.as_deref()) {
            (Some(name), Some(email)) => format!("{name} <{email}>"),
            (Some(name), None) => format!("{name} (email not set locally)"),
            (None, Some(email)) => format!("<{email}> (name not set locally)"),
            (None, None) => "Not set locally".to_owned(),
        }
    }

    pub fn display_inherited_summary(&self) -> String {
        match (self.name.as_deref(), self.email.as_deref()) {
            (Some(name), Some(email)) => format!("{name} <{email}>"),
            (Some(name), None) => format!("{name} (email not set)"),
            (None, Some(email)) => format!("<{email}> (name not set)"),
            (None, None) => "Not set".to_owned(),
        }
    }
}

/// Where a repository's effective Git commit identity comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommitIdentitySource {
    /// Set directly in the repository's `.git/config` (`git config --local`).
    Local,
    /// Resolved from Git configuration outside the repository (global, system, `includeIf`).
    Inherited,
}

/// The Git commit identity currently in effect for a repository's main
/// checkout, along with whether it comes from repository-local configuration
/// or from Git configuration outside the repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveCommitIdentity {
    pub identity: LocalCommitIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<CommitIdentitySource>,
}

impl EffectiveCommitIdentity {
    pub fn is_empty(&self) -> bool {
        self.identity.is_empty()
    }

    pub fn is_local(&self) -> bool {
        self.source == Some(CommitIdentitySource::Local)
    }

    pub fn is_inherited(&self) -> bool {
        self.source == Some(CommitIdentitySource::Inherited)
    }

    pub fn local_identity(&self) -> LocalCommitIdentity {
        if self.is_local() {
            self.identity.clone()
        } else {
            LocalCommitIdentity::default()
        }
    }

    pub fn matches(&self, expected: &CommitIdentity) -> bool {
        self.identity.matches(expected)
    }

    pub fn display_summary(&self) -> String {
        match self.source {
            Some(CommitIdentitySource::Local) => self.identity.display_summary(),
            Some(CommitIdentitySource::Inherited) => self.identity.display_inherited_summary(),
            None => "Not set".to_owned(),
        }
    }
}

/// How Git configuration reads resolve global and system config files.
/// Production uses Git's normal lookup; tests pass an isolated
/// `GIT_CONFIG_GLOBAL` file and `GIT_CONFIG_NOSYSTEM=1` so they never depend
/// on the developer's real Git configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitConfigEnv {
    pub global_config: Option<PathBuf>,
    pub no_system: bool,
}

impl GitConfigEnv {
    /// Isolated environment with system config disabled and an empty global
    /// config (`/dev/null` on Unix, `NUL` on Windows).
    pub fn isolated_empty() -> Self {
        Self {
            global_config: Some(PathBuf::from(if cfg!(windows) {
                "NUL"
            } else {
                "/dev/null"
            })),
            no_system: true,
        }
    }

    /// Isolated environment using only `global_config` as `GIT_CONFIG_GLOBAL`
    /// with system config disabled.
    pub fn isolated_global(global_config: PathBuf) -> Self {
        Self {
            global_config: Some(global_config),
            no_system: true,
        }
    }

    fn apply(&self, cmd: &mut Command) {
        if self.no_system {
            cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        }
        if let Some(global) = &self.global_config {
            cmd.env("GIT_CONFIG_GLOBAL", global);
        }
    }
}

/// How [`apply_project_commit_identity`] handles a repository that already has
/// a different commit identity in effect (repository-local or inherited from
/// Git configuration outside the repository) not written by the previous
/// account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExistingIdentityPolicy {
    /// Leave an existing, hand-edited, or inherited identity untouched.
    KeepExisting,
    /// Write the account's repository-local identity after explicit user confirmation.
    ReplaceExisting,
}

/// Result of applying or clearing a project's repository-local commit identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitIdentityOutcome {
    /// Wrote repository-local `user.name` and `user.email`.
    Written(CommitIdentity),
    /// Removed repository-local `user.name` and `user.email` written by the previous account.
    Removed(CommitIdentity),
    /// Left an existing repository-local identity untouched.
    KeptExisting(LocalCommitIdentity),
    /// Left a hand-edited repository-local identity untouched.
    KeptHandEdited(LocalCommitIdentity),
    /// Left an effective Git identity from outside the repository untouched
    /// (wrote nothing to repository-local config).
    KeptInherited(LocalCommitIdentity),
    /// No local identity needed to be written or removed.
    Unchanged,
}

/// Non-secret reference to the GitHub account chosen for one project, along
/// with the repository-local commit identity written for it (if any).
/// Stored in local workspace settings (never in `.socode/`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGitHubAccount {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<u64>,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_identity: Option<CommitIdentity>,
}

impl ProjectGitHubAccount {
    /// Validates and normalizes the host (lowercased), login (trimmed), and
    /// optional remembered commit identity.
    pub fn normalized(self) -> Result<Self, String> {
        let host = validate_host(&self.host)?;
        let login = validate_login(&self.login)?;
        let commit_identity = match self.commit_identity {
            Some(identity) => Some(identity.normalized()?),
            None => None,
        };
        Ok(Self {
            host,
            user_id: self.user_id,
            login,
            commit_identity,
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

/// Fetches numeric `user_id`, profile `name`, public `email` and `avatar_url`
/// for signed-in accounts using each account's own token in an isolated child
/// subprocess.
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
                account.name = profile
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                account.email = profile
                    .email
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some(url) = profile
                    .avatar_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    account.avatar_url = Some(url.to_owned());
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct UserProfile {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    avatar_url: Option<String>,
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
                name: None,
                email: None,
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

// ---------------------------------------------------------------------------
// Repository / worktree mapping and project account store

/// Maps any path inside a project, subdirectory, linked worktree, or external
/// worktree to a stable canonical project root key.
///
/// Linked worktrees (including ones outside the main repository directory)
/// resolve to the main repository checkout via `.git` -> `gitdir` ->
/// `commondir`, so worktrees automatically inherit their project's chosen
/// GitHub account with zero duplication and no per-worktree settings.
pub fn canonical_project_root(dir: &Path) -> PathBuf {
    let expanded = crate::scm::expand_home(dir);
    let mut current = if expanded.is_file() {
        expanded.parent().unwrap_or(&expanded).to_path_buf()
    } else {
        expanded.clone()
    };
    loop {
        let dot_git = current.join(".git");
        if dot_git.is_dir() {
            return canonicalize_or_keep(&current);
        }
        if dot_git.is_file() {
            if let Some(main_root) = main_root_from_git_file(&current, &dot_git) {
                return main_root;
            }
            return canonicalize_or_keep(&current);
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    canonicalize_or_keep(&expanded)
}

fn canonicalize_or_keep(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn main_root_from_git_file(worktree_root: &Path, dot_git_file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dot_git_file).ok()?;
    let raw_gitdir = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?
        .trim();
    if raw_gitdir.is_empty() {
        return None;
    }
    let gitdir_path = Path::new(raw_gitdir);
    let gitdir = if gitdir_path.is_absolute() {
        gitdir_path.to_path_buf()
    } else {
        worktree_root.join(gitdir_path)
    };
    let gitdir = canonicalize_or_keep(&gitdir);
    let commondir_file = gitdir.join("commondir");
    let common_dir = if commondir_file.is_file() {
        let raw_common = std::fs::read_to_string(&commondir_file).ok()?;
        let raw_common = raw_common.trim();
        if raw_common.is_empty() {
            gitdir.clone()
        } else {
            let common_path = Path::new(raw_common);
            let joined = if common_path.is_absolute() {
                common_path.to_path_buf()
            } else {
                gitdir.join(common_path)
            };
            canonicalize_or_keep(&joined)
        }
    } else {
        gitdir.clone()
    };
    if common_dir.file_name().and_then(|n| n.to_str()) == Some(".git") {
        if let Some(parent) = common_dir.parent() {
            return Some(canonicalize_or_keep(parent));
        }
    }
    None
}

/// Thread-safe registry mapping canonical project roots to their explicit
/// non-secret GitHub account selections.
#[derive(Default)]
pub struct ProjectAccountStore {
    accounts: RwLock<HashMap<PathBuf, ProjectGitHubAccount>>,
}

impl ProjectAccountStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the entire project-to-account map (called on workspace load
    /// and whenever project settings change).
    pub fn replace_all(&self, entries: impl IntoIterator<Item = (PathBuf, ProjectGitHubAccount)>) {
        let mut next = HashMap::new();
        for (dir, account) in entries {
            if let Ok(normalized) = account.normalized() {
                next.insert(canonical_project_root(&dir), normalized);
            }
        }
        let mut guard = self.accounts.write().unwrap_or_else(|e| e.into_inner());
        *guard = next;
    }

    /// Sets or clears (`None`) the explicit GitHub account for `project_dir`.
    pub fn set(
        &self,
        project_dir: &Path,
        account: Option<ProjectGitHubAccount>,
    ) -> Result<(), String> {
        let key = canonical_project_root(project_dir);
        let normalized = match account {
            Some(account) => Some(account.normalized()?),
            None => None,
        };
        let mut guard = self.accounts.write().unwrap_or_else(|e| e.into_inner());
        match normalized {
            Some(account) => {
                guard.insert(key, account);
            }
            None => {
                guard.remove(&key);
            }
        }
        Ok(())
    }

    /// Looks up the explicit GitHub account for `dir` (resolving linked and
    /// external worktrees back to their main project checkout).
    pub fn get(&self, dir: &Path) -> Option<ProjectGitHubAccount> {
        let key = canonical_project_root(dir);
        let guard = self.accounts.read().unwrap_or_else(|e| e.into_inner());
        if let Some(account) = guard.get(&key) {
            return Some(account.clone());
        }
        let direct = canonicalize_or_keep(&crate::scm::expand_home(dir));
        if direct != key {
            if let Some(account) = guard.get(&direct) {
                return Some(account.clone());
            }
        }
        None
    }
}

fn global_store() -> &'static ProjectAccountStore {
    static STORE: OnceLock<ProjectAccountStore> = OnceLock::new();
    STORE.get_or_init(ProjectAccountStore::new)
}

/// Replaces all project-scoped GitHub account selections in the process store.
pub fn sync_project_accounts(entries: impl IntoIterator<Item = (PathBuf, ProjectGitHubAccount)>) {
    global_store().replace_all(entries);
}

/// Sets or clears (`None`) the chosen GitHub account for `project_dir`.
pub fn set_project_account(
    project_dir: &Path,
    account: Option<ProjectGitHubAccount>,
) -> Result<(), String> {
    global_store().set(project_dir, account)
}

/// Returns the explicit GitHub account chosen for `dir` (or its repository's
/// main checkout when `dir` is a linked or external worktree).
pub fn project_account_for(dir: &Path) -> Option<ProjectGitHubAccount> {
    global_store().get(dir)
}

// ---------------------------------------------------------------------------
// Account-aware authentication resolution

/// Credentials applied to a single child subprocess, held only for its
/// duration so errors can be sanitized and enriched if authentication fails.
#[derive(Clone, Debug)]
pub(crate) struct AppliedAuth {
    pub account: ProjectGitHubAccount,
    pub token: SecretToken,
}

/// Where a project's GitHub account is chosen, for messages that end with it.
const ACCOUNT_SETTING: &str = "the project menu → GitHub account…";

impl AppliedAuth {
    /// Strips any accidental token occurrence from `error` and, when GitHub
    /// refused the project's account, names that account and where to change it.
    pub(crate) fn sanitize_error(&self, error: String) -> String {
        let clean = sanitize_secret(&error, &self.token);
        let account = self.account.display_label();
        if looks_like_permission_denial(&clean) {
            format!(
                "{clean}\n\nThis project uses GitHub account {account}, which GitHub refused \
                 for this repository. Choose another account from {ACCOUNT_SETTING}"
            )
        } else if looks_like_auth_failure(&clean) {
            format!(
                "{clean}\n\nAuthentication failed for GitHub account {account} on {host}. \
                 Reauthenticate with `gh auth login --hostname {host}` or choose another account \
                 from {ACCOUNT_SETTING}",
                host = self.account.host,
            )
        } else {
            clean
        }
    }
}

pub(crate) fn sanitize_optional_error(applied: Option<&AppliedAuth>, error: String) -> String {
    match applied {
        Some(applied) => applied.sanitize_error(error),
        None => error,
    }
}

/// The account signed in but may not do this here: Git's "Permission to
/// owner/repo.git denied to login." and the HTTP 403 that carries it (a rate
/// limit is a 403 too, and not about the account).
fn looks_like_permission_denial(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    !lower.contains("rate limit")
        && ((lower.contains("permission to") && lower.contains("denied to"))
            || lower.contains("returned error: 403")
            || lower.contains("http 403"))
}

fn looks_like_auth_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("401")
        || lower.contains("bad credentials")
        || lower.contains("authentication failed")
        || lower.contains("unauthorized")
        || lower.contains("token expired")
        || lower.contains("revoked")
        || lower.contains("not logged into")
        || lower.contains("invalid username or token")
        || lower.contains("could not read username")
        || lower.contains("terminal prompts disabled")
        || lower.contains("saml enforcement")
}

/// Resolution result for an operation in a project directory.
#[derive(Clone, Debug)]
pub(crate) enum ResolvedAuth {
    /// No explicit project account is configured: keep existing default behavior.
    Default,
    /// An explicit project account was resolved to a short-lived token.
    Selected(AppliedAuth),
}

/// Resolves authentication for `dir` and optional `target_host`.
/// Never falls back to another account when an explicit project choice cannot
/// authenticate.
pub(crate) fn resolve_auth_in(
    store: &ProjectAccountStore,
    env: &GhEnv,
    dir: &Path,
    target_host: Option<&str>,
) -> Result<ResolvedAuth, String> {
    let Some(account) = store.get(dir) else {
        return Ok(ResolvedAuth::Default);
    };
    if let Some(host) = target_host {
        let host = validate_host(host)?;
        if !host.eq_ignore_ascii_case(&account.host) {
            return Err(format!(
                "This project uses GitHub account {} for {}, which cannot authenticate to {host}. \
                 Choose an account for {host} or reset to default from {ACCOUNT_SETTING}",
                account.display_label(),
                account.host,
            ));
        }
    }
    if env.resolve_binary().is_none() {
        return Err(format!(
            "GitHub CLI (`gh`) is not installed, so this project's GitHub account {} cannot be used. \
             Install GitHub CLI or reset to default from {ACCOUNT_SETTING}",
            account.display_label()
        ));
    }
    match read_account_token_in(env, &account.host, &account.login) {
        Ok(token) => Ok(ResolvedAuth::Selected(AppliedAuth { account, token })),
        Err(first_error) => {
            // If a numeric user_id was persisted and the user renamed their
            // GitHub login, check whether the same user_id exists under a new
            // login on the same host before reporting a missing account.
            if let Some(uid) = account.user_id {
                let listed = list_accounts_in(env, true);
                if let Some(renamed) = listed.accounts.into_iter().find(|candidate| {
                    candidate.host.eq_ignore_ascii_case(&account.host)
                        && candidate.user_id == Some(uid)
                        && !candidate.login.eq_ignore_ascii_case(&account.login)
                }) {
                    if let Ok(token) = read_account_token_in(env, &renamed.host, &renamed.login) {
                        let updated = ProjectGitHubAccount {
                            host: renamed.host,
                            user_id: Some(uid),
                            login: renamed.login,
                            commit_identity: account.commit_identity,
                        };
                        return Ok(ResolvedAuth::Selected(AppliedAuth {
                            account: updated,
                            token,
                        }));
                    }
                }
            }
            let detail = first_error.trim();
            let reason = if detail.is_empty() {
                format!(
                    "GitHub account {} ({}) is not available in the GitHub CLI.",
                    account.display_label(),
                    account.host
                )
            } else {
                format!(
                    "GitHub account {} ({}) could not authenticate: {detail}.",
                    account.display_label(),
                    account.host
                )
            };
            Err(format!(
                "{reason} Reauthenticate with `gh auth login --hostname {}` or choose another \
                 account from {ACCOUNT_SETTING}",
                account.host
            ))
        }
    }
}

/// Applies GitHub CLI authentication for `dir` onto `cmd`.
///
/// When the project has an explicit account, sets only that account's token
/// environment variable (`GH_TOKEN` or `GH_ENTERPRISE_TOKEN`, plus `GH_HOST`
/// for Enterprise hosts) on `cmd` and never falls back to another account.
/// Without an explicit choice, preserves the existing `apply_gh_env` behavior.
pub(crate) fn apply_gh_auth(
    cmd: &mut Command,
    dir: &Path,
    target_host: Option<&str>,
) -> Result<Option<AppliedAuth>, String> {
    apply_gh_auth_in(global_store(), &GhEnv::default(), cmd, dir, target_host)
}

pub(crate) fn apply_gh_auth_in(
    store: &ProjectAccountStore,
    env: &GhEnv,
    cmd: &mut Command,
    dir: &Path,
    target_host: Option<&str>,
) -> Result<Option<AppliedAuth>, String> {
    match resolve_auth_in(store, env, dir, target_host)? {
        ResolvedAuth::Default => {
            crate::scm::shell::apply_gh_env(cmd, dir);
            Ok(None)
        }
        ResolvedAuth::Selected(applied) => {
            apply_selected_env(cmd, env, &applied, target_host.is_none());
            Ok(Some(applied))
        }
    }
}

fn apply_selected_env(
    cmd: &mut Command,
    env: &GhEnv,
    applied: &AppliedAuth,
    set_enterprise_host: bool,
) {
    // Explicit project account wins over inherited or shell-hook variables.
    for key in ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GH_HOST"] {
        cmd.env_remove(key);
    }
    if let Some(config_dir) = &env.config_dir {
        cmd.env("GH_CONFIG_DIR", config_dir);
    }
    let token_var = token_env_var_for_host(&applied.account.host);
    cmd.env(token_var, applied.token.expose());
    if set_enterprise_host
        && !applied
            .account
            .host
            .eq_ignore_ascii_case(DEFAULT_GITHUB_HOST)
    {
        cmd.env("GH_HOST", &applied.account.host);
    }
}

// ---------------------------------------------------------------------------
// Remote URL classification, Git remote auth, and diagnostics

/// Transport protocol of a Git remote URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteUrlKind {
    Https,
    Ssh,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedTransport {
    kind: RemoteUrlKind,
    host: Option<String>,
}

fn parse_remote_transport(url: &str) -> ParsedTransport {
    let trimmed = url.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        let kind = match scheme.as_str() {
            "https" | "http" => RemoteUrlKind::Https,
            "ssh" | "git+ssh" | "ssh+git" => RemoteUrlKind::Ssh,
            _ => RemoteUrlKind::Other,
        };
        let host = if matches!(kind, RemoteUrlKind::Https | RemoteUrlKind::Ssh) {
            rest.split('/')
                .next()
                .and_then(|authority| authority.rsplit('@').next())
                .and_then(|host_port| host_port.split(':').next())
                .map(normalize_remote_host)
                .filter(|host| host.len() >= 2 && !host.chars().any(char::is_whitespace))
        } else {
            None
        };
        return ParsedTransport { kind, host };
    }
    // SCP-like SSH syntax: `[user@]host:owner/repo(.git)`
    if let Some((user_host, path)) = trimmed.split_once(':') {
        if !user_host.contains('/')
            && !user_host.contains('\\')
            && !path.is_empty()
            && !path.starts_with('\\')
        {
            let host = user_host
                .rsplit('@')
                .next()
                .map(normalize_remote_host)
                .filter(|host| host.len() >= 2 && !host.chars().any(char::is_whitespace));
            if host.is_some() {
                return ParsedTransport {
                    kind: RemoteUrlKind::Ssh,
                    host,
                };
            }
        }
    }
    ParsedTransport {
        kind: RemoteUrlKind::Other,
        host: None,
    }
}

fn normalize_remote_host(raw: &str) -> String {
    let host = raw.trim().to_ascii_lowercase();
    match host.as_str() {
        "ssh.github.com" | "www.github.com" => DEFAULT_GITHUB_HOST.to_owned(),
        _ => host,
    }
}

/// Scoped Git `-c` flags (no secrets!) and applied auth for one Git remote
/// subprocess (`fetch`, `pull`, `push`, `clone`).
#[derive(Debug, Default)]
pub(crate) struct GitRemoteAuth {
    /// `-c credential.https://<host>.helper=...` flags to place before the Git
    /// subcommand. Never contains tokens or secrets.
    pub config_args: Vec<String>,
    pub applied: Option<AppliedAuth>,
}

/// Prepares authentication for a Git remote operation (`fetch`, `pull`, `push`,
/// `clone`) on `cmd`.
///
/// - When no project account is selected, applies the existing `apply_gh_env`.
/// - When a project account is selected and the operation targets an HTTPS
///   remote on that account's host, resolves the account's token (failing with
///   an actionable error if unavailable, never falling back), injects the token
///   ONLY into `cmd`'s environment, and returns host-scoped `-c` credential
///   helper flags so `!gh auth git-credential` answers for that single command
///   without modifying Git config or affecting other hosts.
/// - SSH remotes and non-GitHub / local remotes are left untouched.
pub(crate) fn prepare_git_remote_auth(
    cmd: &mut Command,
    dir: &Path,
    git_args: &[&str],
) -> Result<GitRemoteAuth, String> {
    prepare_git_remote_auth_in(global_store(), &GhEnv::default(), cmd, dir, git_args)
}

pub(crate) fn prepare_git_remote_auth_in(
    store: &ProjectAccountStore,
    env: &GhEnv,
    cmd: &mut Command,
    dir: &Path,
    git_args: &[&str],
) -> Result<GitRemoteAuth, String> {
    let Some(account) = store.get(dir) else {
        crate::scm::shell::apply_gh_env(cmd, dir);
        return Ok(GitRemoteAuth::default());
    };
    let urls = target_remote_urls(dir, git_args);
    let parsed: Vec<ParsedTransport> = urls.iter().map(|u| parse_remote_transport(u)).collect();

    // Check whether any target remote uses HTTPS on the chosen account's host.
    let matches_selected_https = parsed.iter().any(|transport| {
        transport.kind == RemoteUrlKind::Https
            && transport
                .host
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&account.host))
    });

    if matches_selected_https {
        let ResolvedAuth::Selected(applied) =
            resolve_auth_in(store, env, dir, Some(&account.host))?
        else {
            return Ok(GitRemoteAuth::default());
        };
        apply_selected_env(cmd, env, &applied, true);
        let host = &applied.account.host;
        let config_args = vec![
            "-c".to_owned(),
            format!("credential.https://{host}.helper="),
            "-c".to_owned(),
            format!("credential.https://{host}.helper=!gh auth git-credential"),
        ];
        return Ok(GitRemoteAuth {
            config_args,
            applied: Some(applied),
        });
    }

    // If the operation targets an HTTPS remote on github.com while the project
    // selected a different GitHub host (e.g. an Enterprise account), fail
    // explicitly rather than silently falling back to another account.
    if let Some(other_github_host) = parsed.iter().find_map(|transport| {
        if transport.kind != RemoteUrlKind::Https {
            return None;
        }
        let host = transport.host.as_deref()?;
        if host.eq_ignore_ascii_case(DEFAULT_GITHUB_HOST)
            && !account.host.eq_ignore_ascii_case(DEFAULT_GITHUB_HOST)
        {
            Some(host.to_owned())
        } else {
            None
        }
    }) {
        return Err(format!(
            "This project uses GitHub account {} for {}, which cannot authenticate to {other_github_host}. \
             Choose an account for {other_github_host} or reset to default from {ACCOUNT_SETTING}",
            account.display_label(),
            account.host,
        ));
    }

    // SSH remotes, non-GitHub remotes, and local paths keep their normal Git
    // transport behavior untouched.
    Ok(GitRemoteAuth::default())
}

/// Resolves the remote URL(s) targeted by a `git fetch/pull/push/clone` call.
fn target_remote_urls(dir: &Path, git_args: &[&str]) -> Vec<String> {
    let args = git_args
        .strip_prefix(&["--literal-pathspecs"])
        .unwrap_or(git_args);
    let Some((&subcmd, rest)) = args.split_first() else {
        return Vec::new();
    };
    match subcmd {
        "clone" => positional_args(rest)
            .into_iter()
            .next()
            .map(|url| vec![url.to_owned()])
            .unwrap_or_default(),
        "fetch" | "pull" | "push" => {
            if rest.contains(&"--all") {
                return all_remote_urls(dir);
            }
            if let Some(first_pos) = positional_args(rest).into_iter().next() {
                if looks_like_url(first_pos) {
                    return vec![first_pos.to_owned()];
                }
                if let Some(url) = git_config_remote_url(dir, first_pos) {
                    return vec![url];
                }
            }
            if let Some(remote) = default_remote_for_dir(dir, subcmd) {
                if let Some(url) = git_config_remote_url(dir, &remote) {
                    return vec![url];
                }
            }
            all_remote_urls(dir)
        }
        _ => Vec::new(),
    }
}

fn positional_args<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut after_end = false;
    let mut skip_next = false;
    for &arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if after_end {
            out.push(arg);
            continue;
        }
        if arg == "--" || arg == "--end-of-options" {
            after_end = true;
            continue;
        }
        if matches!(
            arg,
            "-o" | "--push-option"
                | "--repo"
                | "--upload-pack"
                | "--receive-pack"
                | "--depth"
                | "--shallow-since"
                | "--shallow-exclude"
                | "--refmap"
                | "--jobs"
                | "-j"
                | "-b"
                | "--branch"
                | "--origin"
        ) {
            skip_next = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        out.push(arg);
    }
    out
}

fn looks_like_url(value: &str) -> bool {
    value.contains("://")
        || value
            .split_once(':')
            .is_some_and(|(lhs, _)| !lhs.contains('/') && lhs.contains('@'))
}

/// Reads the repository-local `user.name` and `user.email` in the main
/// checkout of `dir` without reading global or system Git configuration.
pub fn read_local_commit_identity(dir: &Path) -> Result<LocalCommitIdentity, String> {
    let root = canonical_project_root(dir);
    let name = git_local_config_get(&root, "user.name")?;
    let email = git_local_config_get(&root, "user.email")?;
    Ok(LocalCommitIdentity { name, email })
}

/// Reads the commit identity currently in effect in the main checkout of `dir`:
/// the repository-local value when set, otherwise what `git config --get`
/// resolves there (global, system, and `includeIf` included). Read-only.
pub fn read_effective_commit_identity(dir: &Path) -> Result<EffectiveCommitIdentity, String> {
    read_effective_commit_identity_in(&GitConfigEnv::default(), dir)
}

/// Injectable variant of [`read_effective_commit_identity`] for tests.
pub fn read_effective_commit_identity_in(
    env: &GitConfigEnv,
    dir: &Path,
) -> Result<EffectiveCommitIdentity, String> {
    let root = canonical_project_root(dir);
    let local = read_local_commit_identity(&root)?;
    if !local.is_empty() {
        return Ok(EffectiveCommitIdentity {
            identity: local,
            source: Some(CommitIdentitySource::Local),
        });
    }
    let name = git_effective_config_get(env, &root, "user.name")?;
    let email = git_effective_config_get(env, &root, "user.email")?;
    let inherited = LocalCommitIdentity { name, email };
    if !inherited.is_empty() {
        return Ok(EffectiveCommitIdentity {
            identity: inherited,
            source: Some(CommitIdentitySource::Inherited),
        });
    }
    Ok(EffectiveCommitIdentity::default())
}

/// Sets repository-local `user.name` and `user.email` in the main checkout of
/// `dir` through `git config --local`. Never touches global or system config
/// and never enables `extensions.worktreeConfig`.
pub fn write_local_commit_identity(
    dir: &Path,
    identity: &CommitIdentity,
) -> Result<CommitIdentity, String> {
    let normalized = identity.clone().normalized()?;
    let root = canonical_project_root(dir);
    git_local_config_set(&root, "user.name", &normalized.name)?;
    git_local_config_set(&root, "user.email", &normalized.email)?;
    Ok(normalized)
}

/// Removes repository-local `user.name` and `user.email` from the main
/// checkout of `dir` through `git config --local --unset-all`.
pub fn remove_local_commit_identity(dir: &Path) -> Result<(), String> {
    let root = canonical_project_root(dir);
    git_local_config_unset(&root, "user.name")?;
    git_local_config_unset(&root, "user.email")?;
    Ok(())
}

/// Applies or clears the repository-local commit identity for a project in its
/// main checkout:
///
/// - When `desired` is `Some(target)`: writes `target` locally if no commit
///   identity is in effect, the effective identity already matches `target`,
///   the repository-local identity still matches `previous_remembered`, or
///   `policy` is `ReplaceExisting`. Otherwise leaves the repository untouched
///   and reports the kept local, hand-edited, or inherited identity.
/// - When `desired` is `None`: removes the repository-local `user.name` and
///   `user.email` only if they still match `previous_remembered`. Otherwise
///   leaves any local identity untouched.
pub fn apply_project_commit_identity(
    dir: &Path,
    previous_remembered: Option<&CommitIdentity>,
    desired: Option<&CommitIdentity>,
    policy: ExistingIdentityPolicy,
) -> Result<CommitIdentityOutcome, String> {
    apply_project_commit_identity_in(
        &GitConfigEnv::default(),
        dir,
        previous_remembered,
        desired,
        policy,
    )
}

/// Injectable variant of [`apply_project_commit_identity`] for tests.
pub fn apply_project_commit_identity_in(
    env: &GitConfigEnv,
    dir: &Path,
    previous_remembered: Option<&CommitIdentity>,
    desired: Option<&CommitIdentity>,
    policy: ExistingIdentityPolicy,
) -> Result<CommitIdentityOutcome, String> {
    let root = canonical_project_root(dir);
    match desired {
        None => {
            let local = read_local_commit_identity(&root)?;
            if local.is_empty() {
                return Ok(CommitIdentityOutcome::Unchanged);
            }
            if previous_remembered.is_some_and(|prev| local.matches(prev)) {
                if let Some(prev) = previous_remembered {
                    remove_local_commit_identity(&root)?;
                    return Ok(CommitIdentityOutcome::Removed(prev.clone()));
                }
            }
            if previous_remembered.is_some() {
                Ok(CommitIdentityOutcome::KeptHandEdited(local))
            } else {
                Ok(CommitIdentityOutcome::KeptExisting(local))
            }
        }
        Some(target) => {
            let target = target.clone().normalized()?;
            let effective = read_effective_commit_identity_in(env, &root)?;
            let local = effective.local_identity();
            let matches_previous = previous_remembered.is_some_and(|prev| local.matches(prev));
            if effective.is_empty()
                || effective.matches(&target)
                || matches_previous
                || policy == ExistingIdentityPolicy::ReplaceExisting
            {
                let written = write_local_commit_identity(&root, &target)?;
                return Ok(CommitIdentityOutcome::Written(written));
            }
            if effective.is_inherited() {
                return Ok(CommitIdentityOutcome::KeptInherited(effective.identity));
            }
            if previous_remembered.is_some() {
                Ok(CommitIdentityOutcome::KeptHandEdited(local))
            } else {
                Ok(CommitIdentityOutcome::KeptExisting(local))
            }
        }
    }
}

fn git_effective_config_get(
    env: &GitConfigEnv,
    root: &Path,
    key: &str,
) -> Result<Option<String>, String> {
    let mut cmd = crate::scm::git_cmd();
    cmd.arg("--no-pager")
        .arg("-C")
        .arg(root)
        .args(["config", "--get", key])
        .env("GIT_OPTIONAL_LOCKS", "0");
    env.apply(&mut cmd);
    let output = crate::process::output(&mut cmd).map_err(|e| e.to_string())?;
    if output.status.success() {
        let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        return Ok((!value.is_empty()).then_some(value));
    }
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    Err(git_error_message(
        &output,
        &format!("git config --get {key}"),
    ))
}

fn git_local_config_get(root: &Path, key: &str) -> Result<Option<String>, String> {
    let mut cmd = crate::scm::git_cmd();
    cmd.arg("--no-pager")
        .arg("-C")
        .arg(root)
        .args(["config", "--local", "--get-all", key])
        .env("GIT_OPTIONAL_LOCKS", "0");
    let output = crate::process::output(&mut cmd).map_err(|e| e.to_string())?;
    if output.status.success() {
        let value = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .map(str::to_owned);
        return Ok(value);
    }
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    Err(git_error_message(
        &output,
        &format!("git config --local --get-all {key}"),
    ))
}

fn git_local_config_set(root: &Path, key: &str, value: &str) -> Result<(), String> {
    let mut cmd = crate::scm::git_cmd();
    cmd.arg("--no-pager").arg("-C").arg(root).args([
        "config",
        "--local",
        "--replace-all",
        "--",
        key,
        value,
    ]);
    let output = crate::process::output(&mut cmd).map_err(|e| e.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    Err(git_error_message(
        &output,
        &format!("git config --local {key}"),
    ))
}

fn git_local_config_unset(root: &Path, key: &str) -> Result<(), String> {
    let mut cmd = crate::scm::git_cmd();
    cmd.arg("--no-pager")
        .arg("-C")
        .arg(root)
        .args(["config", "--local", "--unset-all", key]);
    let output = crate::process::output(&mut cmd).map_err(|e| e.to_string())?;
    if output.status.success() || output.status.code() == Some(5) {
        return Ok(());
    }
    Err(git_error_message(
        &output,
        &format!("git config --local --unset-all {key}"),
    ))
}

fn git_error_message(output: &Output, fallback: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !stdout.is_empty() {
        return stdout;
    }
    match output.status.code() {
        Some(code) => format!("{fallback} exited with status {code}."),
        None => format!("{fallback} failed."),
    }
}

fn git_read(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = crate::scm::git_cmd();
    cmd.arg("--no-pager")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0");
    let output = crate::process::output(&mut cmd).ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn git_config_remote_url(dir: &Path, remote: &str) -> Option<String> {
    git_read(dir, &["remote", "get-url", remote])
}

fn all_remote_urls(dir: &Path) -> Vec<String> {
    let Some(names) = git_read(dir, &["remote"]) else {
        return Vec::new();
    };
    names
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .filter_map(|name| git_config_remote_url(dir, name))
        .collect()
}

fn default_remote_for_dir(dir: &Path, subcmd: &str) -> Option<String> {
    if let Some(branch) = git_read(dir, &["symbolic-ref", "--short", "HEAD"]) {
        if subcmd == "push" {
            if let Some(push_remote) = git_read(
                dir,
                &["config", "--get", &format!("branch.{branch}.pushRemote")],
            ) {
                return Some(push_remote);
            }
            if let Some(push_default) = git_read(dir, &["config", "--get", "remote.pushDefault"]) {
                return Some(push_default);
            }
        }
        if let Some(remote) = git_read(
            dir,
            &["config", "--get", &format!("branch.{branch}.remote")],
        ) {
            return Some(remote);
        }
    }
    let names = git_read(dir, &["remote"])?;
    let remotes: Vec<&str> = names
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    if remotes.contains(&"origin") {
        Some("origin".to_owned())
    } else {
        remotes.first().map(|s| (*s).to_owned())
    }
}

/// Configured Git credential helper status for an HTTPS host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CredentialHelperKind {
    /// GitHub CLI (`gh auth git-credential`) is configured.
    Gh,
    /// Another credential helper is configured (names recorded for diagnostics).
    Other(Vec<String>),
    /// No credential helper is configured in Git.
    NoneConfigured,
}

/// One Git remote discovered in a project repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRemoteInfo {
    pub name: String,
    pub url_kind: RemoteUrlKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub is_github_host: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_helper: Option<CredentialHelperKind>,
}

/// Diagnostic snapshot of a project's Git remotes and credential helpers, used
/// by the UI to explain SSH and credential-helper behavior accurately.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRemoteDiagnostics {
    pub is_git_repo: bool,
    pub remotes: Vec<ProjectRemoteInfo>,
}

impl ProjectRemoteDiagnostics {
    pub fn ssh_github_remotes(&self) -> Vec<&ProjectRemoteInfo> {
        self.remotes
            .iter()
            .filter(|r| r.is_github_host && r.url_kind == RemoteUrlKind::Ssh)
            .collect()
    }

    pub fn non_gh_https_github_remotes(&self) -> Vec<&ProjectRemoteInfo> {
        self.remotes
            .iter()
            .filter(|r| {
                r.is_github_host
                    && r.url_kind == RemoteUrlKind::Https
                    && !matches!(r.credential_helper, Some(CredentialHelperKind::Gh))
            })
            .collect()
    }

    pub fn host_mismatch(&self, selected: &ProjectGitHubAccount) -> Option<String> {
        let github_hosts: Vec<&str> = self
            .remotes
            .iter()
            .filter(|r| r.is_github_host)
            .filter_map(|r| r.host.as_deref())
            .collect();
        if github_hosts.is_empty() {
            return None;
        }
        if github_hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(&selected.host))
        {
            return None;
        }
        github_hosts.first().map(|h| (*h).to_owned())
    }
}

/// Inspects a project's Git remotes and configured credential helpers without
/// modifying Git configuration or running network requests.
pub fn inspect_project_remotes(
    dir: &Path,
    known_github_hosts: &[String],
) -> ProjectRemoteDiagnostics {
    let root = crate::scm::expand_home(dir);
    let is_git_repo =
        git_read(&root, &["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true");
    if !is_git_repo {
        return ProjectRemoteDiagnostics::default();
    }
    let Some(names) = git_read(&root, &["remote"]) else {
        return ProjectRemoteDiagnostics {
            is_git_repo: true,
            remotes: Vec::new(),
        };
    };
    let mut remotes = Vec::new();
    for name in names.lines().map(str::trim).filter(|n| !n.is_empty()) {
        let Some(url) = git_config_remote_url(&root, name) else {
            continue;
        };
        let parsed = parse_remote_transport(&url);
        let is_github_host = parsed.host.as_deref().is_some_and(|host| {
            host.eq_ignore_ascii_case(DEFAULT_GITHUB_HOST)
                || known_github_hosts
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(host))
        });
        let credential_helper = if parsed.kind == RemoteUrlKind::Https {
            parsed
                .host
                .as_deref()
                .map(|host| inspect_credential_helper(&root, host))
        } else {
            None
        };
        remotes.push(ProjectRemoteInfo {
            name: name.to_owned(),
            url_kind: parsed.kind,
            host: parsed.host,
            is_github_host,
            credential_helper,
        });
    }
    ProjectRemoteDiagnostics {
        is_git_repo: true,
        remotes,
    }
}

fn inspect_credential_helper(dir: &Path, host: &str) -> CredentialHelperKind {
    let host_key = format!("credential.https://{host}.helper");
    let host_helpers = git_config_all(dir, &host_key);
    let helpers = if !host_helpers.is_empty() {
        host_helpers
    } else {
        git_config_all(dir, "credential.helper")
    };
    classify_credential_helpers(&helpers)
}

fn git_config_all(dir: &Path, key: &str) -> Vec<String> {
    let mut cmd = crate::scm::git_cmd();
    cmd.arg("--no-pager")
        .arg("-C")
        .arg(dir)
        .args(["config", "--get-all", key])
        .env("GIT_OPTIONAL_LOCKS", "0");
    let Ok(output) = crate::process::output(&mut cmd) else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.trim().to_owned())
        .collect()
}

/// Classifies Git credential helpers while honoring Git's empty-value reset
/// semantics (an empty entry clears all previously configured helpers).
pub(crate) fn classify_credential_helpers(helpers: &[String]) -> CredentialHelperKind {
    let mut effective: Vec<String> = Vec::new();
    for helper in helpers {
        let trimmed = helper.trim();
        if trimmed.is_empty() {
            effective.clear();
        } else {
            effective.push(trimmed.to_owned());
        }
    }
    if effective.is_empty() {
        return CredentialHelperKind::NoneConfigured;
    }
    if effective
        .iter()
        .any(|h| h.contains("gh auth git-credential"))
    {
        return CredentialHelperKind::Gh;
    }
    CredentialHelperKind::Other(effective)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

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
            commit_identity: None,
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
            name: None,
            email: None,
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
    echo '{{"id":101,"login":"alice","name":"Alice Example","email":"alice@example.invalid","avatar_url":"https://example.invalid/alice.png"}}'
    exit 0
  fi
  if [ "${{GH_TOKEN:-}}" = "gho_fake_bob_token" ]; then
    echo '{{"id":202,"login":"bob","name":null,"email":null,"avatar_url":"https://example.invalid/bob.png"}}'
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
        assert_eq!(listed.accounts[0].name.as_deref(), Some("Alice Example"));
        assert_eq!(
            listed.accounts[0].email.as_deref(),
            Some("alice@example.invalid")
        );
        assert_eq!(
            listed.accounts[0].resolved_commit_identity(),
            ResolvedAccountIdentity {
                name: "Alice Example".into(),
                email: Some("alice@example.invalid".into()),
                email_source: CommitEmailSource::PublicProfile,
            }
        );
        assert_eq!(
            listed.accounts[0].avatar_url.as_deref(),
            Some("https://example.invalid/alice.png")
        );
        assert_eq!(listed.accounts[1].login, "bob");
        assert_eq!(listed.accounts[1].user_id, Some(202));
        assert_eq!(listed.accounts[1].name, None);
        assert_eq!(listed.accounts[1].email, None);
        assert_eq!(
            listed.accounts[1].resolved_commit_identity(),
            ResolvedAccountIdentity {
                name: "bob".into(),
                email: Some("202+bob@users.noreply.github.com".into()),
                email_source: CommitEmailSource::GitHubNoreply,
            }
        );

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

    #[test]
    fn resolved_commit_identity_handles_profile_fallbacks_and_enterprise_hosts() {
        let base = GitHubAccount {
            host: "github.com".into(),
            login: "personal-dev".into(),
            user_id: Some(42),
            active: true,
            state: AccountState::SignedIn,
            error: None,
            token_source: None,
            git_protocol: None,
            scopes: Vec::new(),
            name: Some("  Ada Lovelace  ".into()),
            email: Some("  ada@example.invalid  ".into()),
            avatar_url: None,
        };
        assert_eq!(
            base.resolved_commit_identity(),
            ResolvedAccountIdentity {
                name: "Ada Lovelace".into(),
                email: Some("ada@example.invalid".into()),
                email_source: CommitEmailSource::PublicProfile,
            }
        );

        let blank_profile = GitHubAccount {
            name: Some("   ".into()),
            email: Some("".into()),
            ..base.clone()
        };
        assert_eq!(
            blank_profile.resolved_commit_identity(),
            ResolvedAccountIdentity {
                name: "personal-dev".into(),
                email: Some("42+personal-dev@users.noreply.github.com".into()),
                email_source: CommitEmailSource::GitHubNoreply,
            }
        );

        let enterprise = GitHubAccount {
            host: "GHE.Corp.Invalid".into(),
            login: "corp-user".into(),
            user_id: Some(909),
            name: Some("Corp User".into()),
            email: None,
            ..base.clone()
        };
        assert_eq!(
            enterprise.resolved_commit_identity(),
            ResolvedAccountIdentity {
                name: "Corp User".into(),
                email: Some("909+corp-user@users.noreply.ghe.corp.invalid".into()),
                email_source: CommitEmailSource::EnterpriseNoreply,
            }
        );

        let no_user_id = GitHubAccount {
            user_id: None,
            name: None,
            email: None,
            ..base
        };
        assert_eq!(
            no_user_id.resolved_commit_identity(),
            ResolvedAccountIdentity {
                name: "personal-dev".into(),
                email: None,
                email_source: CommitEmailSource::Unavailable,
            }
        );
    }

    fn null_git_config() -> &'static str {
        #[cfg(windows)]
        {
            "NUL"
        }
        #[cfg(not(windows))]
        {
            "/dev/null"
        }
    }

    fn isolated_git(dir: &Path, global_config: Option<&Path>) -> Command {
        let mut cmd = Command::new("git");
        cmd.current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                global_config
                    .map(|p| p.as_os_str().to_os_string())
                    .unwrap_or_else(|| std::ffi::OsString::from(null_git_config())),
            )
            .env("GIT_TERMINAL_PROMPT", "0");
        cmd
    }

    fn run_isolated_git(dir: &Path, global_config: Option<&Path>, args: &[&str]) -> String {
        let out = isolated_git(dir, global_config)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn init_temp_git_repo_with_identity(
        dir: &Path,
        remote_url: &str,
        local_identity: Option<(&str, &str)>,
    ) {
        run_isolated_git(dir, None, &["init", "-b", "main"]);
        run_isolated_git(dir, None, &["config", "--local", "commit.gpgsign", "false"]);
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        run_isolated_git(dir, None, &["add", "README.md"]);
        if let Some((name, email)) = local_identity {
            run_isolated_git(dir, None, &["config", "--local", "user.name", name]);
            run_isolated_git(dir, None, &["config", "--local", "user.email", email]);
            run_isolated_git(dir, None, &["commit", "-m", "initial"]);
        } else {
            run_isolated_git(
                dir,
                None,
                &[
                    "-c",
                    "user.name=Bootstrap Author",
                    "-c",
                    "user.email=bootstrap@example.invalid",
                    "commit",
                    "-m",
                    "initial",
                ],
            );
        }
        run_isolated_git(dir, None, &["remote", "add", "origin", remote_url]);
    }

    fn init_temp_git_repo(dir: &Path, remote_url: &str) {
        init_temp_git_repo_with_identity(
            dir,
            remote_url,
            Some(("Commit Author", "author@example.invalid")),
        );
    }

    #[test]
    fn canonical_project_root_maps_linked_and_external_worktrees_to_main_checkout() {
        let base = tempfile::tempdir().unwrap();
        let main_repo = base.path().join("project-a");
        fs::create_dir_all(&main_repo).unwrap();
        init_temp_git_repo_with_identity(&main_repo, "https://github.com/acme/project-a.git", None);

        let sub = main_repo.join("src").join("nested");
        fs::create_dir_all(&sub).unwrap();

        // External worktree in a completely separate temporary directory.
        let external_parent = tempfile::tempdir().unwrap();
        let external_wt = external_parent.path().join("wt-feature");
        run_isolated_git(
            &main_repo,
            None,
            &[
                "worktree",
                "add",
                "-b",
                "feature/auth",
                external_wt.to_str().unwrap(),
            ],
        );
        let external_wt_sub = external_wt.join("deep");
        fs::create_dir_all(&external_wt_sub).unwrap();

        let expected = fs::canonicalize(&main_repo).unwrap();
        assert_eq!(canonical_project_root(&main_repo), expected);
        assert_eq!(canonical_project_root(&sub), expected);
        assert_eq!(canonical_project_root(&external_wt), expected);
        assert_eq!(canonical_project_root(&external_wt_sub), expected);

        let identity = CommitIdentity {
            name: "Work Account".into(),
            email: "77+work-acct@users.noreply.github.com".into(),
        };
        let outcome = apply_project_commit_identity_in(
            &GitConfigEnv::isolated_empty(),
            &external_wt,
            None,
            Some(&identity),
            ExistingIdentityPolicy::KeepExisting,
        )
        .unwrap();
        assert_eq!(outcome, CommitIdentityOutcome::Written(identity.clone()));

        let store = ProjectAccountStore::new();
        let account = ProjectGitHubAccount {
            host: "github.com".into(),
            user_id: Some(77),
            login: "work-acct".into(),
            commit_identity: Some(identity),
        };
        store.set(&main_repo, Some(account.clone())).unwrap();
        assert_eq!(store.get(&main_repo), Some(account.clone()));
        assert_eq!(store.get(&sub), Some(account.clone()));
        assert_eq!(store.get(&external_wt), Some(account.clone()));
        assert_eq!(store.get(&external_wt_sub), Some(account));

        // Selecting an account sets the repository-local commit identity on the
        // main checkout, and linked worktrees inherit it automatically.
        assert_eq!(
            run_isolated_git(&main_repo, None, &["config", "--local", "user.name"]),
            "Work Account"
        );
        assert_eq!(
            run_isolated_git(&main_repo, None, &["config", "--local", "user.email"]),
            "77+work-acct@users.noreply.github.com"
        );
        assert_eq!(
            run_isolated_git(&external_wt, None, &["config", "--get", "user.name"]),
            "Work Account"
        );
        assert_eq!(
            run_isolated_git(&external_wt, None, &["config", "--get", "user.email"]),
            "77+work-acct@users.noreply.github.com"
        );
        assert_eq!(
            git_read(
                &main_repo,
                &["config", "--local", "extensions.worktreeConfig"]
            ),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_projects_resolve_isolated_tokens_with_no_fallback_or_switch() {
        let dir = tempfile::tempdir().unwrap();
        let log_file = dir.path().join("calls.log");
        let script = format!(
            r#"
echo "$*" >> "{log}"
if [ "$1" = "auth" ] && [ "$2" = "switch" ]; then
  echo "switch forbidden" >&2
  exit 99
fi
if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  if [ "$4" = "github.com" ] && [ "$6" = "personal" ]; then
    echo "gho_personal_only_token"
    exit 0
  fi
  if [ "$4" = "ghe.corp.invalid" ] && [ "$6" = "corp" ]; then
    echo "gho_corp_ghe_only_token"
    exit 0
  fi
  echo "not logged into $4 as $6" >&2
  exit 1
fi
exit 1
"#,
            log = log_file.display()
        );
        let gh = write_fake_gh(dir.path(), &script);
        let env = GhEnv {
            binary: Some(gh),
            path_env: Some(format!("{}:/bin:/usr/bin", dir.path().display())),
            config_dir: None,
        };

        let proj_a = dir.path().join("proj-a");
        let proj_b = dir.path().join("proj-b");
        let proj_default = dir.path().join("proj-default");
        let proj_missing = dir.path().join("proj-missing");
        for p in [&proj_a, &proj_b, &proj_default, &proj_missing] {
            fs::create_dir_all(p).unwrap();
        }
        init_temp_git_repo(&proj_a, "https://github.com/personal/app.git");
        init_temp_git_repo(&proj_b, "https://ghe.corp.invalid/corp/service.git");
        init_temp_git_repo(&proj_default, "https://github.com/other/repo.git");
        init_temp_git_repo(&proj_missing, "https://github.com/gone/repo.git");

        let store = ProjectAccountStore::new();
        store
            .set(
                &proj_a,
                Some(ProjectGitHubAccount {
                    host: "github.com".into(),
                    user_id: Some(1),
                    login: "personal".into(),
                    commit_identity: None,
                }),
            )
            .unwrap();
        store
            .set(
                &proj_b,
                Some(ProjectGitHubAccount {
                    host: "ghe.corp.invalid".into(),
                    user_id: Some(2),
                    login: "corp".into(),
                    commit_identity: None,
                }),
            )
            .unwrap();
        store
            .set(
                &proj_missing,
                Some(ProjectGitHubAccount {
                    host: "github.com".into(),
                    user_id: None,
                    login: "disconnected-user".into(),
                    commit_identity: None,
                }),
            )
            .unwrap();

        // Run concurrent operations for proj_a and proj_b in parallel threads.
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let store_ref = &store;
                let env_ref = &env;
                let a = proj_a.clone();
                let b = proj_b.clone();
                scope.spawn(move || {
                    let mut cmd = Command::new("/usr/bin/env");
                    let applied = apply_gh_auth_in(store_ref, env_ref, &mut cmd, &a, None)
                        .unwrap()
                        .unwrap();
                    assert_eq!(applied.account.login, "personal");
                    let out = cmd.output().unwrap();
                    let text = String::from_utf8_lossy(&out.stdout);
                    assert!(text.contains("GH_TOKEN=gho_personal_only_token"));
                    assert!(!text.contains("GH_ENTERPRISE_TOKEN="));
                    assert!(!text.contains("gho_corp_ghe_only_token"));
                });
                scope.spawn(move || {
                    let mut cmd = Command::new("/usr/bin/env");
                    let applied = apply_gh_auth_in(store_ref, env_ref, &mut cmd, &b, None)
                        .unwrap()
                        .unwrap();
                    assert_eq!(applied.account.login, "corp");
                    let out = cmd.output().unwrap();
                    let text = String::from_utf8_lossy(&out.stdout);
                    assert!(text.contains("GH_ENTERPRISE_TOKEN=gho_corp_ghe_only_token"));
                    assert!(text.contains("GH_HOST=ghe.corp.invalid"));
                    assert!(!text.contains("GH_TOKEN="));
                    assert!(!text.contains("gho_personal_only_token"));
                });
            }
        });

        // Default project resolves to ResolvedAuth::Default.
        assert!(matches!(
            resolve_auth_in(&store, &env, &proj_default, None).unwrap(),
            ResolvedAuth::Default
        ));

        // Disconnected account fails with actionable error and NEVER falls back.
        let err = resolve_auth_in(&store, &env, &proj_missing, None).unwrap_err();
        assert!(err.contains("@disconnected-user"));
        assert!(err.contains("gh auth login --hostname github.com"));
        assert!(!err.contains("gho_personal_only_token"));

        // Host mismatch fails explicitly instead of falling back.
        let mismatch =
            resolve_auth_in(&store, &env, &proj_a, Some("ghe.corp.invalid")).unwrap_err();
        assert!(mismatch.contains("ghe.corp.invalid"));
        assert!(mismatch.contains("@personal"));

        // Never called gh auth switch.
        let calls = fs::read_to_string(&log_file).unwrap();
        assert!(!calls.contains("auth switch"));
    }

    #[cfg(unix)]
    #[test]
    fn git_remote_auth_scopes_https_helper_and_preserves_ssh_and_non_github_remotes() {
        let dir = tempfile::tempdir().unwrap();
        let gh = write_fake_gh(
            dir.path(),
            r#"
if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  echo "gho_scoped_https_token"
  exit 0
fi
exit 1
"#,
        );
        let env = GhEnv {
            binary: Some(gh),
            path_env: Some(format!("{}:/bin:/usr/bin", dir.path().display())),
            config_dir: None,
        };
        let store = ProjectAccountStore::new();
        let account = ProjectGitHubAccount {
            host: "github.com".into(),
            user_id: Some(10),
            login: "alice".into(),
            commit_identity: None,
        };

        // 1. HTTPS GitHub remote gets scoped `-c` helper with ZERO token in args.
        let https_repo = dir.path().join("https-repo");
        fs::create_dir_all(&https_repo).unwrap();
        init_temp_git_repo(&https_repo, "https://github.com/alice/repo.git");
        // Override any host-level helper locally (with Git's empty reset) to simulate
        // a non-gh credential helper without touching global Git config.
        Command::new("git")
            .current_dir(&https_repo)
            .args([
                "config",
                "--local",
                "--add",
                "credential.https://github.com.helper",
                "",
            ])
            .output()
            .unwrap();
        Command::new("git")
            .current_dir(&https_repo)
            .args([
                "config",
                "--local",
                "--add",
                "credential.https://github.com.helper",
                "osxkeychain",
            ])
            .output()
            .unwrap();
        store.set(&https_repo, Some(account.clone())).unwrap();

        let mut cmd = Command::new("git");
        let auth =
            prepare_git_remote_auth_in(&store, &env, &mut cmd, &https_repo, &["push"]).unwrap();
        assert!(auth.applied.is_some());
        assert_eq!(
            auth.config_args,
            vec![
                "-c",
                "credential.https://github.com.helper=",
                "-c",
                "credential.https://github.com.helper=!gh auth git-credential",
            ]
        );
        for arg in &auth.config_args {
            assert!(!arg.contains("gho_scoped_https_token"));
        }
        // User's repo git config was NOT rewritten.
        assert_eq!(
            git_config_all(&https_repo, "credential.https://github.com.helper")
                .last()
                .map(String::as_str),
            Some("osxkeychain")
        );
        let diag = inspect_project_remotes(&https_repo, &[]);
        assert_eq!(diag.non_gh_https_github_remotes().len(), 1);
        assert!(diag.ssh_github_remotes().is_empty());

        // Empty-reset semantics unit check.
        assert_eq!(
            classify_credential_helpers(&[
                "!gh auth git-credential".into(),
                "".into(),
                "osxkeychain".into(),
            ]),
            CredentialHelperKind::Other(vec!["osxkeychain".into()])
        );
        assert_eq!(
            classify_credential_helpers(&["osxkeychain".into(), "".into()]),
            CredentialHelperKind::NoneConfigured
        );

        // 2. SSH GitHub remote does NOT inject HTTPS helper and is reported in diagnostics.
        let ssh_repo = dir.path().join("ssh-repo");
        fs::create_dir_all(&ssh_repo).unwrap();
        init_temp_git_repo(&ssh_repo, "git@github.com:alice/repo.git");
        store.set(&ssh_repo, Some(account.clone())).unwrap();

        let mut ssh_cmd = Command::new("git");
        let ssh_auth =
            prepare_git_remote_auth_in(&store, &env, &mut ssh_cmd, &ssh_repo, &["fetch"]).unwrap();
        assert!(ssh_auth.applied.is_none());
        assert!(ssh_auth.config_args.is_empty());
        let ssh_diag = inspect_project_remotes(&ssh_repo, &[]);
        assert_eq!(ssh_diag.ssh_github_remotes().len(), 1);
        assert_eq!(ssh_diag.ssh_github_remotes()[0].name, "origin");

        // 3. Non-GitHub HTTPS remote is left untouched.
        let gitlab_repo = dir.path().join("gitlab-repo");
        fs::create_dir_all(&gitlab_repo).unwrap();
        init_temp_git_repo(&gitlab_repo, "https://gitlab.com/team/project.git");
        store.set(&gitlab_repo, Some(account)).unwrap();

        let mut gl_cmd = Command::new("git");
        let gl_auth =
            prepare_git_remote_auth_in(&store, &env, &mut gl_cmd, &gitlab_repo, &["fetch"])
                .unwrap();
        assert!(gl_auth.applied.is_none());
        assert!(gl_auth.config_args.is_empty());
        let gl_diag = inspect_project_remotes(&gitlab_repo, &[]);
        assert!(gl_diag.ssh_github_remotes().is_empty());
        assert!(gl_diag.non_gh_https_github_remotes().is_empty());
    }

    #[test]
    fn sanitize_error_redacts_token_and_adds_reauth_hint_on_401() {
        let applied = AppliedAuth {
            account: ProjectGitHubAccount {
                host: "github.com".into(),
                user_id: Some(7),
                login: "alice".into(),
                commit_identity: None,
            },
            token: SecretToken::new("gho_leaked_secret_xyz".into()).unwrap(),
        };
        let sanitized = applied
            .sanitize_error("HTTP 401: Bad credentials for token gho_leaked_secret_xyz".into());
        assert!(!sanitized.contains("gho_leaked_secret_xyz"));
        assert!(sanitized.contains("[REDACTED]"));
        assert!(sanitized.contains("gh auth login --hostname github.com"));
        assert!(sanitized.contains("@alice"));
        assert!(sanitized.ends_with(ACCOUNT_SETTING));
    }

    #[test]
    fn sanitize_error_names_the_refused_account_on_403_but_not_on_a_rate_limit() {
        let applied = AppliedAuth {
            account: ProjectGitHubAccount {
                host: "github.com".into(),
                user_id: Some(7),
                login: "alice".into(),
                commit_identity: None,
            },
            token: SecretToken::new("gho_leaked_secret_xyz".into()).unwrap(),
        };
        let push = "remote: Permission to acme/demo.git denied to alice.\n\
                    fatal: unable to access 'https://github.com/acme/demo.git/': \
                    The requested URL returned error: 403";
        let sanitized = applied.sanitize_error(push.into());
        assert!(sanitized.starts_with(push), "{sanitized}");
        assert!(sanitized.contains("GitHub account @alice, which GitHub refused"));
        assert!(sanitized.ends_with(ACCOUNT_SETTING));
        assert!(!sanitized.contains("gh auth login"));

        let api = "gh: Resource not accessible by integration (HTTP 403)";
        assert!(applied
            .sanitize_error(api.into())
            .contains("which GitHub refused"));

        let rate = "HTTP 403: API rate limit exceeded for user ID 7.";
        assert_eq!(applied.sanitize_error(rate.into()), rate);
    }

    #[test]
    fn routed_scm_worktree_and_card_operations_fail_closed_for_unavailable_project_account() {
        let base = tempfile::tempdir().unwrap();
        let main_repo = base.path().join("main-repo");
        fs::create_dir_all(&main_repo).unwrap();
        init_temp_git_repo(&main_repo, "https://github.com/acme/demo.git");

        let external_parent = tempfile::tempdir().unwrap();
        let external_wt = external_parent.path().join("external-wt");
        let out = Command::new("git")
            .current_dir(&main_repo)
            .args([
                "worktree",
                "add",
                "-b",
                "topic/auth",
                external_wt.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let missing = ProjectGitHubAccount {
            host: "github.com".into(),
            user_id: None,
            login: "socode-nonexistent-test-account-99999".into(),
            commit_identity: None,
        };
        set_project_account(&main_repo, Some(missing)).unwrap();

        // All routed operations invoked from the external worktree must resolve
        // to the project's chosen account and fail closed with an actionable error.
        let fetch_err = crate::scm::fetch(&external_wt).unwrap_err();
        assert!(
            fetch_err.contains("@socode-nonexistent-test-account-99999"),
            "unexpected fetch error: {fetch_err}"
        );

        let repo_err = crate::scm::github_repo(&external_wt).unwrap_err();
        assert!(
            repo_err.contains("@socode-nonexistent-test-account-99999"),
            "unexpected github_repo error: {repo_err}"
        );

        let wt_fetch_err = crate::worktree::base::fetch(
            &external_wt,
            "origin",
            "main",
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(
            wt_fetch_err.contains("@socode-nonexistent-test-account-99999"),
            "unexpected worktree fetch error: {wt_fetch_err}"
        );

        let card_err =
            crate::mono::cards::pull_request(&external_wt.to_string_lossy(), Some("acme/demo"), 1)
                .unwrap_err();
        assert!(
            card_err.contains("@socode-nonexistent-test-account-99999"),
            "unexpected mono card error: {card_err}"
        );

        // Local bare remotes remain unaffected even while a project GitHub account is set.
        let bare = base.path().join("local.git");
        let init_bare = Command::new("git")
            .args(["init", "--bare", bare.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(init_bare.status.success());
        let add_local = Command::new("git")
            .current_dir(&main_repo)
            .args(["remote", "add", "local", bare.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(add_local.status.success());
        let push_local = Command::new("git")
            .current_dir(&main_repo)
            .args(["push", "local", "main"])
            .output()
            .unwrap();
        assert!(push_local.status.success());
        crate::worktree::base::fetch(
            &external_wt,
            "local",
            "main",
            std::time::Duration::from_secs(5),
        )
        .unwrap();

        set_project_account(&main_repo, None).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn https_git_credential_fill_uses_chosen_account_over_conflicting_helper_and_keeps_process_env_clean(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("bin");
        fs::create_dir_all(&fake_bin).unwrap();
        let gh = write_fake_gh(
            &fake_bin,
            r#"
if [ "$1" = "auth" ] && [ "$2" = "switch" ]; then
  echo "switch forbidden" >&2
  exit 99
fi
if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  if [ "$4" = "github.com" ] && [ "$6" = "project-acct" ]; then
    echo "gho_project_https_secret"
    exit 0
  fi
  exit 1
fi
if [ "$1" = "auth" ] && [ "$2" = "git-credential" ] && [ "$3" = "get" ]; then
  if [ -n "${GH_TOKEN:-}" ]; then
    printf 'protocol=https\nhost=github.com\nusername=x-access-token\npassword=%s\n' "$GH_TOKEN"
    exit 0
  fi
  exit 1
fi
exit 1
"#,
        );
        let path_env = format!("{}:/bin:/usr/bin", fake_bin.display());
        let env = GhEnv {
            binary: Some(gh),
            path_env: Some(path_env.clone()),
            config_dir: None,
        };

        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_temp_git_repo(&repo, "https://github.com/project-acct/service.git");
        let creds_file = dir.path().join("wrong-creds.txt");
        fs::write(&creds_file, "https://wrong-global:wrong-pass@github.com\n").unwrap();

        let store = ProjectAccountStore::new();
        store
            .set(
                &repo,
                Some(ProjectGitHubAccount {
                    host: "github.com".into(),
                    user_id: Some(505),
                    login: "project-acct".into(),
                    commit_identity: None,
                }),
            )
            .unwrap();

        let parent_gh_token_before = std::env::var_os("GH_TOKEN");

        let mut cmd = Command::new("git");
        cmd.env("PATH", &path_env);
        let remote_auth =
            prepare_git_remote_auth_in(&store, &env, &mut cmd, &repo, &["push"]).unwrap();
        assert!(remote_auth.applied.is_some());

        // Simulate a conflicting global store helper; scoped -c overrides it only for github.com.
        cmd.current_dir(&repo)
            .arg("-c")
            .arg(format!(
                "credential.helper=store --file={}",
                creds_file.display()
            ))
            .args(&remote_auth.config_args)
            .args(["credential", "fill"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().unwrap();
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().unwrap();
            stdin
                .write_all(b"protocol=https\nhost=github.com\n\n")
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git credential fill failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("password=gho_project_https_secret"));
        assert!(!stdout.contains("wrong-pass"));

        // Parent process environment was never mutated.
        assert_eq!(std::env::var_os("GH_TOKEN"), parent_gh_token_before);
    }

    #[cfg(unix)]
    #[test]
    fn switching_projects_or_updating_store_mid_flight_does_not_leak_to_started_command() {
        let dir = tempfile::tempdir().unwrap();
        let gh = write_fake_gh(
            dir.path(),
            r#"
if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  if [ "$6" = "acct-a" ]; then
    echo "gho_token_for_a"
    exit 0
  fi
  if [ "$6" = "acct-b" ]; then
    echo "gho_token_for_b"
    exit 0
  fi
  exit 1
fi
exit 1
"#,
        );
        let env = GhEnv {
            binary: Some(gh),
            path_env: Some(format!("{}:/bin:/usr/bin", dir.path().display())),
            config_dir: None,
        };
        let proj_a = dir.path().join("proj-a");
        let proj_b = dir.path().join("proj-b");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();

        let store = ProjectAccountStore::new();
        store
            .set(
                &proj_a,
                Some(ProjectGitHubAccount {
                    host: "github.com".into(),
                    user_id: Some(1),
                    login: "acct-a".into(),
                    commit_identity: None,
                }),
            )
            .unwrap();
        store
            .set(
                &proj_b,
                Some(ProjectGitHubAccount {
                    host: "github.com".into(),
                    user_id: Some(2),
                    login: "acct-b".into(),
                    commit_identity: None,
                }),
            )
            .unwrap();

        // Bind a command for Project A before switching or modifying Project A's config.
        let mut cmd_a = Command::new("/usr/bin/env");
        let applied_a = apply_gh_auth_in(&store, &env, &mut cmd_a, &proj_a, None)
            .unwrap()
            .unwrap();
        assert_eq!(applied_a.account.login, "acct-a");

        // Switch active work to Project B and even change Project A in the store.
        let mut cmd_b = Command::new("/usr/bin/env");
        let applied_b = apply_gh_auth_in(&store, &env, &mut cmd_b, &proj_b, None)
            .unwrap()
            .unwrap();
        assert_eq!(applied_b.account.login, "acct-b");
        store.set(&proj_a, None).unwrap();

        // Both already-bound commands still run with the account they started with.
        let out_a = String::from_utf8_lossy(&cmd_a.output().unwrap().stdout).into_owned();
        let out_b = String::from_utf8_lossy(&cmd_b.output().unwrap().stdout).into_owned();
        assert!(out_a.contains("GH_TOKEN=gho_token_for_a"));
        assert!(!out_a.contains("gho_token_for_b"));
        assert!(out_b.contains("GH_TOKEN=gho_token_for_b"));
        assert!(!out_b.contains("gho_token_for_a"));

        // Explicit choice overrides ambient GH_TOKEN; default project preserves ambient/shell env.
        let mut override_cmd = Command::new("/usr/bin/env");
        override_cmd.env("GH_TOKEN", "gho_ambient_shell_token");
        apply_gh_auth_in(&store, &env, &mut override_cmd, &proj_b, None).unwrap();
        let override_out =
            String::from_utf8_lossy(&override_cmd.output().unwrap().stdout).into_owned();
        assert!(override_out.contains("GH_TOKEN=gho_token_for_b"));
        assert!(!override_out.contains("gho_ambient_shell_token"));
    }

    #[cfg(unix)]
    #[test]
    fn commit_identity_uses_profile_name_public_email_noreply_and_login_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let gh = write_fake_gh(
            dir.path(),
            r#"
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  cat <<'EOF'
{"hosts":{
  "github.com":[
    {"state":"success","active":true,"host":"github.com","login":"alice","tokenSource":"keyring","gitProtocol":"https"},
    {"state":"success","active":false,"host":"github.com","login":"bob","tokenSource":"keyring","gitProtocol":"https"}
  ],
  "ghe.corp.invalid":[
    {"state":"success","active":true,"host":"ghe.corp.invalid","login":"corp-dev","tokenSource":"keyring","gitProtocol":"https"}
  ]
}}
EOF
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  case "$6" in
    alice) echo "gho_alice_tok" ;;
    bob) echo "gho_bob_tok" ;;
    corp-dev) echo "gho_corp_tok" ;;
    *) exit 1 ;;
  esac
  exit 0
fi
if [ "$1" = "api" ] && [ "$4" = "user" ]; then
  if [ "${GH_TOKEN:-}" = "gho_alice_tok" ]; then
    echo '{"id":101,"login":"alice","name":"Alice Example","email":"alice@example.invalid"}'
    exit 0
  fi
  if [ "${GH_TOKEN:-}" = "gho_bob_tok" ]; then
    echo '{"id":202,"login":"bob","name":null,"email":null}'
    exit 0
  fi
  if [ "${GH_ENTERPRISE_TOKEN:-}" = "gho_corp_tok" ]; then
    echo '{"id":303,"login":"corp-dev","name":"","email":null}'
    exit 0
  fi
  exit 1
fi
exit 1
"#,
        );
        let env = GhEnv {
            binary: Some(gh),
            path_env: Some(format!("{}:/bin:/usr/bin", dir.path().display())),
            config_dir: None,
        };
        let listed = list_accounts_in(&env, true);
        let alice = listed.accounts.iter().find(|a| a.login == "alice").unwrap();
        let bob = listed.accounts.iter().find(|a| a.login == "bob").unwrap();
        let corp = listed
            .accounts
            .iter()
            .find(|a| a.login == "corp-dev")
            .unwrap();

        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");
        let repo_c = dir.path().join("repo-c");
        for p in [&repo_a, &repo_b, &repo_c] {
            fs::create_dir_all(p).unwrap();
            init_temp_git_repo_with_identity(p, "https://github.com/acme/demo.git", None);
        }

        // Profile name + public email.
        let empty_git_env = GitConfigEnv::isolated_empty();
        let alice_res = alice.resolved_commit_identity();
        let alice_id = CommitIdentity {
            name: alice_res.name.clone(),
            email: alice_res.email.clone().unwrap(),
        };
        assert_eq!(alice_res.email_source, CommitEmailSource::PublicProfile);
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo_a,
                None,
                Some(&alice_id),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(alice_id)
        );
        assert_eq!(
            read_local_commit_identity(&repo_a).unwrap(),
            LocalCommitIdentity {
                name: Some("Alice Example".into()),
                email: Some("alice@example.invalid".into()),
            }
        );

        // Login fallback for name + github.com noreply fallback for email.
        let bob_res = bob.resolved_commit_identity();
        let bob_id = CommitIdentity {
            name: bob_res.name.clone(),
            email: bob_res.email.clone().unwrap(),
        };
        assert_eq!(bob_res.email_source, CommitEmailSource::GitHubNoreply);
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo_b,
                None,
                Some(&bob_id),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(bob_id)
        );
        assert_eq!(
            read_local_commit_identity(&repo_b).unwrap(),
            LocalCommitIdentity {
                name: Some("bob".into()),
                email: Some("202+bob@users.noreply.github.com".into()),
            }
        );

        // Login fallback for blank name + Enterprise noreply fallback for email.
        let corp_res = corp.resolved_commit_identity();
        let corp_id = CommitIdentity {
            name: corp_res.name.clone(),
            email: corp_res.email.clone().unwrap(),
        };
        assert_eq!(corp_res.email_source, CommitEmailSource::EnterpriseNoreply);
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo_c,
                None,
                Some(&corp_id),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(corp_id)
        );
        assert_eq!(
            read_local_commit_identity(&repo_c).unwrap(),
            LocalCommitIdentity {
                name: Some("corp-dev".into()),
                email: Some("303+corp-dev@users.noreply.ghe.corp.invalid".into()),
            }
        );
    }

    #[test]
    fn commit_identity_does_not_overwrite_existing_different_local_identity_without_choice() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_temp_git_repo_with_identity(
            &repo,
            "https://github.com/acme/repo.git",
            Some(("Existing Author", "existing@example.invalid")),
        );

        let account_id = CommitIdentity {
            name: "Personal Dev".into(),
            email: "personal@example.invalid".into(),
        };

        // Without explicit confirmation, the existing local identity is preserved.
        let empty_git_env = GitConfigEnv::isolated_empty();
        let outcome = apply_project_commit_identity_in(
            &empty_git_env,
            &repo,
            None,
            Some(&account_id),
            ExistingIdentityPolicy::KeepExisting,
        )
        .unwrap();
        assert_eq!(
            outcome,
            CommitIdentityOutcome::KeptExisting(LocalCommitIdentity {
                name: Some("Existing Author".into()),
                email: Some("existing@example.invalid".into()),
            })
        );
        assert_eq!(
            read_local_commit_identity(&repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Existing Author".into()),
                email: Some("existing@example.invalid".into()),
            }
        );

        // Explicit choice to use the account's identity replaces it.
        let replaced = apply_project_commit_identity_in(
            &empty_git_env,
            &repo,
            None,
            Some(&account_id),
            ExistingIdentityPolicy::ReplaceExisting,
        )
        .unwrap();
        assert_eq!(replaced, CommitIdentityOutcome::Written(account_id));
        assert_eq!(
            read_local_commit_identity(&repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Personal Dev".into()),
                email: Some("personal@example.invalid".into()),
            }
        );
    }

    #[test]
    fn commit_identity_switches_clears_and_leaves_hand_edited_values_alone() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_temp_git_repo_with_identity(&repo, "https://github.com/acme/repo.git", None);

        let acct_a = CommitIdentity {
            name: "Alice".into(),
            email: "alice@example.invalid".into(),
        };
        let acct_b = CommitIdentity {
            name: "Bob".into(),
            email: "202+bob@users.noreply.github.com".into(),
        };

        // 1. Initial selection writes Account A.
        let empty_git_env = GitConfigEnv::isolated_empty();
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo,
                None,
                Some(&acct_a),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(acct_a.clone())
        );

        // 2. Switching to Account B replaces Account A because local still matches A.
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo,
                Some(&acct_a),
                Some(&acct_b),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(acct_b.clone())
        );
        assert_eq!(
            read_local_commit_identity(&repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Bob".into()),
                email: Some("202+bob@users.noreply.github.com".into()),
            }
        );

        // 3. Clearing removes both repository-local values when they still match B.
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo,
                Some(&acct_b),
                None,
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Removed(acct_b.clone())
        );
        assert!(read_local_commit_identity(&repo).unwrap().is_empty());

        // 4. Select Account A again, then hand-edit user.email in Git directly.
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo,
                None,
                Some(&acct_a),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(acct_a.clone())
        );
        run_isolated_git(
            &repo,
            None,
            &["config", "--local", "user.email", "manual@example.invalid"],
        );
        let hand_edited = LocalCommitIdentity {
            name: Some("Alice".into()),
            email: Some("manual@example.invalid".into()),
        };

        // Switching without explicit replace leaves the hand-edited identity alone.
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo,
                Some(&acct_a),
                Some(&acct_b),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::KeptHandEdited(hand_edited.clone())
        );
        assert_eq!(read_local_commit_identity(&repo).unwrap(), hand_edited);

        // Clearing also leaves the hand-edited identity alone.
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_git_env,
                &repo,
                Some(&acct_a),
                None,
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::KeptHandEdited(hand_edited.clone())
        );
        assert_eq!(read_local_commit_identity(&repo).unwrap(), hand_edited);
    }

    #[test]
    fn real_commits_and_worktree_use_written_identity_while_checkpoints_and_global_config_stay_unchanged(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let global_cfg = dir.path().join("global.gitconfig");
        fs::write(
            &global_cfg,
            "[user]\n\tname = Global Work\n\temail = work@corp.invalid\n",
        )
        .unwrap();
        let global_before = fs::read_to_string(&global_cfg).unwrap();

        // A project with no account selected has no repository-local identity written.
        let default_repo = dir.path().join("default-repo");
        fs::create_dir_all(&default_repo).unwrap();
        init_temp_git_repo_with_identity(
            &default_repo,
            "https://github.com/acme/default.git",
            None,
        );
        assert!(read_local_commit_identity(&default_repo)
            .unwrap()
            .is_empty());

        // Main project repository with signing key & remote to verify they stay untouched.
        let main_repo = dir.path().join("personal-repo");
        fs::create_dir_all(&main_repo).unwrap();
        init_temp_git_repo_with_identity(&main_repo, "https://github.com/personal/app.git", None);
        run_isolated_git(
            &main_repo,
            Some(&global_cfg),
            &["config", "--local", "user.signingkey", "TESTSIGNINGKEY"],
        );

        let linked_wt = dir.path().join("linked-wt");
        run_isolated_git(
            &main_repo,
            Some(&global_cfg),
            &[
                "worktree",
                "add",
                "-b",
                "topic/identity",
                linked_wt.to_str().unwrap(),
            ],
        );

        let personal = CommitIdentity {
            name: "Personal Dev".into(),
            email: "101+personal@users.noreply.github.com".into(),
        };
        assert_eq!(
            apply_project_commit_identity_in(
                &GitConfigEnv::isolated_global(global_cfg.clone()),
                &main_repo,
                None,
                Some(&personal),
                ExistingIdentityPolicy::ReplaceExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(personal)
        );

        // Real commit in main checkout uses the written identity (overriding isolated global config).
        fs::write(main_repo.join("main.txt"), "one\n").unwrap();
        run_isolated_git(&main_repo, Some(&global_cfg), &["add", "main.txt"]);
        run_isolated_git(
            &main_repo,
            Some(&global_cfg),
            &["commit", "-m", "main commit"],
        );
        let main_author = run_isolated_git(
            &main_repo,
            Some(&global_cfg),
            &["log", "-1", "--format=%an <%ae> | %cn <%ce>"],
        );
        assert_eq!(
            main_author,
            "Personal Dev <101+personal@users.noreply.github.com> | Personal Dev <101+personal@users.noreply.github.com>"
        );

        // Real commit in linked worktree shares the same identity.
        fs::write(linked_wt.join("wt.txt"), "two\n").unwrap();
        run_isolated_git(&linked_wt, Some(&global_cfg), &["add", "wt.txt"]);
        run_isolated_git(
            &linked_wt,
            Some(&global_cfg),
            &["commit", "-m", "worktree commit"],
        );
        let wt_author = run_isolated_git(
            &linked_wt,
            Some(&global_cfg),
            &["log", "-1", "--format=%an <%ae> | %cn <%ce>"],
        );
        assert_eq!(
            wt_author,
            "Personal Dev <101+personal@users.noreply.github.com> | Personal Dev <101+personal@users.noreply.github.com>"
        );

        // Worktree GitUsername branch prefix reads the updated user.name.
        assert_eq!(
            crate::worktree::naming::resolve_prefix(
                &crate::worktree::naming::BranchPrefix::GitUsername,
                &main_repo,
            )
            .as_deref(),
            Some("Personal-Dev")
        );

        // Checkpoint commit still carries SOCode <checkpoint@socode.local>.
        let cp_store = crate::checkpoint::Store::new(dir.path().join("checkpoints"));
        cp_store
            .begin_turn("sess1", main_repo.to_str().unwrap(), "turn1")
            .unwrap();
        let refs = run_isolated_git(
            &main_repo,
            Some(&global_cfg),
            &["for-each-ref", "--format=%(refname)", "refs/"],
        );
        let cp_ref = refs
            .lines()
            .find(|r| r.contains("sess1") && r.contains("turn1"))
            .expect("checkpoint turn ref should exist");
        let cp_author = run_isolated_git(
            &main_repo,
            Some(&global_cfg),
            &["log", "-1", "--format=%an <%ae> | %cn <%ce>", cp_ref],
        );
        assert_eq!(
            cp_author,
            "SOCode <checkpoint@socode.local> | SOCode <checkpoint@socode.local>"
        );

        // Global config, signing config, remote URL, and worktreeConfig stay untouched.
        assert_eq!(fs::read_to_string(&global_cfg).unwrap(), global_before);
        assert_eq!(
            run_isolated_git(
                &main_repo,
                Some(&global_cfg),
                &["config", "--local", "user.signingkey"],
            ),
            "TESTSIGNINGKEY"
        );
        assert_eq!(
            run_isolated_git(
                &main_repo,
                Some(&global_cfg),
                &["config", "--local", "commit.gpgsign"],
            ),
            "false"
        );
        assert_eq!(
            run_isolated_git(
                &main_repo,
                Some(&global_cfg),
                &["remote", "get-url", "origin"],
            ),
            "https://github.com/personal/app.git"
        );
        assert_eq!(
            git_read(
                &main_repo,
                &["config", "--local", "extensions.worktreeConfig"]
            ),
            None
        );
    }

    #[test]
    fn legacy_saved_account_without_remembered_identity_loads_without_writing_git_config() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("legacy-repo");
        fs::create_dir_all(&repo).unwrap();
        init_temp_git_repo_with_identity(&repo, "https://github.com/acme/legacy.git", None);

        let legacy: ProjectGitHubAccount =
            serde_json::from_str(r#"{"host":"github.com","userId":101,"login":"legacy-user"}"#)
                .unwrap();
        assert_eq!(legacy.commit_identity, None);

        let store = ProjectAccountStore::new();
        store.set(&repo, Some(legacy)).unwrap();
        assert!(read_local_commit_identity(&repo).unwrap().is_empty());
    }

    #[test]
    fn failed_commit_identity_write_returns_git_error_message() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("locked-repo");
        fs::create_dir_all(&repo).unwrap();
        init_temp_git_repo_with_identity(&repo, "https://github.com/acme/locked.git", None);

        // Hold .git/config.lock so `git config --local` fails with Git's own message.
        let lock_file = repo.join(".git").join("config.lock");
        fs::write(&lock_file, "").unwrap();
        let identity = CommitIdentity {
            name: "Alice".into(),
            email: "alice@example.invalid".into(),
        };
        let err = write_local_commit_identity(&repo, &identity).unwrap_err();
        let lower = err.to_ascii_lowercase();
        assert!(
            lower.contains("lock") || lower.contains("config"),
            "expected Git's lock error message, got: {err}"
        );
        fs::remove_file(&lock_file).unwrap();

        // A non-Git directory also fails with Git's own error message.
        let not_a_repo = dir.path().join("not-a-repo");
        fs::create_dir_all(&not_a_repo).unwrap();
        let err = write_local_commit_identity(&not_a_repo, &identity).unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("git repository")
                || err.to_ascii_lowercase().contains("--local"),
            "expected Git's repository error message, got: {err}"
        );
    }

    #[test]
    fn commit_identity_does_not_silently_replace_inherited_global_or_include_if_identity() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("work-repo");
        fs::create_dir_all(&repo).unwrap();
        init_temp_git_repo_with_identity(&repo, "https://github.com/corp/work-repo.git", None);

        let global_cfg = dir.path().join("global.gitconfig");
        fs::write(
            &global_cfg,
            "[user]\n\tname = Work Dev\n\temail = work@corp.invalid\n",
        )
        .unwrap();
        let global_before = fs::read_to_string(&global_cfg).unwrap();
        let global_env = GitConfigEnv::isolated_global(global_cfg.clone());

        // Effective read identifies the inherited global identity while local remains empty.
        let effective = read_effective_commit_identity_in(&global_env, &repo).unwrap();
        assert_eq!(
            effective,
            EffectiveCommitIdentity {
                identity: LocalCommitIdentity {
                    name: Some("Work Dev".into()),
                    email: Some("work@corp.invalid".into()),
                },
                source: Some(CommitIdentitySource::Inherited),
            }
        );

        let noreply = CommitIdentity {
            name: "Work Dev".into(),
            email: "42+work-dev@users.noreply.github.com".into(),
        };

        // 1. No local identity + different global identity + KeepExisting:
        //    writes nothing locally and reports the kept inherited identity.
        let kept = apply_project_commit_identity_in(
            &global_env,
            &repo,
            None,
            Some(&noreply),
            ExistingIdentityPolicy::KeepExisting,
        )
        .unwrap();
        assert_eq!(
            kept,
            CommitIdentityOutcome::KeptInherited(LocalCommitIdentity {
                name: Some("Work Dev".into()),
                email: Some("work@corp.invalid".into()),
            })
        );
        assert!(read_local_commit_identity(&repo).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&global_cfg).unwrap(), global_before);

        // Because nothing was written locally, later changes to global config still apply.
        fs::write(
            &global_cfg,
            "[user]\n\tname = Work Dev\n\temail = work-new@corp.invalid\n",
        )
        .unwrap();
        assert_eq!(
            read_effective_commit_identity_in(&global_env, &repo).unwrap(),
            EffectiveCommitIdentity {
                identity: LocalCommitIdentity {
                    name: Some("Work Dev".into()),
                    email: Some("work-new@corp.invalid".into()),
                },
                source: Some(CommitIdentitySource::Inherited),
            }
        );

        // 2. Same repo + different global identity + ReplaceExisting:
        //    writes repository-local identity without touching global config.
        let global_updated = fs::read_to_string(&global_cfg).unwrap();
        let replaced = apply_project_commit_identity_in(
            &global_env,
            &repo,
            None,
            Some(&noreply),
            ExistingIdentityPolicy::ReplaceExisting,
        )
        .unwrap();
        assert_eq!(replaced, CommitIdentityOutcome::Written(noreply.clone()));
        assert_eq!(
            read_local_commit_identity(&repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Work Dev".into()),
                email: Some("42+work-dev@users.noreply.github.com".into()),
            }
        );
        assert_eq!(fs::read_to_string(&global_cfg).unwrap(), global_updated);

        // 3. No local identity + global identity equal to account identity:
        //    writes repository-local identity without requiring ReplaceExisting.
        let matching_repo = dir.path().join("matching-repo");
        fs::create_dir_all(&matching_repo).unwrap();
        init_temp_git_repo_with_identity(
            &matching_repo,
            "https://github.com/corp/matching.git",
            None,
        );
        let matching_target = CommitIdentity {
            name: "Work Dev".into(),
            email: "work-new@corp.invalid".into(),
        };
        assert_eq!(
            apply_project_commit_identity_in(
                &global_env,
                &matching_repo,
                None,
                Some(&matching_target),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(matching_target)
        );
        assert_eq!(
            read_local_commit_identity(&matching_repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Work Dev".into()),
                email: Some("work-new@corp.invalid".into()),
            }
        );

        // 4. No local identity and no global/system identity anywhere:
        //    writes repository-local identity as before.
        let empty_repo = dir.path().join("empty-repo");
        fs::create_dir_all(&empty_repo).unwrap();
        init_temp_git_repo_with_identity(&empty_repo, "https://github.com/acme/empty.git", None);
        let empty_env = GitConfigEnv::isolated_empty();
        assert!(read_effective_commit_identity_in(&empty_env, &empty_repo)
            .unwrap()
            .is_empty());
        assert_eq!(
            apply_project_commit_identity_in(
                &empty_env,
                &empty_repo,
                None,
                Some(&noreply),
                ExistingIdentityPolicy::KeepExisting,
            )
            .unwrap(),
            CommitIdentityOutcome::Written(noreply.clone())
        );
        assert_eq!(
            read_local_commit_identity(&empty_repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Work Dev".into()),
                email: Some("42+work-dev@users.noreply.github.com".into()),
            }
        );

        // 5. includeIf in global config resolves against the repository's main checkout
        //    (including when invoked from an external linked worktree).
        let inc_repo = dir.path().join("include-if-repo");
        fs::create_dir_all(&inc_repo).unwrap();
        init_temp_git_repo_with_identity(&inc_repo, "https://github.com/corp/inc.git", None);
        let external_parent = tempfile::tempdir().unwrap();
        let external_wt = external_parent.path().join("external-wt");
        run_isolated_git(
            &inc_repo,
            None,
            &[
                "worktree",
                "add",
                "-b",
                "topic/include-if",
                external_wt.to_str().unwrap(),
            ],
        );
        let inc_override = dir.path().join("work-override.gitconfig");
        fs::write(
            &inc_override,
            "[user]\n\tname = Conditional Work\n\temail = cond@corp.invalid\n",
        )
        .unwrap();
        let canonical_inc = fs::canonicalize(&inc_repo).unwrap();
        let inc_global = dir.path().join("include-if-global.gitconfig");
        fs::write(
            &inc_global,
            format!(
                "[user]\n\tname = Fallback Global\n\temail = fallback@example.invalid\n\
                 [includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
                canonical_inc.to_string_lossy().replace('\\', "/"),
                inc_override.to_string_lossy().replace('\\', "/"),
            ),
        )
        .unwrap();
        let inc_env = GitConfigEnv::isolated_global(inc_global);
        let inc_kept = apply_project_commit_identity_in(
            &inc_env,
            &external_wt,
            None,
            Some(&noreply),
            ExistingIdentityPolicy::KeepExisting,
        )
        .unwrap();
        assert_eq!(
            inc_kept,
            CommitIdentityOutcome::KeptInherited(LocalCommitIdentity {
                name: Some("Conditional Work".into()),
                email: Some("cond@corp.invalid".into()),
            })
        );
        assert!(read_local_commit_identity(&inc_repo).unwrap().is_empty());
    }
}
