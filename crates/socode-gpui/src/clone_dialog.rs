//! The Clone Repository dialog: a repository URL, the folder to clone into and
//! the new folder's name. It stays open while Git runs and shows its progress;
//! Cancel stops Git and removes what it wrote. Git signs in as it does in a
//! terminal, so the dialog never asks for a credential.
use crate::{
    input::{self, Input},
    theme::*,
};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FocusHandle, Focusable, PathPromptOptions, Role,
    Subscription, Task, Window, div, prelude::*, px, relative, rgb,
};
use socode_core::scm::{self, CloneProgress};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) enum CloneEvent {
    Close,
    /// The repository is in this new folder.
    Cloned(PathBuf),
}

/// A clone in progress. Dropping it, as a dialog that goes away does, stops Git.
struct Running {
    cancel: Arc<AtomicBool>,
    progress: Option<CloneProgress>,
    _task: Task<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Resolve and validate a manually entered parent folder path.
fn resolve_parent_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a folder path to clone into.".into());
    }
    let path = if trimmed == "~" {
        socode_core::accounts::home()
            .ok_or_else(|| "Could not determine your home folder.".to_owned())?
    } else if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        socode_core::accounts::home()
            .ok_or_else(|| "Could not determine your home folder.".to_owned())?
            .join(rest)
    } else {
        PathBuf::from(trimmed)
    };
    if !path.is_absolute() {
        return Err("Enter a full folder path.".into());
    }
    // Normalize redundant separators and trailing slashes (preserving root `/`).
    let path: PathBuf = path.components().collect();
    if !path.exists() {
        return Err(format!("{} does not exist.", path.display()));
    }
    if !path.is_dir() {
        return Err(format!("{} is not a folder.", path.display()));
    }
    Ok(path)
}

