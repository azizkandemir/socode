//! Project-scoped "GitHub account" settings dialog, registered as a project
//! settings page (`code_shell::settings`).
//!
//! Stores only the non-secret `ProjectGitHubAccount` reference (`host`,
//! optional numeric `userId`, `login`) in the local workspace settings — never
//! in `.socode/` and never any token. Every `gh` lookup and logout runs off
//! the UI thread on the background executor.

use crate::{
    code_shell::{
        context::{self, Checkout},
        settings::{self as pages, PageContext, PageHost, SettingsPage, page_frame},
    },
    project_settings::button,
    right_panel::spinner,
    theme::*,
};
use gpui::{
    AnyElement, App, AppContext, Context, FocusHandle, Focusable, FontWeight, KeyDownEvent, Role,
    SharedString, Task, Window, div, prelude::*, px, rgb,
};
use socode_core::{
    code::{
        run::{RunConfig, RunContext, RunState},
        services::services,
    },
    github_auth::{
        self, AccountList, AccountState, GitHubAccount, ProjectGitHubAccount,
        ProjectRemoteDiagnostics,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AccountKey {
    host: String,
    login: String,
}

pub(crate) struct Page {
    project: String,
    host: PageHost,
    checkout: Checkout,
    /// `None` means "Default (GitHub CLI)".
    selected: Option<ProjectGitHubAccount>,
    /// `None` while the initial background probe is in flight.
    loaded: Option<Loaded>,
    loading: bool,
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
    action_tasks: Vec<Task<()>>,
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
        let selected = page
            .value
            .and_then(|value| serde_json::from_value::<ProjectGitHubAccount>(value).ok())
            .and_then(|account| account.normalized().ok());
        let mut this = Self {
            project: page.project,
            host: page.host,
            checkout,
            selected,
            loaded: None,
            loading: false,
            dropdown_open: false,
            dropdown_focus: 0,
            confirm_disconnect: None,
            disconnecting: None,
            authenticating: false,
            notice: None,
            focus: cx.focus_handle(),
            probe_task: None,
            action_tasks: Vec::new(),
        };
        this.refresh(cx);
        this
    }

    /// Loads `gh` accounts and project remote diagnostics off the UI thread.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        let project = self.project.clone();
        let probe = cx.background_executor().spawn(async move {
            let list = github_auth::list_accounts();
            let hosts: Vec<String> = list.accounts.iter().map(|a| a.host.clone()).collect();
            let remotes =
                github_auth::inspect_project_remotes(PathBuf::from(&project).as_path(), &hosts);
            Loaded { list, remotes }
        });
        self.probe_task = Some(cx.spawn(async move |this, cx| {
            let loaded = probe.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                this.loaded = Some(loaded);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn persist_selection(
        &mut self,
        selection: Option<ProjectGitHubAccount>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let value = normalized
            .as_ref()
            .and_then(|account| serde_json::to_value(account).ok());
        self.selected = normalized;
        self.dropdown_open = false;
        self.confirm_disconnect = None;
        self.notice = None;
        self.host.save(value, window, cx);
        cx.notify();
    }

    fn accounts(&self) -> &[GitHubAccount] {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.list.accounts.as_slice())
            .unwrap_or(&[])
    }

    /// Finds the live `GitHubAccount` matching `self.selected`, if still in `gh`.
    fn matched_selected(&self) -> Option<&GitHubAccount> {
        let selected = self.selected.as_ref()?;
        self.accounts()
            .iter()
            .find(|account| selected.matches_account(account))
    }

    fn toggle_dropdown(&mut self, cx: &mut Context<Self>) {
        self.dropdown_open = !self.dropdown_open;
        if self.dropdown_open {
            self.dropdown_focus = self
                .selected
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
                self.persist_selection(picked, window, cx);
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
        let matched = self.matched_selected();
        let trigger_label: String = match &self.selected {
            None => "Default (GitHub CLI)".into(),
            Some(selected) => selected.display_label(),
        };
        let trigger_status: Option<AnyElement> = match (&self.selected, matched, &self.loaded) {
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
            let default_selected = self.selected.is_none();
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
                    .on_click(
                        cx.listener(|this, _, window, cx| this.persist_selection(None, window, cx)),
                    )
                    .into_any_element(),
            );
            for (ix, account) in self.accounts().iter().enumerate() {
                let row_ix = ix + 1;
                let is_selected = self
                    .selected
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
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.persist_selection(Some(reference.clone()), window, cx)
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
        let has_override = self.selected.is_some();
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
                    d.child(button("github-account-reset", "Reset to default").on_click(
                        cx.listener(|this, _, window, cx| this.persist_selection(None, window, cx)),
                    ))
                }),
        );
        section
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

        if let Some(selected) = &self.selected {
            match self.matched_selected() {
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
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.persist_selection(None, window, cx)
                                    }))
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
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.persist_selection(None, window, cx)
                                    }))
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
                         authentication and applies to GitHub CLI and API operations.",
                        names.join(", ")
                    ),
                    Vec::new(),
                )
                .into_any_element(),
            );
        }

        let non_gh_https = loaded.remotes.non_gh_https_github_remotes();
        if !non_gh_https.is_empty() && self.selected.is_some() {
            banners.push(
                Self::banner(
                    AMBER,
                    "Your Git HTTPS credential helper is not set to GitHub CLI. For this project's \
                     HTTPS Git operations, SOCode scopes `gh auth git-credential` to each command \
                     without modifying your Git configuration.",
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
                let is_selected = self
                    .selected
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
                    } else if !is_selected {
                        row_actions.push(
                            button(("github-acct-use", ix), "Use")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.persist_selection(Some(reference.clone()), window, cx)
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
                                    .when(is_selected, |d| {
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
            .child(hint("Account used for GitHub operations in this project."))
            .child(self.selector_section(cx))
            .children(self.diagnostic_banners(cx))
            .child(self.accounts_section(cx))
            .when_some(self.notice.clone(), |d, (is_error, message)| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(if is_error {
                            gpui::Hsla::from(rgb(RED))
                        } else {
                            content(0.75)
                        })
                        .child(message),
                )
            });

        let footer = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(hint(
                "GitHub authentication does not change your Git commit author identity.",
            ))
            .child(hint(
                "Applies to SOCode's own Git and GitHub operations. Terminals and agents keep the shell's GitHub CLI environment.",
            ));

        page_frame("github-account-settings", body, Some(footer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                    commit_identity: None,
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
        assert_eq!(acct_b.host, "ghe.corp.invalid");
        assert_eq!(acct_b.user_id, Some(202));
        assert_eq!(acct_b.login, "corp-user");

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
}
