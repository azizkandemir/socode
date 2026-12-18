//! Project-scoped "GitHub account" settings dialog, registered as a project
//! settings page (`code_shell::settings`).
//!
//! Stores only the non-secret `ProjectGitHubAccount` reference (`host`,
//! optional numeric `userId`, `login`, and the remembered repository-local
//! `commitIdentity`) in the local workspace settings — never in `.socode/` and
//! never any token. Every `gh` lookup, logout, and `git config --local` call
//! runs off the UI thread on the background executor.

use crate::{
    code_shell::{
        context::{self, Checkout},
        settings::{self as pages, PageContext, PageHost, SettingsPage, page_frame},
    },
    input::{self, Input},
    project_settings::button,
    right_panel::spinner,
    theme::*,
};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    Role, SharedString, Subscription, Task, Window, div, prelude::*, px, rgb,
};
use socode_core::{
    code::{
        run::{RunConfig, RunContext, RunState},
        services::services,
    },
    github_auth::{
        self, AccountList, AccountState, CommitEmailSource, CommitIdentity, CommitIdentityOutcome,
        CommitIdentitySource, EffectiveCommitIdentity, ExistingIdentityPolicy, GitConfigEnv,
        GitHubAccount, ProjectGitHubAccount, ProjectRemoteDiagnostics,
    },
};
use std::{collections::HashMap, path::PathBuf, rc::Rc};

pub(crate) const PAGE: &str = "github-account";
const TAB_GROUP: &str = "GitHub";
const EMERALD: u32 = 0x34d399;
const AMBER: u32 = 0xfbbf24;
const RED: u32 = 0xf87171;

/// Registers the "GitHub account" page in every project's settings menu.
pub(crate) fn register(cx: &mut App) {
    pages::register(
        SettingsPage {
            id: PAGE,
            title: "GitHub account",
            icon: "inbox-github",
            languages: &[],
            build: Rc::new(|page, _, cx| cx.new(|cx| Page::new(page, cx)).into()),
        },
        cx,
    );
}