pub(crate) struct CloneDialog {
    pub(crate) url: Entity<Input>,
    pub(crate) parent_input: Entity<Input>,
    pub(crate) name: Entity<Input>,
    /// The verified folder the new one goes in.
    pub(crate) parent: PathBuf,
    /// Exact `parent_input` text that has been verified to exist. Any manual edit
    /// moves the input away from this, switching the primary button to "Verify".
    verified_parent_text: Option<String>,
    /// Error from verifying or choosing the parent folder, cleared on edit.
    parent_error: Option<String>,
    /// The name the URL gave last. A name still equal to it follows the URL.
    derived: String,
    running: Option<Running>,
    /// What the last clone failed with, until the form changes.
    error: Option<String>,
    attempted: bool,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CloneEvent> for CloneDialog {}

impl CloneDialog {
    pub(crate) fn new(parent: PathBuf, cx: &mut Context<Self>) -> Self {
        let field = |label: &str, placeholder: &str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input =
                    Input::field(label.to_owned(), placeholder.to_owned(), content(0.35), cx);
                input.set_font_size(13.);
                input
            })
        };
        let url = field(
            "Repository URL",
            "https://github.com/owner/repository.git",
            cx,
        );
        let parent_display = parent.display().to_string();
        let verified_parent_text =
            (!parent_display.is_empty() && parent.is_dir()).then(|| parent_display.clone());
        let parent_input = cx.new(|cx| {
            let mut input = Input::field(
                "Clone into".to_owned(),
                "/path/to/folder".to_owned(),
                content(0.35),
                cx,
            );
            input.set_font_size(13.);
            if !parent_display.is_empty() {
                input.set_text(parent_display, cx);
            }
            input
        });
        let name = field("Folder name", "Same as the repository", cx);
        let subscriptions = vec![
            cx.subscribe(&url, |this, _, _: &input::Submitted, cx| this.submit(cx)),
            cx.subscribe(&parent_input, |this, _, _: &input::Submitted, cx| {
                this.parent_submitted(cx)
            }),
            cx.subscribe(&name, |this, _, _: &input::Submitted, cx| this.submit(cx)),
            cx.subscribe(&url, |this, _, _: &input::Changed, cx| this.url_changed(cx)),
            cx.subscribe(&parent_input, |this, _, _: &input::Changed, cx| {
                this.parent_error = None;
                this.error = None;
                cx.notify();
            }),
            cx.subscribe(&name, |this, _, _: &input::Changed, cx| {
                this.error = None;
                cx.notify();
            }),
        ];
        Self {
            url,
            parent_input,
            name,
            parent,
            verified_parent_text,
            parent_error: None,
            derived: String::new(),
            running: None,
            error: None,
            attempted: false,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// Where focus goes when the dialog opens.
    pub(crate) fn initial_focus(&self, cx: &gpui::App) -> FocusHandle {
        self.url.read(cx).focus_handle(cx)
    }

    /// Where focus should return when it left the dialog (a closing menu or the
    /// folder picker restored its own).
    pub(crate) fn lost_focus(&self, window: &Window, cx: &gpui::App) -> Option<FocusHandle> {
        let inside = self.focus.contains_focused(window, cx)
            || [&self.url, &self.parent_input, &self.name]
                .iter()
                .any(|input| input.read(cx).focus_handle(cx).is_focused(window));
        (!inside).then(|| self.initial_focus(cx))
    }

    /// Whether the current text in "Clone into" has been verified as an existing folder.
    pub(crate) fn parent_verified(&self, cx: &gpui::App) -> bool {
        self.verified_parent_text
            .as_deref()
            .is_some_and(|verified| verified == self.parent_input.read(cx).content.as_str())
    }

    /// Label of the primary action button: "Verify" while the path is edited and
    /// unverified, "Clone" once verified, "Cloning…" while running.
    pub(crate) fn primary_label(&self, cx: &gpui::App) -> &'static str {
        if self.running.is_some() {
            "Cloning…"
        } else if !self.parent_verified(cx) {
            "Verify"
        } else {
            "Clone"
        }
    }

    #[cfg(test)]
    pub(crate) fn mark_running_for_test(&mut self, cx: &mut Context<Self>) {
        self.attempted = true;
        self.error = None;
        self.running = Some(Running {
            cancel: Arc::new(AtomicBool::new(false)),
            progress: None,
            _task: Task::ready(()),
        });
        cx.notify();
    }

    fn text(input: &Entity<Input>, cx: &gpui::App) -> String {
        input.read(cx).content.trim().to_owned()
    }

    fn url_changed(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        let derived = scm::clone_folder_name(&Self::text(&self.url, cx)).unwrap_or_default();
        if derived != self.derived && Self::text(&self.name, cx) == self.derived {
            self.name
                .update(cx, |input, cx| input.set_text(derived.clone(), cx));
        }
        self.derived = derived;
        cx.notify();
    }

    /// The URL and the new folder's name, or what is wrong with them.
    fn request(&self, cx: &gpui::App) -> Result<(String, String), String> {
        let url = Self::text(&self.url, cx);
        scm::clone_url_check(&url)?;
        let name = Self::text(&self.name, cx);
        scm::clone_destination(&self.parent, &name)?;
        Ok((url, name))
    }

    /// The message under the fields: what the last clone failed with, or what
    /// is wrong with the form. A URL still being typed is not wrong yet, but a
    /// folder that is taken is said at once. Nothing is reported while a clone
    /// is already running (Git creates the destination folder as soon as it starts).
    pub(crate) fn problem(&self, cx: &gpui::App) -> Option<String> {
        if self.running.is_some() {
            return None;
        }
        if self.parent_error.is_some() {
            return self.parent_error.clone();
        }
        if !self.parent_verified(cx) {
            return None;
        }
        if self.error.is_some() {
            return self.error.clone();
        }
        let problem = self.request(cx).err()?;
        let url_ok = scm::clone_url_check(&Self::text(&self.url, cx)).is_ok();
        let named = !Self::text(&self.name, cx).is_empty();
        (self.attempted || (url_ok && named)).then_some(problem)
    }

    fn parent_submitted(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        if !self.parent_verified(cx) {
            self.verify_parent(cx);
        } else {
            self.submit(cx);
        }
    }

    fn verify_parent(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let raw = self.parent_input.read(cx).content.to_string();
        match resolve_parent_path(&raw) {
            Ok(path) => {
                let display = path.display().to_string();
                self.parent = path;
                self.verified_parent_text = Some(display.clone());
                self.parent_error = None;
                self.error = None;
                if raw != display {
                    self.parent_input
                        .update(cx, |input, cx| input.set_text(display, cx));
                }
            }
            Err(error) => {
                self.verified_parent_text = None;
                self.parent_error = Some(error);
            }
        }
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        if !self.parent_verified(cx) {
            self.verify_parent(cx);
            return;
        }
        self.attempted = true;
        self.error = None;
        let Ok((url, name)) = self.request(cx) else {
            cx.notify();
            return;
        };
        let parent = self.parent.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = async_channel::unbounded::<CloneProgress>();
        // Git blocks its thread until it ends, so it runs off the UI thread.
        let work = cx.background_executor().spawn({
            let cancel = cancel.clone();
            async move {
                scm::clone_repository(&url, &parent, &name, &cancel, &mut |progress| {
                    let _ = tx.try_send(progress);
                })
            }
        });
        let task = cx.spawn(async move |this, cx| {
            while let Ok(progress) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(running) = &mut this.running {
                        running.progress = Some(progress);
                        cx.notify();
                    }
                });
            }
            let outcome = work.await;
            let _ = this.update(cx, |this, cx| this.finish(outcome, cx));
        });
        self.running = Some(Running {
            cancel,
            progress: None,
            _task: task,
        });
        cx.notify();
    }

    fn finish(&mut self, outcome: Result<PathBuf, String>, cx: &mut Context<Self>) {
        self.running = None;
        match outcome {
            Ok(path) => cx.emit(CloneEvent::Cloned(path)),
            Err(error) if error == scm::CLONE_CANCELLED => cx.emit(CloneEvent::Close),
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    /// Close the dialog, or stop the running clone: the dialog then closes
    /// once Git has stopped and its folder is gone.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        match &self.running {
            Some(running) => running.cancel.store(true, Ordering::Relaxed),
            None => cx.emit(CloneEvent::Close),
        }
        cx.notify();
    }

    fn choose_parent(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = match picker.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next().map(Ok),
                Ok(Err(error)) => Some(Err(format!("Could not choose a folder: {error}"))),
                _ => None,
            };
            let _ = this.update(cx, |this, cx| {
                match picked {
                    Some(Ok(path)) => {
                        let display = path.display().to_string();
                        this.parent = path;
                        this.verified_parent_text =
                            this.parent.is_dir().then(|| display.clone());
                        this.parent_error = None;
                        this.error = None;
                        this.parent_input
                            .update(cx, |input, cx| input.set_text(display, cx));
                    }
                    Some(Err(error)) => this.parent_error = Some(error),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn parent_row(&self, running: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(content(0.6))
                    .child("Clone into"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .debug_selector(|| "clone-dialog-parent".into())
                            .flex_1()
                            .min_w_0()
                            .h(px(32.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(content(0.12))
                            .bg(content(0.04))
                            .when(running, |d| d.opacity(0.5))
                            .child(div().flex_1().min_w_0().child(self.parent_input.clone())),
                    )
                    .child(
                        crate::modal::disabled(
                            crate::modal::ghost_button("clone-dialog-choose", "Choose…"),
                            running,
                        )
                        .debug_selector(|| "clone-dialog-choose".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.running.is_none() {
                                this.choose_parent(cx)
                            }
                        })),
                    ),
            )
            .into_any_element()
    }

    /// The running clone's step and how far along it is, from 0 to 1.
    fn status(&self) -> Option<(String, f32)> {
        let running = self.running.as_ref()?;
        Some(if running.cancel.load(Ordering::Relaxed) {
            ("Cancelling…".into(), 0.)
        } else {
            match &running.progress {
                Some(progress) => (
                    format!("{}… {}%", progress.step, progress.percent),
                    f32::from(progress.percent) / 100.,
                ),
                None => ("Connecting…".into(), 0.),
            }
        })
    }
}

impl Render for CloneDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.running.is_some();
        for input in [&self.url, &self.parent_input, &self.name] {
            input.update(cx, |input, _| input.set_read_only(running));
        }
        let parent_verified = self.parent_verified(cx);
        let primary_disabled = if running {
            true
        } else if !parent_verified {
            Self::text(&self.parent_input, cx).is_empty()
        } else {
            self.request(cx).is_err()
        };
        let primary_label = self.primary_label(cx);
        let problem = self.problem(cx);
        let card = crate::modal::card().w(px(460.)).child(
            crate::modal::card_body()
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(crate::modal::title("Clone repository"))
                        .child(
                            crate::modal::body(
                                "Git signs in as it does in your terminal, then the \
                                 repository opens as a project.",
                            )
                            .text_size(px(12.)),
                        ),
                )
                .child(crate::modal::field(
                    "Repository URL",
                    "clone-dialog-url",
                    &self.url,
                    running,
                ))
                .child(self.parent_row(running, cx))
                .child(crate::modal::field(
                    "Folder name",
                    "clone-dialog-name",
                    &self.name,
                    running,
                ))
                .when_some(self.status(), |d, (step, done)| {
                    d.child(
                        div()
                            .id("clone-dialog-status")
                            .debug_selector(|| "clone-dialog-status".into())
                            .role(Role::Status)
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .text_color(content(0.6))
                            .child(step)
                            .child(
                                div().h(px(4.)).rounded_full().bg(content(0.08)).child(
                                    div()
                                        .h_full()
                                        .w(relative(done))
                                        .rounded_full()
                                        .bg(accent_color()),
                                ),
                            ),
                    )
                })
                .when_some(problem, |d, problem| {
                    d.child(
                        div()
                            .id("clone-dialog-error")
                            .debug_selector(|| "clone-dialog-error".into())
                            .role(Role::Alert)
                            .text_size(px(12.))
                            .text_color(rgb(0xf87171))
                            .child(problem),
                    )
                })
                .child(
                    crate::modal::actions()
                        .mt(px(4.))
                        .child(
                            crate::modal::ghost_button("clone-dialog-cancel", "Cancel")
                                .debug_selector(|| "clone-dialog-cancel".into())
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                        )
                        .child(
                            crate::modal::disabled(
                                crate::modal::primary_button("clone-dialog-clone", primary_label),
                                primary_disabled,
                            )
                            .debug_selector(|| "clone-dialog-clone".into())
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                        ),
                ),
        );
        let entity = cx.weak_entity();
        div()
            .id("clone-dialog")
            .debug_selector(|| "clone-dialog".into())
            .role(Role::Dialog)
            .aria_label("Clone repository")
            .absolute()
            .inset_0()
            .track_focus(&self.focus)
            .key_context("CloneDialog")
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.cancel(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &crate::popover::Cancel, _, cx| {
                cx.stop_propagation();
                this.cancel(cx);
            }))
            // The Shell binds Escape to DismissMenu, which must not reach what is behind.
            .on_action(cx.listener(|this, _: &crate::shell::DismissMenu, _, cx| {
                cx.stop_propagation();
                this.cancel(cx);
            }))
            .child(crate::modal::overlay("clone-dialog", card, move |_, cx| {
                // A stray press beside the card must not end a long clone.
                let _ = entity.update(cx, |this, cx| {
                    if this.running.is_none() {
                        cx.emit(CloneEvent::Close)
                    }
                });
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_parent_path_checks_existence_and_normalizes() {
        assert!(resolve_parent_path("").is_err());
        assert!(resolve_parent_path("   ").is_err());
        assert_eq!(
            resolve_parent_path("relative/path"),
            Err("Enter a full folder path.".into())
        );

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let with_slash = format!("{}/", dir.display());
        assert_eq!(resolve_parent_path(&with_slash), Ok(dir.clone()));
        assert_eq!(
            resolve_parent_path(&format!("  {}  ", dir.display())),
            Ok(dir.clone())
        );

        let missing = dir.join("nope");
        assert_eq!(
            resolve_parent_path(&missing.display().to_string()),
            Err(format!("{} does not exist.", missing.display()))
        );

        let file = dir.join("file.txt");
        std::fs::write(&file, "hi").unwrap();
        assert_eq!(
            resolve_parent_path(&file.display().to_string()),
            Err(format!("{} is not a folder.", file.display()))
        );

        if let Some(home) = socode_core::accounts::home().filter(|p| p.is_dir()) {
            assert_eq!(resolve_parent_path("~"), Ok(home));
        }
    }
}