/// Syncs every project's saved GitHub account choice from the workspace's
/// `project_code_settings` into `socode_core::github_auth`.
pub(crate) fn sync_saved(settings: &HashMap<String, HashMap<String, serde_json::Value>>) {
    let entries = settings.iter().filter_map(|(project, pages)| {
        let value = pages.get(PAGE)?;
        let account = serde_json::from_value::<ProjectGitHubAccount>(value.clone()).ok()?;
        Some((PathBuf::from(project), account))
    });
    github_auth::sync_project_accounts(entries);
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Loaded {
    list: AccountList,
    remotes: ProjectRemoteDiagnostics,
    effective_identity: EffectiveCommitIdentity,
    identity_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IdentityConflict {
    existing: EffectiveCommitIdentity,
    hand_edited: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AccountKey {
    host: String,
    login: String,
}

fn same_account_choice(a: Option<&ProjectGitHubAccount>, b: Option<&ProjectGitHubAccount>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            if !a.host.eq_ignore_ascii_case(&b.host) {
                return false;
            }
            if let (Some(id_a), Some(id_b)) = (a.user_id, b.user_id) {
                return id_a == id_b;
            }
            a.login.eq_ignore_ascii_case(&b.login)
        }
        _ => false,
    }
}

pub(crate) struct Page {
    project: String,
    host: PageHost,
    checkout: Checkout,
    /// Last saved project setting (`None` means "Default (GitHub CLI)").
    saved: Option<ProjectGitHubAccount>,
    /// Current pending choice in the dialog (`None` means "Default (GitHub CLI)").
    pending: Option<ProjectGitHubAccount>,
    /// Editable commit email input for the pending account.
    email_input: Entity<Input>,
    /// Last email programmatically populated into `email_input`.
    last_synced_email: String,
    /// True once the user edits `email_input` for the current pending choice.
    email_edited: bool,
    /// Explicit user decision when the repository already has a different
    /// effective commit identity (local or inherited from Git configuration).
    conflict_choice: ExistingIdentityPolicy,
    /// Injectable Git config lookup environment (production uses default).
    git_config_env: GitConfigEnv,
    /// `None` while the initial background probe is in flight.
    loaded: Option<Loaded>,
    loading: bool,
    saving: bool,
    dropdown_open: bool,
    /// Highlighted row inside the open dropdown (`0` = Default, `1..` = accounts).
    dropdown_focus: usize,
    /// Account awaiting inline confirmation before running `gh auth logout`.
    confirm_disconnect: Option<AccountKey>,
    /// Account currently being disconnected.
    disconnecting: Option<AccountKey>,
    /// True while an interactive `gh auth login` terminal tab is running.
    authenticating: bool,
    /// Actionable status or error notice.
    notice: Option<(bool, SharedString)>,
    focus: FocusHandle,
    probe_task: Option<Task<()>>,
    save_task: Option<Task<()>>,
    action_tasks: Vec<Task<()>>,
    _events: Vec<Subscription>,
}

impl Focusable for Page {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Page {
    fn new(page: PageContext, cx: &mut Context<Self>) -> Self {
        let checkout = context::focused_checkout(cx)
            .filter(|checkout| checkout.project == page.project)
            .unwrap_or_else(|| Checkout {
                project: page.project.clone(),
                folder: page.project.clone(),
            });
        let saved = page
            .value
            .and_then(|value| serde_json::from_value::<ProjectGitHubAccount>(value).ok())
            .and_then(|account| account.normalized().ok());
        let initial_email = saved
            .as_ref()
            .and_then(|account| account.commit_identity.as_ref())
            .map(|id| id.email.clone())
            .unwrap_or_default();
        let email_input = cx.new(|cx| {
            let mut field = Input::field("Commit email", "you@example.com", content(0.35), cx);
            if !initial_email.is_empty() {
                field.set_text(initial_email.clone(), cx);
            }
            field
        });
        let events = vec![
            cx.subscribe(&email_input, |this, _, _: &input::Changed, cx| {
                let current = this.email_input.read(cx).content.to_string();
                if current != this.last_synced_email {
                    this.email_edited = true;
                }
                this.notice = None;
                cx.notify();
            }),
        ];
        let mut this = Self {
            project: page.project,
            host: page.host,
            checkout,
            pending: saved.clone(),
            saved,
            email_input,
            last_synced_email: initial_email,
            email_edited: false,
            conflict_choice: ExistingIdentityPolicy::KeepExisting,
            git_config_env: GitConfigEnv::default(),
            loaded: None,
            loading: false,
            saving: false,
            dropdown_open: false,
            dropdown_focus: 0,
            confirm_disconnect: None,
            disconnecting: None,
            authenticating: false,
            notice: None,
            focus: cx.focus_handle(),
            probe_task: None,
            save_task: None,
            action_tasks: Vec::new(),
            _events: events,
        };
        this.refresh(cx);
        this
    }

    /// Loads `gh` accounts, project remote diagnostics, and effective commit
    /// identity off the UI thread.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        let project = self.project.clone();
        let git_config_env = self.git_config_env.clone();
        let probe = cx.background_executor().spawn(async move {
            let list = github_auth::list_accounts();
            let hosts: Vec<String> = list.accounts.iter().map(|a| a.host.clone()).collect();
            let project_path = PathBuf::from(&project);
            let remotes = github_auth::inspect_project_remotes(&project_path, &hosts);
            let (effective_identity, identity_error) = if remotes.is_git_repo {
                match github_auth::read_effective_commit_identity_in(&git_config_env, &project_path)
                {
                    Ok(identity) => (identity, None),
                    Err(error) => (EffectiveCommitIdentity::default(), Some(error)),
                }
            } else {
                (EffectiveCommitIdentity::default(), None)
            };
            Loaded {
                list,
                remotes,
                effective_identity,
                identity_error,
            }
        });
        self.probe_task = Some(cx.spawn(async move |this, cx| {
            let loaded = probe.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                this.loaded = Some(loaded);
                if !this.email_edited {
                    let default_email = this.default_email_for_pending();
                    this.set_email_text(default_email, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_email_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.last_synced_email = text.clone();
        self.email_edited = false;
        self.email_input
            .update(cx, |field, cx| field.set_text(text, cx));
    }

    fn select_pending(&mut self, selection: Option<ProjectGitHubAccount>, cx: &mut Context<Self>) {
        let normalized = match selection {
            Some(account) => match account.normalized() {
                Ok(account) => Some(account),
                Err(error) => {
                    self.notice = Some((true, error.into()));
                    cx.notify();
                    return;
                }
            },
            None => None,
        };
        self.pending = normalized;
        self.dropdown_open = false;
        self.confirm_disconnect = None;
        self.notice = None;
        self.conflict_choice = ExistingIdentityPolicy::KeepExisting;
        let email = self.default_email_for_pending();
        self.set_email_text(email, cx);
        cx.notify();
    }

    fn accounts(&self) -> &[GitHubAccount] {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.list.accounts.as_slice())
            .unwrap_or(&[])
    }

    /// Finds the live `GitHubAccount` matching `self.pending`, if still in `gh`.
    fn matched_pending(&self) -> Option<&GitHubAccount> {
        let pending = self.pending.as_ref()?;
        self.accounts()
            .iter()
            .find(|account| pending.matches_account(account))
    }

    fn default_email_for_pending(&self) -> String {
        let Some(pending) = self.pending.as_ref() else {
            return String::new();
        };
        if same_account_choice(self.saved.as_ref(), Some(pending))
            && let Some(saved_id) = self
                .saved
                .as_ref()
                .and_then(|saved| saved.commit_identity.as_ref())
        {
            return saved_id.email.clone();
        }
        self.matched_pending()
            .and_then(|account| account.resolved_commit_identity().email)
            .unwrap_or_default()
    }

    fn pending_name_and_source(&self) -> Option<(String, CommitEmailSource)> {
        let pending = self.pending.as_ref()?;
        if let Some(account) = self.matched_pending() {
            let resolved = account.resolved_commit_identity();
            return Some((resolved.name, resolved.email_source));
        }
        if same_account_choice(self.saved.as_ref(), Some(pending))
            && let Some(saved_id) = self
                .saved
                .as_ref()
                .and_then(|saved| saved.commit_identity.as_ref())
        {
            return Some((saved_id.name.clone(), CommitEmailSource::Unavailable));
        }
        Some((pending.login.clone(), CommitEmailSource::Unavailable))
    }

    fn identity_conflict(&self, cx: &App) -> Option<IdentityConflict> {
        self.pending.as_ref()?;
        let loaded = self.loaded.as_ref()?;
        if !loaded.remotes.is_git_repo || loaded.effective_identity.is_empty() {
            return None;
        }
        let remembered = self
            .saved
            .as_ref()
            .and_then(|saved| saved.commit_identity.as_ref());
        if loaded.effective_identity.is_local()
            && remembered.is_some_and(|prev| loaded.effective_identity.matches(prev))
        {
            return None;
        }
        if let Some((name, _)) = self.pending_name_and_source() {
            let email = self.email_input.read(cx).content.trim().to_owned();
            if !email.is_empty()
                && loaded
                    .effective_identity
                    .matches(&CommitIdentity { name, email })
            {
                return None;
            }
        }
        Some(IdentityConflict {
            hand_edited: loaded.effective_identity.is_local() && remembered.is_some(),
            existing: loaded.effective_identity.clone(),
        })
    }

    fn has_unsaved_changes(&self, cx: &App) -> bool {
        if !same_account_choice(self.saved.as_ref(), self.pending.as_ref()) {
            return true;
        }
        let Some(saved) = self.saved.as_ref() else {
            return false;
        };
        if self.identity_conflict(cx).is_some() {
            return self.conflict_choice == ExistingIdentityPolicy::ReplaceExisting;
        }
        match &saved.commit_identity {
            None => self
                .loaded
                .as_ref()
                .is_some_and(|loaded| loaded.remotes.is_git_repo),
            Some(saved_id) => {
                let name = self
                    .pending_name_and_source()
                    .map(|(name, _)| name)
                    .unwrap_or_else(|| saved_id.name.clone());
                let email = self.email_input.read(cx).content.trim();
                name != saved_id.name || email != saved_id.email
            }
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.loading {
            return;
        }
        let is_git_repo = self
            .loaded
            .as_ref()
            .map(|loaded| loaded.remotes.is_git_repo)
            .unwrap_or(true);
        let previous_remembered = self
            .saved
            .as_ref()
            .and_then(|saved| saved.commit_identity.clone());
        let conflict = self.identity_conflict(cx);
        let keep_existing_conflict =
            conflict.is_some() && self.conflict_choice == ExistingIdentityPolicy::KeepExisting;
        let conflict_was_hand_edited = conflict.as_ref().is_some_and(|c| c.hand_edited);

        let (pending_account, desired_identity, policy) = match &self.pending {
            None => (None, None, ExistingIdentityPolicy::KeepExisting),
            Some(selection) => {
                let normalized_account = match selection.clone().normalized() {
                    Ok(account) => account,
                    Err(error) => {
                        self.notice = Some((true, error.into()));
                        cx.notify();
                        return;
                    }
                };
                if !is_git_repo || keep_existing_conflict {
                    (
                        Some(normalized_account),
                        None,
                        ExistingIdentityPolicy::KeepExisting,
                    )
                } else {
                    let name = self
                        .pending_name_and_source()
                        .map(|(name, _)| name)
                        .unwrap_or_else(|| normalized_account.login.clone());
                    let email = self.email_input.read(cx).content.trim().to_owned();
                    let identity = match (CommitIdentity { name, email }).normalized() {
                        Ok(identity) => identity,
                        Err(error) => {
                            self.notice = Some((true, error.into()));
                            cx.notify();
                            return;
                        }
                    };
                    (
                        Some(normalized_account),
                        Some(identity),
                        self.conflict_choice,
                    )
                }
            }
        };

        self.saving = true;
        self.dropdown_open = false;
        self.notice = None;
        cx.notify();

        let project = self.project.clone();
        let git_config_env = self.git_config_env.clone();
        let bg = cx.background_executor().spawn(async move {
            let project_path = PathBuf::from(&project);
            let apply_result = if !is_git_repo {
                Ok(CommitIdentityOutcome::Unchanged)
            } else if keep_existing_conflict {
                github_auth::read_effective_commit_identity_in(&git_config_env, &project_path).map(
                    |effective| match effective.source {
                        Some(CommitIdentitySource::Local) if conflict_was_hand_edited => {
                            CommitIdentityOutcome::KeptHandEdited(effective.identity)
                        }
                        Some(CommitIdentitySource::Local) => {
                            CommitIdentityOutcome::KeptExisting(effective.identity)
                        }
                        Some(CommitIdentitySource::Inherited) => {
                            CommitIdentityOutcome::KeptInherited(effective.identity)
                        }
                        None => CommitIdentityOutcome::Unchanged,
                    },
                )
            } else {
                github_auth::apply_project_commit_identity_in(
                    &git_config_env,
                    &project_path,
                    previous_remembered.as_ref(),
                    desired_identity.as_ref(),
                    policy,
                )
            };
            let refreshed_identity = if is_git_repo {
                github_auth::read_effective_commit_identity_in(&git_config_env, &project_path)
            } else {
                Ok(EffectiveCommitIdentity::default())
            };
            (apply_result, refreshed_identity)
        });

        self.save_task = Some(cx.spawn_in(window, async move |this, cx| {
            let (apply_result, refreshed_identity) = bg.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                if let Some(loaded) = this.loaded.as_mut() {
                    match refreshed_identity {
                        Ok(effective) => {
                            loaded.effective_identity = effective;
                            loaded.identity_error = None;
                        }
                        Err(error) => {
                            loaded.identity_error = Some(error);
                        }
                    }
                }
                match apply_result {
                    Err(error) => {
                        this.notice = Some((true, error.into()));
                    }
                    Ok(outcome) => {
                        let to_save = pending_account.map(|mut account| {
                            account.commit_identity = match &outcome {
                                CommitIdentityOutcome::Written(id) => Some(id.clone()),
                                _ => None,
                            };
                            account
                        });
                        let value = to_save
                            .as_ref()
                            .and_then(|account| serde_json::to_value(account).ok());
                        this.saved = to_save.clone();
                        this.pending = to_save;
                        this.conflict_choice = ExistingIdentityPolicy::KeepExisting;
                        if let CommitIdentityOutcome::Written(id) = &outcome {
                            this.set_email_text(id.email.clone(), cx);
                        } else if this.pending.is_none() {
                            this.set_email_text(String::new(), cx);
                        }
                        this.host.save(value, window, cx);
                        this.notice = Some((
                            false,
                            match outcome {
                                CommitIdentityOutcome::Written(id) => format!(
                                    "Saved. Repository commit identity set to {} <{}>.",
                                    id.name, id.email
                                )
                                .into(),
                                CommitIdentityOutcome::Removed(_) => {
                                    "Saved. Removed repository-local commit identity.".into()
                                }
                                CommitIdentityOutcome::KeptHandEdited(existing) => format!(
                                    "Saved. Left the repository's hand-edited commit identity ({}) unchanged.",
                                    existing.display_summary()
                                )
                                .into(),
                                CommitIdentityOutcome::KeptExisting(existing) => format!(
                                    "Saved. Kept the existing repository commit identity ({}).",
                                    existing.display_summary()
                                )
                                .into(),
                                CommitIdentityOutcome::KeptInherited(existing) => format!(
                                    "Saved. Kept the current Git commit identity ({}).",
                                    existing.display_inherited_summary()
                                )
                                .into(),
                                CommitIdentityOutcome::Unchanged => "Saved.".into(),
                            },
                        ));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn toggle_dropdown(&mut self, cx: &mut Context<Self>) {
        self.dropdown_open = !self.dropdown_open;
        if self.dropdown_open {
            self.dropdown_focus = self
                .pending
                .as_ref()
                .and_then(|selected| {
                    self.accounts()
                        .iter()
                        .position(|account| selected.matches_account(account))
                        .map(|ix| ix + 1)
                })
                .unwrap_or(0);
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dropdown_open {
            return;
        }
        let total = 1 + self.accounts().len();
        match event.keystroke.key.as_str() {
            "down" => {
                self.dropdown_focus = (self.dropdown_focus + 1) % total;
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
            }
            "up" => {
                self.dropdown_focus = if self.dropdown_focus == 0 {
                    total - 1
                } else {
                    self.dropdown_focus - 1
                };
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
            }
            "enter" | "space" => {
                let picked = if self.dropdown_focus == 0 {
                    None
                } else {
                    self.accounts()
                        .get(self.dropdown_focus - 1)
                        .map(GitHubAccount::reference)
                };
                self.select_pending(picked, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            "escape" => {
                self.dropdown_open = false;
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
            }
            _ => {}
        }
    }

    /// Launches `gh auth login` (optionally scoped to `host`) in a dock
    /// terminal tab, and refreshes the account list once it finishes.
    fn start_login(&mut self, host: Option<String>, cx: &mut Context<Self>) {
        if self.authenticating {
            return;
        }
        let args = match github_auth::login_args(host.as_deref()) {
            Ok(args) => args,
            Err(error) => {
                self.notice = Some((true, error.into()));
                cx.notify();
                return;
            }
        };
        let command = std::iter::once("gh".to_owned())
            .chain(args)
            .collect::<Vec<_>>()
            .join(" ");
        let label = match host.as_deref() {
            Some(host) if !host.is_empty() => format!("Sign in ({host})"),
            _ => "Sign in".to_owned(),
        };
        let id = format!("github-auth:login:{}", host.as_deref().unwrap_or("default"));
        let config = RunConfig {
            id,
            name: label,
            command,
            ..RunConfig::default()
        };
        let checkout = self.checkout.clone();
        self.authenticating = true;
        self.notice = Some((
            false,
            "Opened `gh auth login` in a terminal tab. Finish signing in there; accounts will refresh automatically.".into(),
        ));
        cx.notify();
        self.action_tasks.retain(|task| !task.is_ready());
        self.action_tasks.push(cx.spawn(async move |this, cx| {
            let outcome = cx.update(|cx| {
                let context = RunContext::new(&checkout.folder, &checkout.project);
                crate::run_ui::start_for_plugin(
                    TAB_GROUP.into(),
                    config,
                    context,
                    checkout,
                    true,
                    cx,
                )
            });
            let error = match outcome.recv().await {
                Ok(Ok(id)) => {
                    let events = services().runs().subscribe();
                    loop {
                        match services().runs().get(id).map(|info| info.state) {
                            Some(RunState::Running) => {
                                if events.recv().await.is_err() {
                                    break None;
                                }
                            }
                            Some(RunState::Exited(Some(0))) => break None,
                            Some(RunState::Exited(Some(code))) => {
                                break Some(format!(
                                    "`gh auth login` exited with code {code}. Check the terminal tab for details."
                                ));
                            }
                            Some(RunState::Stopped) => {
                                break Some("GitHub sign-in was stopped.".into());
                            }
                            _ => break None,
                        }
                    }
                }
                Ok(Err(why)) => Some(why),
                Err(_) => Some("Could not open a terminal tab for `gh auth login`.".into()),
            };
            let _ = this.update(cx, |this, cx| {
                this.authenticating = false;
                this.notice = error.map(|msg| (true, msg.into()));
                this.refresh(cx);
            });
        }));
    }

    fn disconnect_account(&mut self, host: String, login: String, cx: &mut Context<Self>) {
        let key = AccountKey {
            host: host.clone(),
            login: login.clone(),
        };
        if self.disconnecting.is_some() {
            return;
        }
        self.confirm_disconnect = None;
        self.disconnecting = Some(key);
        self.notice = None;
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { github_auth::logout_account(&host, &login) });
        self.action_tasks.retain(|task| !task.is_ready());
        self.action_tasks.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.disconnecting = None;
                match result {
                    Ok(()) => {
                        this.notice = Some((
                            false,
                            "Disconnected account from the GitHub CLI. Other accounts were not affected.".into(),
                        ));
                        this.refresh(cx);
                    }
                    Err(error) => {
                        this.notice = Some((true, error.into()));
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn status_badge(state: AccountState) -> gpui::Div {
        let (dot_color, text_color) = match state {
            AccountState::SignedIn => (rgb(EMERALD), rgb(EMERALD)),
            AccountState::ExpiredOrRevoked => (rgb(AMBER), rgb(AMBER)),
            AccountState::Error => (rgb(RED), rgb(RED)),
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(11.))
            .text_color(text_color)
            .child(div().size(px(6.)).rounded_full().bg(dot_color))
            .child(state.label())
    }

    fn banner(tone: u32, text: impl Into<SharedString>, actions: Vec<AnyElement>) -> gpui::Div {
        div()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(content(0.1))
            .bg(content(0.04))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        icon("alert-circle", 14.)
                            .mt(px(1.))
                            .flex_shrink_0()
                            .text_color(rgb(tone)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(content(0.85))
                            .child(text.into()),
                    ),
            )
            .when(!actions.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl(px(22.))
                        .children(actions),
                )
            })
    }

    fn selector_section(&self, cx: &mut Context<Self>) -> gpui::Div {
        let matched = self.matched_pending();
        let trigger_label: String = match &self.pending {
            None => "Default (GitHub CLI)".into(),
            Some(selected) => selected.display_label(),
        };
        let trigger_status: Option<AnyElement> = match (&self.pending, matched, &self.loaded) {
            (None, _, _) => None,
            (Some(_), Some(account), _) => {
                Some(Self::status_badge(account.state).into_any_element())
            }
            (Some(_), None, Some(_)) => Some(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(11.))
                    .text_color(rgb(RED))
                    .child(div().size(px(6.)).rounded_full().bg(rgb(RED)))
                    .child("Not signed in")
                    .into_any_element(),
            ),
            (Some(_), None, None) => Some(
                div()
                    .text_size(px(11.))
                    .text_color(content(0.5))
                    .child("Checking…")
                    .into_any_element(),
            ),
        };

        let mut section = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(72.))
                        .flex_shrink_0()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(content(0.75))
                        .child("Account"),
                )
                .child(
                    div()
                        .id("github-account-picker")
                        .debug_selector(|| "github-account-picker".into())
                        .role(Role::Button)
                        .aria_label(SharedString::from(format!(
                            "Project GitHub account: {trigger_label}"
                        )))
                        .aria_expanded(self.dropdown_open)
                        .flex_1()
                        .min_w_0()
                        .h(px(32.))
                        .px_3()
                        .rounded_md()
                        .border_1()
                        .border_color(content(if self.dropdown_open { 0.24 } else { 0.12 }))
                        .bg(content(0.05))
                        .hover(|s| s.bg(content(0.09)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon("inbox-github", 14.).text_color(content(0.75)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(content(0.95))
                                .child(trigger_label),
                        )
                        .when_some(trigger_status, |d, badge| d.child(badge))
                        .child(icon("chevron-down", 12.).text_color(content(0.5)))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_dropdown(cx))),
                )
                .child(
                    div()
                        .id("github-account-refresh")
                        .debug_selector(|| "github-account-refresh".into())
                        .role(Role::Button)
                        .aria_label("Refresh GitHub accounts")
                        .size(px(32.))
                        .flex_shrink_0()
                        .rounded_md()
                        .border_1()
                        .border_color(content(0.1))
                        .bg(content(0.05))
                        .hover(|s| s.bg(content(0.1)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(tip("Refresh GitHub accounts"))
                        .child(if self.loading {
                            spinner("github-account-spin", "loader", 13.).into_any_element()
                        } else {
                            icon("refresh-cw", 13.)
                                .text_color(content(0.75))
                                .into_any_element()
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            if !this.loading {
                                this.refresh(cx);
                            }
                        })),
                ),
        );

        if self.dropdown_open {
            let default_selected = self.pending.is_none();
            let mut options = Vec::new();
            options.push(
                div()
                    .id("github-account-opt-default")
                    .debug_selector(|| "github-account-opt-default".into())
                    .role(Role::Button)
                    .px_3()
                    .py_2()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(self.dropdown_focus == 0, |d| d.bg(content(0.1)))
                    .hover(|s| s.bg(content(0.08)))
                    .child(
                        div()
                            .w(px(14.))
                            .flex_shrink_0()
                            .when(default_selected, |d| {
                                d.child(icon("check", 13.).text_color(content(0.9)))
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(content(0.95))
                                    .child("Default (GitHub CLI)"),
                            )
                            .child(
                                div().text_size(px(11.)).text_color(content(0.5)).child(
                                    "Uses the active GitHub CLI account or shell environment",
                                ),
                            ),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.select_pending(None, cx)))
                    .into_any_element(),
            );
            for (ix, account) in self.accounts().iter().enumerate() {
                let row_ix = ix + 1;
                let is_selected = self
                    .pending
                    .as_ref()
                    .is_some_and(|sel| sel.matches_account(account));
                let reference = account.reference();
                let login = format!("@{}", account.login);
                let host = account.host.clone();
                let active_tag = account.active;
                let state = account.state;
                options.push(
                    div()
                        .id(("github-account-opt", ix))
                        .debug_selector(move || format!("github-account-opt-{ix}"))
                        .role(Role::Button)
                        .px_3()
                        .py_2()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(self.dropdown_focus == row_ix, |d| d.bg(content(0.1)))
                        .hover(|s| s.bg(content(0.08)))
                        .child(div().w(px(14.)).flex_shrink_0().when(is_selected, |d| {
                            d.child(icon("check", 13.).text_color(content(0.9)))
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(content(0.95))
                                        .child(login),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(content(0.5))
                                        .child(host),
                                )
                                .when(active_tag, |d| {
                                    d.child(
                                        div()
                                            .px(px(5.))
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(content(0.08))
                                            .text_size(px(10.))
                                            .text_color(content(0.6))
                                            .child("CLI default"),
                                    )
                                }),
                        )
                        .child(Self::status_badge(state))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_pending(Some(reference.clone()), cx)
                        }))
                        .into_any_element(),
                );
            }
            section = section.child(
                div().pl(px(80.)).child(
                    div()
                        .p_1()
                        .rounded_md()
                        .border_1()
                        .border_color(content(0.12))
                        .bg(content(0.04))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .children(options),
                ),
            );
        }

        // Action buttons: Add account / Reset to default.
        let has_override = self.pending.is_some();
        section = section.child(
            div()
                .pl(px(80.))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    button(
                        "github-account-add",
                        if self.authenticating {
                            "Signing in…"
                        } else {
                            "Add account"
                        },
                    )
                    .when(!self.authenticating, |d| {
                        d.on_click(cx.listener(|this, _, _, cx| this.start_login(None, cx)))
                    }),
                )
                .child(div().flex_1())
                .when(has_override, |d| {
                    d.child(
                        button("github-account-reset", "Reset to default")
                            .on_click(cx.listener(|this, _, _, cx| this.select_pending(None, cx))),
                    )
                }),
        );
        section
    }

    fn identity_choice_row(
        id: &'static str,
        title: &'static str,
        detail: String,
        selected: bool,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .role(Role::Button)
            .aria_label(SharedString::from(format!("{title}: {detail}")))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(5.))
            .border_1()
            .border_color(content(if selected { 0.24 } else { 0.08 }))
            .bg(content(if selected { 0.08 } else { 0.02 }))
            .hover(|s| s.bg(content(0.07)))
            .cursor_pointer()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .mt(px(2.))
                    .size(px(12.))
                    .flex_shrink_0()
                    .rounded_full()
                    .border_1()
                    .border_color(content(if selected { 0.75 } else { 0.3 }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(selected, |d| {
                        d.child(div().size(px(6.)).rounded_full().bg(content(0.9)))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(content(0.92))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(content(0.55))
                            .truncate()
                            .child(detail),
                    ),
            )
    }

    fn commit_identity_section(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut container = div().flex().flex_col().gap_1().child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(content(0.55))
                .child("Commit identity"),
        );

        let card = || {
            div()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(content(0.08))
                .bg(content(0.03))
                .flex()
                .flex_col()
                .gap_2()
        };

        let Some(loaded) = &self.loaded else {
            return container.child(
                card().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(12.))
                        .text_color(content(0.5))
                        .child(spinner("github-identity-loading", "loader", 13.))
                        .child("Reading repository Git configuration…"),
                ),
            );
        };

        if !loaded.remotes.is_git_repo {
            return container.child(
                card().child(
                    div()
                        .text_size(px(12.))
                        .text_color(content(0.55))
                        .child("This project folder is not a Git repository; no commit identity will be written."),
                ),
            );
        }

        let mut content_box = card();
        if let Some(error) = &loaded.identity_error {
            content_box = content_box.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(RED))
                    .child(format!("Could not read Git commit identity: {error}")),
            );
        }

        let remembered = self
            .saved
            .as_ref()
            .and_then(|saved| saved.commit_identity.as_ref());
        let local_identity = loaded.effective_identity.local_identity();

        let Some(_) = &self.pending else {
            let message: String = if let Some(prev) = remembered {
                if local_identity.matches(prev) {
                    format!(
                        "Saving will remove repository-local user.name and user.email ({} <{}>) and use Git's default identity.",
                        prev.name, prev.email
                    )
                } else if !local_identity.is_empty() {
                    format!(
                        "This repository's local commit identity ({}) was changed outside SOCode and will be left alone.",
                        local_identity.display_summary()
                    )
                } else {
                    "Uses Git's default commit identity. Nothing is written to repository config."
                        .into()
                }
            } else if !local_identity.is_empty() {
                format!(
                    "Existing repository-local commit identity ({}) will be left alone.",
                    local_identity.display_summary()
                )
            } else {
                "Uses Git's default commit identity. Nothing is written to repository config."
                    .into()
            };
            content_box = content_box.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(content(0.75))
                    .child(message),
            );
            return container.child(content_box);
        };

        let (name, email_source) = self
            .pending_name_and_source()
            .unwrap_or_else(|| (String::new(), CommitEmailSource::Unavailable));
        let current_email = self.email_input.read(cx).content.trim().to_owned();

        if let Some(conflict) = self.identity_conflict(cx) {
            let (heading, keep_title) = if conflict.existing.is_inherited() {
                (
                    "Commits in this repository currently use your global Git identity. Choose which identity to use:",
                    "Keep current identity",
                )
            } else if conflict.hand_edited {
                (
                    "This repository's local commit identity was changed outside SOCode. Choose which identity to keep:",
                    "Keep existing repository identity",
                )
            } else {
                (
                    "This repository already has a different local commit identity. Choose which identity to keep:",
                    "Keep existing repository identity",
                )
            };
            let account_summary = if current_email.is_empty() {
                format!("{name} (enter an email below)")
            } else {
                format!("{name} <{current_email}>")
            };
            content_box = content_box
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(
                            icon("alert-circle", 14.)
                                .mt(px(1.))
                                .flex_shrink_0()
                                .text_color(rgb(AMBER)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(content(0.85))
                                .child(heading),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            Self::identity_choice_row(
                                "github-identity-keep-existing",
                                keep_title,
                                conflict.existing.display_summary(),
                                self.conflict_choice == ExistingIdentityPolicy::KeepExisting,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.conflict_choice = ExistingIdentityPolicy::KeepExisting;
                                cx.notify();
                            })),
                        )
                        .child(
                            Self::identity_choice_row(
                                "github-identity-use-account",
                                "Use account identity",
                                account_summary,
                                self.conflict_choice == ExistingIdentityPolicy::ReplaceExisting,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.conflict_choice = ExistingIdentityPolicy::ReplaceExisting;
                                cx.notify();
                            })),
                        ),
                );
        }

        let name_row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(56.))
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(content(0.7))
                    .child("Name"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(content(0.95))
                    .child(name),
            );

        let email_row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(56.))
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(content(0.7))
                    .child("Email"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(30.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(content(0.12))
                    .bg(content(0.04))
                    .child(div().flex_1().min_w_0().child(self.email_input.clone())),
            );

        let email_hint: Option<&'static str> = if !self.email_edited {
            match email_source {
                CommitEmailSource::EnterpriseNoreply => Some(
                    "Derived noreply address for this GitHub Enterprise host — check that it matches your server, or edit it above.",
                ),
                CommitEmailSource::GitHubNoreply => Some(
                    "GitHub noreply address (profile email is private). Edit above to use another verified email.",
                ),
                CommitEmailSource::Unavailable if current_email.is_empty() => Some(
                    "No public email or user ID was returned by GitHub. Enter the email address to use for commits.",
                ),
                _ => None,
            }
        } else {
            None
        };

        content_box =
            content_box
                .child(name_row)
                .child(email_row)
                .when_some(email_hint, |d, text| {
                    d.child(
                        div()
                            .pl(px(64.))
                            .text_size(px(11.))
                            .line_height(px(16.))
                            .text_color(if email_source == CommitEmailSource::EnterpriseNoreply {
                                gpui::Hsla::from(rgb(AMBER))
                            } else {
                                content(0.5)
                            })
                            .child(text),
                    )
                });

        container = container.child(content_box);
        container
    }

    fn diagnostic_banners(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut banners = Vec::new();
        let Some(loaded) = &self.loaded else {
            return banners;
        };
        if !loaded.list.gh_installed {
            banners.push(
                Self::banner(
                    RED,
                    "GitHub CLI (`gh`) is not installed. Install it from cli.github.com and refresh.",
                    vec![
                        button("github-install-guide", "Installation guide")
                            .on_click(|_, _, cx| cx.open_url("https://cli.github.com/"))
                            .into_any_element(),
                    ],
                )
                .into_any_element(),
            );
            return banners;
        }
        if let Some(error) = &loaded.list.error {
            banners.push(Self::banner(RED, error.clone(), Vec::new()).into_any_element());
        }

        if let Some(selected) = &self.pending {
            match self.matched_pending() {
                None => {
                    let host = selected.host.clone();
                    banners.push(
                        Self::banner(
                            RED,
                            format!(
                                "Selected account {} is not signed in to the GitHub CLI. \
                                 SOCode will not fall back to another account for this project.",
                                selected.display_label()
                            ),
                            vec![
                                button("github-reauth-missing", "Reauthenticate")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_login(Some(host.clone()), cx)
                                    }))
                                    .into_any_element(),
                                button("github-reset-missing", "Reset to default")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.select_pending(None, cx)),
                                    )
                                    .into_any_element(),
                            ],
                        )
                        .into_any_element(),
                    );
                }
                Some(account) if !account.state.is_signed_in() => {
                    let host = account.host.clone();
                    let detail = account
                        .error
                        .as_deref()
                        .map(|e| format!(" ({e})"))
                        .unwrap_or_default();
                    banners.push(
                        Self::banner(
                            AMBER,
                            format!(
                                "Selected account {} needs reauthentication{detail}. \
                                 SOCode will not fall back to another account for this project.",
                                selected.display_label()
                            ),
                            vec![
                                button("github-reauth-expired", "Reauthenticate")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_login(Some(host.clone()), cx)
                                    }))
                                    .into_any_element(),
                                button("github-reset-expired", "Reset to default")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.select_pending(None, cx)),
                                    )
                                    .into_any_element(),
                            ],
                        )
                        .into_any_element(),
                    );
                }
                Some(_) => {}
            }

            if let Some(remote_host) = loaded.remotes.host_mismatch(selected) {
                banners.push(
                    Self::banner(
                        AMBER,
                        format!(
                            "This repository's GitHub remote uses {remote_host}, while the selected \
                             account is for {}.",
                            selected.host
                        ),
                        Vec::new(),
                    )
                    .into_any_element(),
                );
            }
        }

        let ssh_remotes = loaded.remotes.ssh_github_remotes();
        if !ssh_remotes.is_empty() {
            let names: Vec<&str> = ssh_remotes.iter().map(|r| r.name.as_str()).collect();
            banners.push(
                Self::banner(
                    AMBER,
                    format!(
                        "SSH remote detected ({}). SSH keys decide Git fetch, pull and push \
                         identity; selecting a GitHub account here does not change SSH \
                         authentication and applies to GitHub CLI, API operations and local commit identity.",
                        names.join(", ")
                    ),
                    Vec::new(),
                )
                .into_any_element(),
            );
        }

        let non_gh_https = loaded.remotes.non_gh_https_github_remotes();
        if !non_gh_https.is_empty() && self.pending.is_some() {
            banners.push(
                Self::banner(
                    AMBER,
                    "Your Git HTTPS credential helper is not set to GitHub CLI. For this project's \
                     HTTPS Git operations, SOCode scopes `gh auth git-credential` to each command \
                     without modifying your Git credential configuration.",
                    Vec::new(),
                )
                .into_any_element(),
            );
        }

        banners
    }

    fn accounts_section(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut container = div().flex().flex_col().gap_1().child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(content(0.55))
                .child("GitHub CLI accounts"),
        );

        let Some(loaded) = &self.loaded else {
            return container.child(
                div()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(12.))
                    .text_color(content(0.5))
                    .child(spinner("github-accounts-loading", "loader", 13.))
                    .child("Checking GitHub CLI accounts…"),
            );
        };

        if loaded.list.accounts.is_empty() {
            return container.child(
                div()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(content(0.08))
                    .bg(content(0.03))
                    .text_size(px(12.))
                    .text_color(content(0.55))
                    .child("No GitHub accounts are signed in to the GitHub CLI yet. Use Add account to run `gh auth login`."),
            );
        }

        let rows: Vec<AnyElement> = loaded
            .list
            .accounts
            .iter()
            .enumerate()
            .map(|(ix, account)| {
                let key = AccountKey {
                    host: account.host.clone(),
                    login: account.login.clone(),
                };
                let is_saved = self
                    .saved
                    .as_ref()
                    .is_some_and(|sel| sel.matches_account(account));
                let is_pending = self
                    .pending
                    .as_ref()
                    .is_some_and(|sel| sel.matches_account(account));
                let confirming = self.confirm_disconnect.as_ref() == Some(&key);
                let disconnecting = self.disconnecting.as_ref() == Some(&key);
                let reference = account.reference();
                let host_for_reauth = account.host.clone();
                let host_for_logout = account.host.clone();
                let login_for_logout = account.login.clone();
                let key_for_confirm = key.clone();

                let mut row_actions: Vec<AnyElement> = Vec::new();
                if confirming {
                    row_actions.push(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(AMBER))
                            .child("Disconnect?")
                            .into_any_element(),
                    );
                    row_actions.push(
                        button(("github-logout-confirm", ix), "Confirm")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.disconnect_account(
                                    host_for_logout.clone(),
                                    login_for_logout.clone(),
                                    cx,
                                )
                            }))
                            .into_any_element(),
                    );
                    row_actions.push(
                        button(("github-logout-cancel", ix), "Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_disconnect = None;
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                } else if disconnecting {
                    row_actions.push(
                        div()
                            .text_size(px(11.))
                            .text_color(content(0.5))
                            .child("Disconnecting…")
                            .into_any_element(),
                    );
                } else {
                    if !account.state.is_signed_in() {
                        row_actions.push(
                            button(("github-acct-reauth", ix), "Reauthenticate")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.start_login(Some(host_for_reauth.clone()), cx)
                                }))
                                .into_any_element(),
                        );
                    } else if !is_pending {
                        row_actions.push(
                            button(("github-acct-use", ix), "Use")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select_pending(Some(reference.clone()), cx)
                                }))
                                .into_any_element(),
                        );
                    }
                    row_actions.push(
                        div()
                            .id(("github-acct-disconnect", ix))
                            .debug_selector(move || format!("github-acct-disconnect-{ix}"))
                            .role(Role::Button)
                            .aria_label(SharedString::from(format!(
                                "Disconnect @{} ({})",
                                account.login, account.host
                            )))
                            .size(px(24.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(content(0.1)))
                            .tooltip(tip(format!(
                                "Disconnect @{} ({}) from GitHub CLI",
                                account.login, account.host
                            )))
                            .child(icon("logout-01", 13.).text_color(content(0.6)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_disconnect = Some(key_for_confirm.clone());
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }

                div()
                    .px_3()
                    .py_2()
                    .when(ix > 0, |d| d.border_t_1().border_color(content(0.06)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(content(0.95))
                                            .child(format!("@{}", account.login)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(content(0.5))
                                            .child(account.host.clone()),
                                    )
                                    .when(is_saved, |d| {
                                        d.child(
                                            div()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(content(0.12))
                                                .text_size(px(10.))
                                                .text_color(content(0.85))
                                                .child("Project"),
                                        )
                                    })
                                    .when(is_pending && !is_saved, |d| {
                                        d.child(
                                            div()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(content(0.12))
                                                .text_size(px(10.))
                                                .text_color(rgb(AMBER))
                                                .child("Pending"),
                                        )
                                    })
                                    .when(account.active, |d| {
                                        d.child(
                                            div()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(content(0.07))
                                                .text_size(px(10.))
                                                .text_color(content(0.55))
                                                .child("CLI default"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(Self::status_badge(account.state))
                                    .when_some(account.error.clone(), |d, err| {
                                        d.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(content(0.45))
                                                .child(err),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(row_actions),
                    )
                    .into_any_element()
            })
            .collect();

        container = container.child(
            div()
                .rounded_md()
                .border_1()
                .border_color(content(0.08))
                .bg(content(0.03))
                .flex()
                .flex_col()
                .children(rows),
        );
        container
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hint = |text: &'static str| {
            div()
                .text_size(px(11.))
                .line_height(px(16.5))
                .text_color(content(0.5))
                .child(text)
        };

        let body = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .gap_3()
            .child(hint(
                "Account used for GitHub operations and Git commit identity in this project.",
            ))
            .child(self.selector_section(cx))
            .child(self.commit_identity_section(cx))
            .children(self.diagnostic_banners(cx))
            .child(self.accounts_section(cx));

        let unsaved = self.has_unsaved_changes(cx);
        let save_disabled = self.saving || self.loading;
        let save_button = button(
            "github-account-save",
            if self.saving { "Saving…" } else { "Save" },
        )
        .when(unsaved && !save_disabled, |d| {
            d.bg(content(0.12))
                .border_color(content(0.24))
                .text_color(content(0.95))
        })
        .when(save_disabled, |d| d.opacity(0.5))
        .when(!save_disabled, |d| {
            d.cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))
        });

        let footer = div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when_some(self.notice.clone(), |d, (is_error, message)| {
                        d.child(
                            div()
                                .text_size(px(12.))
                                .text_color(if is_error {
                                    gpui::Hsla::from(rgb(RED))
                                } else {
                                    content(0.85)
                                })
                                .child(message),
                        )
                    })
                    .child(hint(
                        "Saving an account sets repository-local user.name and user.email (shared by linked worktrees). Checkpoint commits keep SOCode <checkpoint@socode.local>.",
                    ))
                    .child(hint(
                        "Applies to SOCode's own Git and GitHub operations. Terminals and agents keep the shell's GitHub CLI environment.",
                    )),
            )
            .child(div().flex_shrink_0().child(save_button));

        page_frame("github-account-settings", body, Some(footer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use socode_core::github_auth::LocalCommitIdentity;

    #[test]
    fn sync_saved_loads_non_secret_project_accounts_and_clears_removed_ones() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let key_a = dir_a.path().to_string_lossy().into_owned();
        let key_b = dir_b.path().to_string_lossy().into_owned();

        let mut map = HashMap::new();
        map.insert(
            key_a.clone(),
            HashMap::from([(
                PAGE.to_owned(),
                serde_json::json!({
                    "host": "github.com",
                    "userId": 101,
                    "login": "personal-user"
                }),
            )]),
        );
        map.insert(
            key_b.clone(),
            HashMap::from([(
                PAGE.to_owned(),
                serde_json::json!({
                    "host": "ghe.example.com",
                    "userId": 202,
                    "login": "work-user"
                }),
            )]),
        );

        sync_saved(&map);
        let acct_a = github_auth::project_account_for(dir_a.path()).unwrap();
        let acct_b = github_auth::project_account_for(dir_b.path()).unwrap();
        assert_eq!(acct_a.login, "personal-user");
        assert_eq!(acct_a.user_id, Some(101));
        assert_eq!(acct_b.host, "ghe.example.com");
        assert_eq!(acct_b.login, "work-user");

        // Clearing project A removes it without affecting project B.
        map.remove(&key_a);
        sync_saved(&map);
        assert!(github_auth::project_account_for(dir_a.path()).is_none());
        assert_eq!(
            github_auth::project_account_for(dir_b.path())
                .unwrap()
                .login,
            "work-user"
        );

        // Clean up global store.
        sync_saved(&HashMap::new());
    }

    #[test]
    fn workspace_persists_github_account_without_tokens_across_restart() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let proj_a = dir_a.path().to_string_lossy().into_owned();
        let proj_b = dir_b.path().to_string_lossy().into_owned();

        let mut ws = crate::workspace::Workspace::default();
        ws.project_code_settings.insert(
            proj_a.clone(),
            HashMap::from([(
                PAGE.to_owned(),
                serde_json::to_value(ProjectGitHubAccount {
                    host: "github.com".into(),
                    user_id: Some(101),
                    login: "personal-user".into(),
                    commit_identity: Some(CommitIdentity {
                        name: "Personal User".into(),
                        email: "personal@example.invalid".into(),
                    }),
                })
                .unwrap(),
            )]),
        );
        ws.project_code_settings.insert(
            proj_b.clone(),
            HashMap::from([(
                PAGE.to_owned(),
                serde_json::to_value(ProjectGitHubAccount {
                    host: "ghe.corp.invalid".into(),
                    user_id: Some(202),
                    login: "corp-user".into(),
                    commit_identity: None,
                })
                .unwrap(),
            )]),
        );

        let saved = ws.saved_json();
        assert!(!saved.contains("oauth_token"));
        assert!(!saved.contains("gho_"));

        let restored: crate::workspace::Workspace = serde_json::from_str(&saved).unwrap();
        sync_saved(&restored.project_code_settings);
        let acct_a = github_auth::project_account_for(dir_a.path()).unwrap();
        let acct_b = github_auth::project_account_for(dir_b.path()).unwrap();
        assert_eq!(acct_a.host, "github.com");
        assert_eq!(acct_a.user_id, Some(101));
        assert_eq!(acct_a.login, "personal-user");
        assert_eq!(
            acct_a.commit_identity,
            Some(CommitIdentity {
                name: "Personal User".into(),
                email: "personal@example.invalid".into(),
            })
        );
        assert_eq!(acct_b.host, "ghe.corp.invalid");
        assert_eq!(acct_b.user_id, Some(202));
        assert_eq!(acct_b.login, "corp-user");
        assert_eq!(acct_b.commit_identity, None);

        // Clean up global store.
        sync_saved(&HashMap::new());
    }

    #[gpui::test]
    fn registers_github_account_settings_page_for_every_project(cx: &mut gpui::TestAppContext) {
        cx.update(register);
        cx.read(|cx| {
            let page = pages::pages(cx)
                .into_iter()
                .find(|page| page.id == PAGE)
                .expect("github-account settings page should be registered");
            assert_eq!(page.title, "GitHub account");
            assert_eq!(page.icon, "inbox-github");
            assert!(page.languages.is_empty());
        });
    }

    fn init_isolated_repo(dir: &std::path::Path, local: Option<(&str, &str)>) {
        let null_cfg = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", null_cfg)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        if let Some((name, email)) = local {
            run(&["config", "--local", "user.name", name]);
            run(&["config", "--local", "user.email", email]);
        }
    }

    fn fake_account(
        login: &str,
        id: u64,
        name: Option<&str>,
        email: Option<&str>,
    ) -> GitHubAccount {
        GitHubAccount {
            host: "github.com".into(),
            login: login.into(),
            user_id: Some(id),
            active: true,
            state: AccountState::SignedIn,
            error: None,
            token_source: Some("keyring".into()),
            git_protocol: Some("https".into()),
            scopes: Vec::new(),
            name: name.map(str::to_owned),
            email: email.map(str::to_owned),
            avatar_url: None,
        }
    }

    fn test_page(
        project: String,
        value: Option<serde_json::Value>,
        loaded: Loaded,
        git_config_env: GitConfigEnv,
        cx: &mut Context<Page>,
    ) -> Page {
        let page = PageContext {
            project: project.clone(),
            value,
            host: PageHost {
                project,
                page: PAGE,
            },
        };
        let mut this = Page::new(page, cx);
        // Cancel the real background `gh` probe and inject synthetic state so
        // tests never touch the user's real GitHub CLI or global Git config.
        this.probe_task = None;
        this.loading = false;
        this.git_config_env = git_config_env;
        this.loaded = Some(loaded);
        let default_email = this.default_email_for_pending();
        this.set_email_text(default_email, cx);
        this
    }

    #[gpui::test]
    fn dialog_keeps_selection_pending_allows_email_edit_handles_conflicts_and_reports_write_errors(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_isolated_repo(&repo, None);

        let alice = fake_account("alice", 101, Some("Alice Example"), None);
        let empty_git_env = GitConfigEnv::isolated_empty();
        let loaded = Loaded {
            list: AccountList {
                gh_installed: true,
                accounts: vec![alice.clone()],
                error: None,
            },
            remotes: ProjectRemoteDiagnostics {
                is_git_repo: true,
                remotes: Vec::new(),
            },
            effective_identity: EffectiveCommitIdentity::default(),
            identity_error: None,
        };
        let project = repo.to_string_lossy().into_owned();
        let window = cx.add_window(|_, cx| {
            test_page(
                project.clone(),
                None,
                loaded.clone(),
                empty_git_env.clone(),
                cx,
            )
        });

        // 1. Selecting an account leaves it pending without touching git config.
        window
            .update(cx, |page, _, cx| {
                page.select_pending(Some(alice.reference()), cx);
                assert!(page.saved.is_none());
                assert!(page.pending.is_some());
                assert_eq!(
                    page.email_input.read(cx).content.as_ref(),
                    "101+alice@users.noreply.github.com"
                );
                assert!(page.has_unsaved_changes(cx));
                // Edit the email to a verified custom address before saving.
                page.email_input.update(cx, |field, cx| {
                    field.set_text("alice+verified@example.invalid".into(), cx)
                });
            })
            .unwrap();
        assert!(
            github_auth::read_local_commit_identity(&repo)
                .unwrap()
                .is_empty()
        );

        // 2. Saving writes the edited identity and remembers it on the saved account.
        window
            .update(cx, |page, window, cx| page.save(window, cx))
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |page, _, cx| {
                assert!(!page.saving);
                assert_eq!(
                    page.saved.as_ref().and_then(|s| s.commit_identity.clone()),
                    Some(CommitIdentity {
                        name: "Alice Example".into(),
                        email: "alice+verified@example.invalid".into(),
                    })
                );
                assert!(!page.has_unsaved_changes(cx));
            })
            .unwrap();
        assert_eq!(
            github_auth::read_local_commit_identity(&repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Alice Example".into()),
                email: Some("alice+verified@example.invalid".into()),
            }
        );

        // 3. Existing different local identity raises a conflict defaulting to KeepExisting.
        let repo_conflict = dir.path().join("repo-conflict");
        std::fs::create_dir_all(&repo_conflict).unwrap();
        init_isolated_repo(
            &repo_conflict,
            Some(("Existing Author", "existing@example.invalid")),
        );
        let loaded_conflict = Loaded {
            effective_identity: github_auth::read_effective_commit_identity_in(
                &empty_git_env,
                &repo_conflict,
            )
            .unwrap(),
            ..loaded.clone()
        };
        let conflict_window = cx.add_window(|_, cx| {
            test_page(
                repo_conflict.to_string_lossy().into_owned(),
                None,
                loaded_conflict,
                empty_git_env.clone(),
                cx,
            )
        });
        conflict_window
            .update(cx, |page, _, cx| {
                page.select_pending(Some(alice.reference()), cx);
                assert_eq!(page.conflict_choice, ExistingIdentityPolicy::KeepExisting);
                let conflict = page
                    .identity_conflict(cx)
                    .expect("conflict should be shown");
                assert!(!conflict.hand_edited);
                assert!(conflict.existing.is_local());
                assert_eq!(
                    conflict.existing.identity.name.as_deref(),
                    Some("Existing Author")
                );
            })
            .unwrap();
        conflict_window
            .update(cx, |page, window, cx| page.save(window, cx))
            .unwrap();
        cx.run_until_parked();
        // Existing local identity was NOT overwritten and commit_identity is None.
        assert_eq!(
            github_auth::read_local_commit_identity(&repo_conflict).unwrap(),
            LocalCommitIdentity {
                name: Some("Existing Author".into()),
                email: Some("existing@example.invalid".into()),
            }
        );
        conflict_window
            .update(cx, |page, _, _| {
                assert_eq!(
                    page.saved.as_ref().and_then(|s| s.commit_identity.as_ref()),
                    None
                );
            })
            .unwrap();

        // 4. Failed write reports Git's error message and re-reads real local config.
        let lock_file = repo.join(".git").join("config.lock");
        std::fs::write(&lock_file, "").unwrap();
        window
            .update(cx, |page, window, cx| {
                page.select_pending(None, cx);
                page.save(window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        std::fs::remove_file(&lock_file).unwrap();
        window
            .update(cx, |page, _, _| {
                let (is_error, msg) = page.notice.as_ref().expect("write failure notice expected");
                assert!(*is_error);
                assert!(
                    msg.to_ascii_lowercase().contains("lock")
                        || msg.to_ascii_lowercase().contains("config"),
                    "expected Git's error message, got: {msg}"
                );
                // Saved account was not cleared on failed write, and real local config was re-read.
                assert!(page.saved.is_some());
                assert_eq!(
                    page.loaded
                        .as_ref()
                        .unwrap()
                        .effective_identity
                        .identity
                        .email
                        .as_deref(),
                    Some("alice+verified@example.invalid")
                );
            })
            .unwrap();
    }

    #[gpui::test]
    fn dialog_shows_choice_for_global_identity_with_keep_default_and_writes_on_replace_or_match(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let global_cfg = dir.path().join("global.gitconfig");
        std::fs::write(
            &global_cfg,
            "[user]\n\tname = Work Dev\n\temail = work@corp.invalid\n",
        )
        .unwrap();
        let global_before = std::fs::read_to_string(&global_cfg).unwrap();
        let global_env = GitConfigEnv::isolated_global(global_cfg.clone());

        let repo = dir.path().join("work-repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_isolated_repo(&repo, None);

        let alice = fake_account("alice", 101, Some("Alice Example"), None);
        let work_match = fake_account("work-dev", 202, Some("Work Dev"), Some("work@corp.invalid"));
        let loaded = Loaded {
            list: AccountList {
                gh_installed: true,
                accounts: vec![alice.clone(), work_match.clone()],
                error: None,
            },
            remotes: ProjectRemoteDiagnostics {
                is_git_repo: true,
                remotes: Vec::new(),
            },
            effective_identity: github_auth::read_effective_commit_identity_in(&global_env, &repo)
                .unwrap(),
            identity_error: None,
        };
        assert!(loaded.effective_identity.is_inherited());

        let window = cx.add_window(|_, cx| {
            test_page(
                repo.to_string_lossy().into_owned(),
                None,
                loaded.clone(),
                global_env.clone(),
                cx,
            )
        });

        // 1. Selecting an account with a different identity shows a global conflict defaulting to KeepExisting.
        window
            .update(cx, |page, _, cx| {
                page.select_pending(Some(alice.reference()), cx);
                assert_eq!(page.conflict_choice, ExistingIdentityPolicy::KeepExisting);
                let conflict = page
                    .identity_conflict(cx)
                    .expect("conflict should be shown for different global identity");
                assert!(conflict.existing.is_inherited());
                assert!(!conflict.hand_edited);
                assert_eq!(
                    conflict.existing.display_summary(),
                    "Work Dev <work@corp.invalid>"
                );
            })
            .unwrap();

        // 2. Saving with the default KeepExisting writes nothing locally and reports the kept global identity.
        window
            .update(cx, |page, window, cx| page.save(window, cx))
            .unwrap();
        cx.run_until_parked();
        assert!(
            github_auth::read_local_commit_identity(&repo)
                .unwrap()
                .is_empty()
        );
        assert_eq!(std::fs::read_to_string(&global_cfg).unwrap(), global_before);
        window
            .update(cx, |page, _, cx| {
                assert_eq!(
                    page.saved.as_ref().and_then(|s| s.commit_identity.as_ref()),
                    None
                );
                let (is_error, notice) = page.notice.as_ref().expect("save notice expected");
                assert!(!*is_error);
                assert!(
                    notice.contains("Work Dev <work@corp.invalid>"),
                    "expected kept global identity in notice, got: {notice}"
                );
                assert!(!page.has_unsaved_changes(cx));

                // 3. Explicitly choosing "Use account identity" marks unsaved and writes local config on Save.
                page.conflict_choice = ExistingIdentityPolicy::ReplaceExisting;
                assert!(page.has_unsaved_changes(cx));
            })
            .unwrap();
        window
            .update(cx, |page, window, cx| page.save(window, cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            github_auth::read_local_commit_identity(&repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Alice Example".into()),
                email: Some("101+alice@users.noreply.github.com".into()),
            }
        );
        assert_eq!(std::fs::read_to_string(&global_cfg).unwrap(), global_before);

        // 4. When the global identity already equals the account identity, no conflict is shown and Save writes it.
        let matching_repo = dir.path().join("matching-repo");
        std::fs::create_dir_all(&matching_repo).unwrap();
        init_isolated_repo(&matching_repo, None);
        let matching_loaded = Loaded {
            effective_identity: github_auth::read_effective_commit_identity_in(
                &global_env,
                &matching_repo,
            )
            .unwrap(),
            ..loaded
        };
        let matching_window = cx.add_window(|_, cx| {
            test_page(
                matching_repo.to_string_lossy().into_owned(),
                None,
                matching_loaded,
                global_env.clone(),
                cx,
            )
        });
        matching_window
            .update(cx, |page, _, cx| {
                page.select_pending(Some(work_match.reference()), cx);
                assert!(page.identity_conflict(cx).is_none());
            })
            .unwrap();
        matching_window
            .update(cx, |page, window, cx| page.save(window, cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            github_auth::read_local_commit_identity(&matching_repo).unwrap(),
            LocalCommitIdentity {
                name: Some("Work Dev".into()),
                email: Some("work@corp.invalid".into()),
            }
        );
    }
}
