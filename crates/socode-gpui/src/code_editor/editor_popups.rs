//! What the editor does with its hover, signature and link providers: the
//! pointer and key handling that asks them, the popovers that show their
//! answers, and the list a symbol with several targets opens.
use super::*;
use crate::code_editor::{
    LinkProvider, Location, Navigation, NavigationProvider, References, ReferencesProvider,
    ResolvedTarget, Signature, links,
    markdown::{Document, surface},
};
use crate::popover::{
    Anchor, Menu, MenuAction, MenuEvent, MenuItem, RowButton, RowColumns, menu_popover,
};
use gpui::{HighlightStyle, ModifiersChangedEvent, Size, StyledText, Subscription};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

/// How long the mouse rests on a word before its hover is asked for.
const HOVER_DELAY: Duration = Duration::from_millis(350);
/// Coalesces the signature requests of a burst of typing.
const SIGNATURE_DELAY: Duration = Duration::from_millis(40);
/// Wait before showing a loading popup for definition/usages requests so fast
/// answers do not flicker.
const NAVIGATION_LOADING_DELAY: Duration = Duration::from_millis(180);
/// How many usage rows the popup builds at a time; "More usages…" adds the
/// next page below the ones shown.
const USAGES_PAGE: usize = 100;
/// Height cap for navigation and usages popups before their rows scroll.
const PICKER_MAX_HEIGHT: f32 = 380.;
const PICKER_WIDTH: f32 = 460.;
const USAGES_WIDTH: f32 = 560.;
const NOTE_POPUP_WIDTH: f32 = 320.;
const MORE_USAGES_ID: &str = "more-usages";
const OPEN_USAGES_TAB_ID: &str = "open-usages-tab";

pub(super) struct HoverPopup {
    pub(super) range: Range<usize>,
    pub(super) doc: Document,
}
pub(super) struct SignaturePopup {
    pub(super) signature: Signature,
}
struct UsagesPicker {
    symbol: String,
    origin: Location,
    shown: usize,
    has_handler: bool,
}
pub(super) struct Picker {
    menu: Entity<Menu>,
    position: Point<Pixels>,
    /// The symbol the list was opened from, where Back returns to.
    origin: usize,
    pub(super) targets: Vec<ResolvedTarget>,
    usages: Option<UsagesPicker>,
    pub(super) loading: bool,
    _events: Subscription,
}
/// The menu a gutter provider asked for, open at the press.
pub(super) struct GutterMenuState {
    menu: Entity<Menu>,
    position: Point<Pixels>,
    _events: Subscription,
}

impl Input {
    /// The buffer offset under a window position, when a character is there
    /// (not the blank space after a line or below the text).
    pub(super) fn text_offset_at(&self, position: Point<Pixels>) -> Option<usize> {
        let bounds = self.bounds.filter(|bounds| bounds.contains(&position))?;
        let code = self.code.as_ref()?;
        // `code_index` records which side of a wrap was clicked for the
        // caret; a passing pointer must not change that.
        let affinity = code.affinity.get();
        let local = position - bounds.origin + point(self.scroll_x, self.scroll_y);
        let at = self.code_index(local);
        let glyph = self.code_position(at);
        code.affinity.set(affinity);
        (local.y >= glyph.y
            && local.y < glyph.y + px(self.line_height)
            && (local.x - glyph.x).abs() <= px(self.font_size * 0.6))
        .then_some(at)
    }
    /// Where a popover anchored at `offset` goes inside the editor: the left
    /// edge of the character and the top of its line, and the editor's size.
    fn popover_anchor(&self, offset: usize) -> Option<(f32, f32, Size<Pixels>)> {
        let code = self.code.as_ref()?;
        let bounds = self.bounds?;
        let at = self.code_position(offset.min(self.content.len()));
        Some((
            code.gutter() + (at.x - self.scroll_x).as_f32(),
            (at.y - self.scroll_y).as_f32(),
            size(bounds.size.width + px(code.gutter()), bounds.size.height),
        ))
    }

    pub(in crate::input) fn code_pointer(
        &mut self,
        e: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(code) = &self.code else {
            return;
        };
        if code.ext.is_none() && code.decor.is_none() {
            return;
        }
        self.gutter_pointer(e, cx);
        if e.pressed_button.is_none() && !self.selecting {
            self.probe_pointer(e.position, e.modifiers.secondary(), window, cx);
        }
    }
    /// Looks at what is under the pointer: a link while the modifier is
    /// held, otherwise something to show a hover for.
    fn probe_pointer(
        &mut self,
        position: Point<Pixels>,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ext) = self.code.as_mut().and_then(|code| code.ext.as_mut()) else {
            return;
        };
        // The window replays the last mouse move after a redraw. Acting on
        // those would close a hover the key command opened under a mouse
        // that is resting somewhere else.
        if ext.pointer.replace((position, held)) == Some((position, held)) {
            return;
        }
        let links = ext.providers.links.clone();
        let word = self
            .text_offset_at(position)
            .and_then(|at| Some((self.symbol_offset(at)?, links::word_at(&self.content, at)?)));
        match links.filter(|_| held) {
            Some(provider) => self.probe_link(word, provider, window, cx),
            None => {
                self.clear_link(cx);
                self.probe_hover(word, window, cx);
            }
        }
    }
    /// The pointer left the editor.
    pub(in crate::input) fn code_pointer_left(&mut self, cx: &mut Context<Self>) {
        self.clear_link(cx);
        if let Some(code) = &mut self.code {
            if code
                .decor
                .as_ref()
                .is_some_and(|decor| decor.hover.is_some())
            {
                code.decor_mut().hover = None;
                cx.notify();
            }
            if let Some(ext) = &mut code.ext {
                ext.pointer = None;
                if !ext.hover_pinned {
                    ext.hover_task = None;
                    ext.hover_probe = None;
                }
                if ext.gutter_tip.take().is_some() {
                    cx.notify();
                }
            }
        }
    }
    pub(in crate::input) fn code_modifiers(
        &mut self,
        e: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Pressing or releasing the modifier over a resting mouse changes
        // what is under it from text to a link and back.
        let pointer = self
            .code
            .as_ref()
            .and_then(|code| code.ext.as_ref())
            .and_then(|ext| ext.pointer);
        match pointer {
            Some((position, _)) => {
                self.probe_pointer(position, e.modifiers.secondary(), window, cx)
            }
            None if !e.modifiers.secondary() => self.clear_link(cx),
            None => {}
        }
    }
    pub(in crate::input) fn code_link_hovered(&self) -> bool {
        self.code
            .as_ref()
            .and_then(|code| code.decor.as_ref())
            .is_some_and(|decor| decor.link.is_some())
    }
    fn set_link(&mut self, link: Option<Range<usize>>, cx: &mut Context<Self>) {
        if let Some(code) = &mut self.code
            && code.decor.as_ref().and_then(|decor| decor.link.clone()) != link
        {
            code.decor_mut().link = link;
            cx.notify();
        }
    }
    fn clear_link(&mut self, cx: &mut Context<Self>) {
        if let Some(ext) = self.code.as_mut().and_then(|code| code.ext.as_mut()) {
            ext.link_probe = None;
            ext.link_task = None;
        }
        self.set_link(None, cx);
    }
    fn probe_link(
        &mut self,
        word: Option<(usize, Range<usize>)>,
        provider: Rc<dyn LinkProvider>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = word.as_ref().map(|(_, range)| range.clone());
        let Some(ext) = self.code.as_mut().and_then(|code| code.ext.as_mut()) else {
            return;
        };
        if ext.link_probe == range {
            return;
        }
        ext.link_probe = range;
        ext.link_task = None;
        self.set_link(None, cx);
        let Some((at, range)) = word else {
            return;
        };
        let task = self.ask(
            at,
            Duration::ZERO,
            window,
            cx,
            move |position, cx| provider.navigable(position, cx),
            move |this, navigable, _, cx| {
                let probing = this
                    .code
                    .as_ref()
                    .and_then(|code| code.ext.as_ref())
                    .is_some_and(|ext| ext.link_probe.as_ref() == Some(&range));
                if navigable && probing {
                    this.set_link(Some(range), cx);
                }
            },
        );
        if let Some(code) = &mut self.code {
            code.ext_mut().link_task = Some(task);
        }
    }
    /// Byte offset inside the identifier around `at`, pulling `word.end` back
    /// onto the word's last character so a click on its trailing half (or a
    /// caret at its end) still asks the server about the identifier.
    fn symbol_offset(&self, at: usize) -> Option<usize> {
        let word = links::word_at(&self.content, at)?;
        if at == word.end {
            self.content[word.start..word.end]
                .char_indices()
                .next_back()
                .map(|(offset, _)| word.start + offset)
        } else {
            Some(at)
        }
    }
    /// The modifier is held over a character: follow the link there.
    pub(in crate::input) fn code_link_down(
        &mut self,
        e: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !e.modifiers.secondary() || self.link_provider().is_none() {
            return false;
        }
        let Some(at) = self
            .text_offset_at(e.position)
            .and_then(|at| self.symbol_offset(at))
        else {
            return false;
        };
        window.focus(&self.focus, cx);
        self.definition_at(at, window, cx);
        true
    }
    /// Who answers "Go to Definition" here, if anyone.
    pub(in crate::input) fn link_provider(&self) -> Option<Rc<dyn LinkProvider>> {
        let ext = self.code.as_ref()?.ext.as_ref()?;
        ext.providers.links.clone()
    }
    /// Who answers "Find Usages" here, if anyone.
    pub(in crate::input) fn references_provider(&self) -> Option<Rc<dyn ReferencesProvider>> {
        let ext = self.code.as_ref()?.ext.as_ref()?;
        ext.providers.references.clone()
    }
    pub(in crate::input) fn go_to_definition(
        &mut self,
        _: &GoToDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.link_provider().is_some() {
            self.definition_at(self.cursor(), window, cx);
        } else {
            cx.propagate();
        }
    }
    pub(in crate::input) fn find_usages(
        &mut self,
        _: &FindUsages,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.references_provider().is_some() {
            self.usages_at(self.cursor(), false, window, cx);
        } else {
            cx.propagate();
        }
    }
    /// Every open editor's current buffer text, with this editor's own latest
    /// buffer winning even before a debounced flush.
    fn open_buffers(&self, cx: &mut App) -> HashMap<PathBuf, SharedString> {
        let mut open: HashMap<PathBuf, SharedString> = crate::code_editor::hub(cx)
            .read(cx)
            .open_documents()
            .map(|doc| (doc.doc.path.clone(), doc.text.clone()))
            .collect();
        if let Some(code) = &self.code {
            open.insert(code.document().path.clone(), self.content.clone());
        }
        open
    }
    /// Whether `target` lies on the word at `at` in this file.
    fn target_on_word(&self, at: usize, target: &ResolvedTarget) -> bool {
        let (Some(code), Some(word)) = (&self.code, links::word_at(&self.content, at)) else {
            return false;
        };
        target.location.path == code.document().path
            && word.contains(&target.location.offset_in(&self.content))
    }
    /// Whether every resolved definition target lies on the word at `at` in
    /// this file, meaning Go to Definition was invoked on the declaration
    /// itself.
    fn on_definition(&self, at: usize, targets: &[ResolvedTarget]) -> bool {
        !targets.is_empty() && targets.iter().all(|target| self.target_on_word(at, target))
    }
    fn picker_position(&self, anchor: usize) -> Point<Pixels> {
        self.bounds.map_or_else(Point::default, |bounds| {
            let word = links::word_at(&self.content, anchor).map_or(anchor, |range| range.start);
            bounds.origin + self.code_position(word) - point(self.scroll_x, self.scroll_y)
                + point(px(0.), px(self.line_height))
        })
    }
    fn clear_navigation_loading(&mut self, cx: &mut Context<Self>) {
        let Some(ext) = self.code.as_mut().and_then(|code| code.ext.as_mut()) else {
            return;
        };
        ext.navigation_loading = None;
        ext.navigation_origin = None;
        if ext.picker.as_ref().is_some_and(|picker| picker.loading) {
            ext.picker = None;
            cx.notify();
        }
    }
    fn cancel_navigation(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(ext) = self.code.as_mut().and_then(|code| code.ext.as_mut()) else {
            return false;
        };
        let active = ext.navigation.take().is_some()
            | ext.navigation_loading.take().is_some()
            | ext.navigation_origin.take().is_some()
            | ext.picker.as_ref().is_some_and(|picker| picker.loading);
        if ext.picker.as_ref().is_some_and(|picker| picker.loading) {
            ext.picker = None;
        }
        if active {
            cx.notify();
        }
        active
    }
    fn open_loading_picker(
        &mut self,
        anchor: usize,
        message: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self.picker_position(anchor);
        // Embedded so the editor keeps focus while waiting: Escape, caret
        // moves and edits still reach the editor and cancel the request.
        let menu = cx.new(|cx| {
            Menu::embedded("Loading", vec![MenuItem::Note(message)], cx).width(NOTE_POPUP_WIDTH)
        });
        let events = cx.subscribe_in(&menu, window, |this, _, _: &MenuEvent, _, cx| {
            this.cancel_navigation(cx);
        });
        if let Some(code) = &mut self.code {
            code.ext_mut().picker = Some(Picker {
                menu,
                position,
                origin: anchor,
                targets: Vec::new(),
                usages: None,
                loading: true,
                _events: events,
            });
        }
        cx.notify();
    }
    fn begin_navigation_loading(
        &mut self,
        anchor: usize,
        message: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = (self.cursor(), self.content.clone());
        let already_loading = self
            .code
            .as_ref()
            .and_then(|code| code.ext.as_ref())
            .and_then(|ext| ext.picker.as_ref())
            .is_some_and(|picker| picker.loading);
        if let Some(code) = &mut self.code {
            let ext = code.ext_mut();
            ext.navigation_loading = None;
            ext.navigation_origin = Some(origin.clone());
        }
        if already_loading {
            self.open_loading_picker(anchor, message, window, cx);
            return;
        }
        let timer = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(NAVIGATION_LOADING_DELAY)
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let still_waiting = this
                    .code
                    .as_ref()
                    .and_then(|code| code.ext.as_ref())
                    .is_some_and(|ext| {
                        ext.navigation.is_some() && ext.navigation_origin.as_ref() == Some(&origin)
                    })
                    && this.cursor() == origin.0
                    && this.content == origin.1;
                if still_waiting {
                    this.open_loading_picker(anchor, message, window, cx);
                }
            });
        });
        if let Some(code) = &mut self.code {
            code.ext_mut().navigation_loading = Some(timer);
        }
    }
    fn definition_at(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.link_provider() else {
            return;
        };
        let ask_at = self.symbol_offset(at).unwrap_or(at);
        let open = self.open_buffers(cx);
        let symbol = links::word_at(&self.content, at)
            .map(|range| self.content[range].to_owned())
            .unwrap_or_default();
        let loading: SharedString = if symbol.is_empty() {
            "Looking up…".into()
        } else {
            format!("Looking up {symbol}…").into()
        };
        let task = self.ask(
            ask_at,
            Duration::ZERO,
            window,
            cx,
            move |position, cx| {
                let targets = provider.targets(position, cx);
                // Finding each target's line reads files.
                cx.background_executor()
                    .spawn(async move { links::resolve(targets.await, open) })
            },
            move |this, targets: Vec<ResolvedTarget>, window, cx| {
                if this.on_definition(at, &targets) {
                    this.usages_at(at, true, window, cx);
                    return;
                }
                if let Some(ext) = this.code.as_mut().and_then(|code| code.ext.as_mut()) {
                    ext.navigation = None;
                }
                this.clear_navigation_loading(cx);
                match targets.as_slice() {
                    [] => {}
                    [only] => this.jump(at, &only.location, window, cx),
                    _ => this.open_picker(at, "Definitions", targets, window, cx),
                }
            },
        );
        if let Some(code) = &mut self.code {
            code.ext_mut().navigation = Some(task);
        }
        self.begin_navigation_loading(at, loading, window, cx);
    }
    pub(in crate::input) fn navigation_provider(&self) -> Option<Rc<dyn NavigationProvider>> {
        let ext = self.code.as_ref()?.ext.as_ref()?;
        ext.providers.navigation.clone()
    }
    pub(in crate::input) fn go_to_declaration(
        &mut self,
        _: &GoToDeclaration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(Navigation::Declaration, window, cx);
    }
    pub(in crate::input) fn go_to_type_definition(
        &mut self,
        _: &GoToTypeDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(Navigation::TypeDefinition, window, cx);
    }
    pub(in crate::input) fn go_to_implementation(
        &mut self,
        _: &GoToImplementation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(Navigation::Implementation, window, cx);
    }
    /// Jumps to the one place `kind` leads, lists several, and says so when
    /// there is none.
    fn navigate(&mut self, kind: Navigation, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.navigation_provider() else {
            cx.propagate();
            return;
        };
        let open = self.open_buffers(cx);
        let at = self.cursor();
        let task = self.ask(
            at,
            Duration::ZERO,
            window,
            cx,
            move |position, cx| {
                let found = provider.locate(kind, position, cx);
                cx.background_executor()
                    .spawn(async move { found.await.map(|targets| links::resolve(targets, open)) })
            },
            move |this, found: Result<Vec<ResolvedTarget>, String>, window, cx| match found {
                Ok(targets) => match targets.as_slice() {
                    [] => cx.emit(EditorNotice(format!("No {} found", kind.singular()))),
                    [only] => this.jump(at, &only.location, window, cx),
                    _ => this.open_picker(at, kind.plural(), targets, window, cx),
                },
                Err(message) => cx.emit(EditorNotice(message)),
            },
        );
        if let Some(code) = &mut self.code {
            code.ext_mut().navigation = Some(task);
        }
    }
    fn usages_at(
        &mut self,
        at: usize,
        prefer_popup: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(provider), Some(code)) = (self.references_provider(), &self.code) else {
            return;
        };
        let ask_at = self.symbol_offset(at).unwrap_or(at);
        let path = code.document().path.clone();
        let open = self.open_buffers(cx);
        let symbol = links::word_at(&self.content, at)
            .map(|range| self.content[range].to_owned())
            .unwrap_or_default();
        let loading: SharedString = if symbol.is_empty() {
            "Finding usages…".into()
        } else {
            format!("Finding usages of {symbol}…").into()
        };
        let origin = Location::of(&path, &self.content, at);
        let task = self.ask(
            ask_at,
            Duration::ZERO,
            window,
            cx,
            move |position, cx| {
                let targets = provider.references(position, cx);
                cx.background_executor()
                    .spawn(async move { links::resolve(targets.await, open) })
            },
            move |this, mut targets: Vec<ResolvedTarget>, window, cx| {
                if let Some(ext) = this.code.as_mut().and_then(|code| code.ext.as_mut()) {
                    ext.navigation = None;
                }
                this.clear_navigation_loading(cx);
                if prefer_popup {
                    // When invoked on the declaration itself, drop it even if
                    // the server ignored `includeDeclaration: false`.
                    targets.retain(|target| !this.target_on_word(at, target));
                }
                let references = References {
                    symbol,
                    origin,
                    targets,
                };
                let handler = crate::code_editor::hub(cx).read(cx).references_handler();
                if !prefer_popup
                    && handler
                        .as_ref()
                        .is_some_and(|handle| handle(&references, false, window, cx))
                {
                    return;
                }
                this.open_usages_picker(at, references, handler.is_some(), window, cx);
            },
        );
        if let Some(code) = &mut self.code {
            code.ext_mut().navigation = Some(task);
        }
        self.begin_navigation_loading(at, loading, window, cx);
    }
    /// Goes to a place and records the move from the symbol at `origin`, in
    /// this file directly and in another through the application's file
    /// route.
    fn jump(&mut self, origin: usize, to: &Location, window: &mut Window, cx: &mut Context<Self>) {
        let Some(code) = &self.code else {
            return;
        };
        let path = code.document().path.clone();
        let from = Location::of(&path, &self.content, origin);
        crate::code_editor::hub(cx).update(cx, |hub, cx| hub.jump(from, to.clone(), cx));
        self.clear_link(cx);
        if to.path == path {
            let at = to.offset_in(&self.content);
            self.select_range(at..at, cx);
            window.focus(&self.focus, cx);
        } else {
            crate::code_editor::open_location(to, window, cx);
        }
    }
    fn open_picker(
        &mut self,
        anchor: usize,
        label: &'static str,
        targets: Vec<ResolvedTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(code) = &self.code else {
            return;
        };
        let root = code.document().root.clone();
        let items: Vec<MenuItem> = if targets.is_empty() {
            vec![MenuItem::Note("Nothing found".into())]
        } else {
            targets
                .iter()
                .enumerate()
                .map(|(n, target)| target_row(n, target, &root))
                .collect()
        };
        self.open_picker_with(
            anchor,
            label,
            PICKER_WIDTH,
            items,
            targets,
            None,
            window,
            cx,
        );
    }
    fn open_usages_picker(
        &mut self,
        anchor: usize,
        references: References,
        has_handler: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(code) = &self.code else {
            return;
        };
        if references.targets.is_empty() {
            let note: SharedString = if references.symbol.is_empty() {
                "No usages found".into()
            } else {
                format!("No usages of {} found", references.symbol).into()
            };
            self.open_picker_with(
                anchor,
                "Usages",
                NOTE_POPUP_WIDTH,
                vec![MenuItem::Note(note)],
                Vec::new(),
                None,
                window,
                cx,
            );
            return;
        }
        let root = code.document().root.clone();
        let shown = USAGES_PAGE.min(references.targets.len());
        let usages = UsagesPicker {
            symbol: references.symbol,
            origin: references.origin,
            shown,
            has_handler,
        };
        let items = usages_picker_items(&usages, &references.targets, &root);
        self.open_picker_with(
            anchor,
            "Usages",
            USAGES_WIDTH,
            items,
            references.targets,
            Some(usages),
            window,
            cx,
        );
    }
    #[allow(clippy::too_many_arguments)]
    fn open_picker_with(
        &mut self,
        anchor: usize,
        label: &'static str,
        width: f32,
        items: Vec<MenuItem>,
        targets: Vec<ResolvedTarget>,
        usages: Option<UsagesPicker>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self.picker_position(anchor);
        let menu = cx.new(|cx| Menu::new(label, items, window, cx).width(width));
        let events = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, window, cx| {
            if let MenuEvent::Picked(id, _) = event
                && id.as_ref() == MORE_USAGES_ID
            {
                let Some(code) = &mut this.code else {
                    return;
                };
                let root = code.document().root.clone();
                if let Some(picker) = code.ext.as_mut().and_then(|ext| ext.picker.as_mut())
                    && let Some(usages) = picker.usages.as_mut()
                {
                    usages.shown = (usages.shown + USAGES_PAGE).min(picker.targets.len());
                    let items = usages_picker_items(usages, &picker.targets, &root);
                    let menu = picker.menu.clone();
                    menu.update(cx, |menu, cx| menu.replace_items(items, cx));
                }
                cx.notify();
                return;
            }
            let picker = this
                .code
                .as_mut()
                .and_then(|code| code.ext.as_mut())
                .and_then(|ext| ext.picker.take());
            if let (MenuEvent::Picked(id, _), Some(picker)) = (event, picker) {
                if id.as_ref() == OPEN_USAGES_TAB_ID {
                    if let Some(usages) = picker.usages
                        && let Some(handler) =
                            crate::code_editor::hub(cx).read(cx).references_handler()
                    {
                        let references = References {
                            symbol: usages.symbol,
                            origin: usages.origin,
                            targets: picker.targets,
                        };
                        handler(&references, true, window, cx);
                    }
                } else if let Some(target) =
                    id.parse::<usize>().ok().and_then(|n| picker.targets.get(n))
                {
                    this.jump(picker.origin, &target.location, window, cx);
                }
            }
            cx.notify();
        });
        if let Some(code) = &mut self.code {
            code.ext_mut().picker = Some(Picker {
                menu,
                position,
                origin: anchor,
                targets,
                usages,
                loading: false,
                _events: events,
            });
        }
        cx.notify();
    }
    pub(super) fn open_gutter_menu(
        &mut self,
        menu: crate::code_editor::GutterMenu,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_pick = menu.on_pick;
        let (label, items, width) = (menu.label, menu.items, menu.width);
        let menu = cx.new(|cx| Menu::new(label, items, window, cx).width(width));
        let events = cx.subscribe_in(
            &menu,
            window,
            move |this, _, event: &MenuEvent, window, cx| {
                if let Some(code) = &mut this.code {
                    code.ext_mut().gutter_menu = None;
                }
                if let MenuEvent::Picked(id, _) = event {
                    let (id, on_pick) = (id.clone(), on_pick.clone());
                    // After this update, so the provider may reach the editor.
                    window.defer(cx, move |window, cx| on_pick(&id, window, cx));
                }
                cx.notify();
            },
        );
        if let Some(code) = &mut self.code {
            code.ext_mut().gutter_menu = Some(GutterMenuState {
                menu,
                position,
                _events: events,
            });
        }
        cx.notify();
    }
    #[cfg(test)]
    pub(crate) fn gutter_menu_open(&self) -> bool {
        (self.code.as_ref())
            .and_then(|code| code.ext.as_ref())
            .is_some_and(|ext| ext.gutter_menu.is_some())
    }
    #[cfg(test)]
    pub(crate) fn picker_targets(&self) -> Option<&[ResolvedTarget]> {
        let picker = self.code.as_ref()?.ext.as_ref()?.picker.as_ref()?;
        (!picker.loading).then_some(picker.targets.as_slice())
    }
    #[cfg(test)]
    pub(crate) fn picker_menu(&self) -> Option<Entity<Menu>> {
        let picker = self.code.as_ref()?.ext.as_ref()?.picker.as_ref()?;
        Some(picker.menu.clone())
    }
    #[cfg(test)]
    pub(crate) fn picker_loading(&self, cx: &App) -> Option<String> {
        let picker = self.code.as_ref()?.ext.as_ref()?.picker.as_ref()?;
        picker
            .loading
            .then(|| picker.menu.read(cx).notes().into_iter().next())
            .flatten()
    }

    fn probe_hover(
        &mut self,
        word: Option<(usize, Range<usize>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = word.as_ref().map(|(_, range)| range.clone());
        let Some(ext) = self.code.as_mut().and_then(|code| code.ext.as_mut()) else {
            return;
        };
        // Still on what the popover is about.
        if let (Some(hover), Some(range)) = (&ext.hover, &range)
            && hover.range.start <= range.start
            && range.end <= hover.range.end
        {
            return;
        }
        if ext.hover_probe == range {
            return;
        }
        // A hover opened with the key command belongs to the caret: the
        // mouse passing over blank space does not take it away.
        if ext.hover_pinned && range.is_none() {
            return;
        }
        ext.hover_pinned = false;
        ext.hover_probe = range;
        ext.hover_task = None;
        if ext.hover.take().is_some() {
            cx.notify();
        }
        if let Some((at, range)) = word {
            self.request_hover(at, range, HOVER_DELAY, window, cx);
        }
    }
    fn request_hover(
        &mut self,
        at: usize,
        range: Range<usize>,
        delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(code) = &self.code else {
            return;
        };
        let provider = code
            .ext
            .as_ref()
            .and_then(|ext| ext.providers.hover.clone());
        // What outside diagnostics say about this place leads the popover.
        let mut notes = String::new();
        for item in self.external_diagnostics() {
            if item.range.start <= at && at <= item.range.end {
                if !notes.is_empty() {
                    notes.push_str("\n\n");
                }
                notes.push_str(item.label());
            }
        }
        if provider.is_none() && notes.is_empty() {
            return;
        }
        let asked = range.clone();
        let task = self.ask(
            at,
            delay,
            window,
            cx,
            move |position, cx| match provider {
                Some(provider) => provider.hover(position, cx),
                None => Task::ready(None),
            },
            move |this, hover, _, cx| {
                let Some(ext) = this.code.as_mut().and_then(|code| code.ext.as_mut()) else {
                    return;
                };
                if ext.hover_probe.as_ref() != Some(&asked) {
                    return;
                }
                let mut text = notes;
                let mut range = asked;
                if let Some(hover) = hover {
                    if !text.is_empty() && !hover.markdown.trim().is_empty() {
                        text.push_str("\n\n---\n\n");
                    }
                    text.push_str(&hover.markdown);
                    range = hover.range.unwrap_or(range);
                }
                if !text.trim().is_empty() {
                    ext.hover = Some(HoverPopup {
                        range,
                        doc: Document::new(&text),
                    });
                    cx.notify();
                }
            },
        );
        if let Some(code) = &mut self.code {
            code.ext_mut().hover_task = Some(task);
        }
    }
    pub(in crate::input) fn show_hover(
        &mut self,
        _: &ShowHover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only an editor something is installed on answers the key.
        let Some(ext) = self.code.as_mut().and_then(|code| code.ext.as_mut()) else {
            cx.propagate();
            return;
        };
        let at = self.selection.end.min(self.content.len());
        let range = links::word_at(&self.content, at).unwrap_or(at..at);
        ext.hover = None;
        ext.hover_pinned = true;
        ext.hover_probe = Some(range.clone());
        self.request_hover(at, range, Duration::ZERO, window, cx);
    }
    #[cfg(any(test, feature = "selftest"))]
    pub(crate) fn hover_text(&self) -> Option<(Range<usize>, SharedString)> {
        let hover = self.code.as_ref()?.ext.as_ref()?.hover.as_ref()?;
        Some((hover.range.clone(), hover.doc.text.clone()))
    }

    pub(super) fn request_signature(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self
            .code
            .as_ref()
            .and_then(|code| code.ext.as_ref())
            .and_then(|ext| ext.providers.signature.clone())
        else {
            return;
        };
        let at = self.cursor();
        let task = self.ask(
            at,
            SIGNATURE_DELAY,
            window,
            cx,
            move |position, cx| provider.signature(position, cx),
            move |this, signature, _, cx| {
                if this.cursor() != at {
                    return;
                }
                if let Some(ext) = this.code.as_mut().and_then(|code| code.ext.as_mut()) {
                    ext.signature_live = signature.is_some();
                    ext.signature = signature.map(|signature| SignaturePopup { signature });
                    cx.notify();
                }
            },
        );
        if let Some(code) = &mut self.code {
            let ext = code.ext_mut();
            ext.signature_live = true;
            ext.signature_task = Some(task);
        }
    }
    pub(in crate::input) fn show_signature(
        &mut self,
        _: &ShowSignature,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let installed = self
            .code
            .as_ref()
            .and_then(|code| code.ext.as_ref())
            .is_some_and(|ext| ext.providers.signature.is_some());
        if installed {
            self.request_signature(window, cx);
        } else {
            cx.propagate();
        }
    }
    #[cfg(any(test, feature = "selftest"))]
    pub(crate) fn signature_shown(&self) -> Option<&Signature> {
        let popup = self.code.as_ref()?.ext.as_ref()?.signature.as_ref()?;
        Some(&popup.signature)
    }

    /// Escape closes in-flight navigation and the hover/signature popovers before anything else.
    pub(super) fn dismiss_popovers(&mut self, cx: &mut Context<Self>) -> bool {
        let nav = self.cancel_navigation(cx);
        let Some(ext) = self.code.as_mut().and_then(|code| code.ext.as_mut()) else {
            return nav;
        };
        let open = nav || ext.hover.is_some() || ext.signature.is_some();
        ext.hover = None;
        ext.hover_pinned = false;
        ext.hover_probe = None;
        ext.hover_task = None;
        ext.signature = None;
        ext.signature_task = None;
        ext.signature_live = false;
        if open {
            cx.notify();
        }
        open
    }

    fn hover_popover(&self) -> Option<AnyElement> {
        let hover = self.code.as_ref()?.ext.as_ref()?.hover.as_ref()?;
        let (x, y, viewport) = self.popover_anchor(hover.range.start)?;
        let longest = hover
            .doc
            .text
            .lines()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0);
        // A code block is wider than its characters: it has its own padding
        // and a line number, and it scrolls instead of wrapping, so a width
        // that is short by a few characters hides the end of a type.
        let width = (longest as f32 * 7.4 + 64.)
            .clamp(160., 480.)
            .min((viewport.width.as_f32() - 8.).max(1.));
        let left = x.clamp(4., (viewport.width.as_f32() - width - 4.).max(4.));
        // Above the line, as the caret's own popovers go below it; under a
        // line too close to the top to fit one.
        let below = y < 120.;
        Some(
            surface()
                .id("editor-hover")
                .occlude()
                .absolute()
                .left(px(left))
                .w(px(width))
                .max_h(px(220.))
                .overflow_y_scroll()
                .px_2()
                .py_1p5()
                .map(|d| {
                    if below {
                        d.top(px(y + self.line_height + 2.))
                    } else {
                        d.bottom(px(viewport.height.as_f32() - y + 2.))
                    }
                })
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(hover.doc.render("editor-hover"))
                .into_any_element(),
        )
    }
    fn signature_popover(&self) -> Option<AnyElement> {
        let popup = self.code.as_ref()?.ext.as_ref()?.signature.as_ref()?;
        let signature = &popup.signature;
        let (x, y, viewport) = self.popover_anchor(self.cursor())?;
        let label = &signature.label;
        let active = signature
            .active
            .and_then(|n| signature.parameters.get(n))
            .filter(|range| {
                range.start < range.end
                    && label.is_char_boundary(range.start)
                    && label.is_char_boundary(range.end)
                    && range.end <= label.len()
            });
        let text = StyledText::new(label.clone()).with_highlights(active.map(|range| {
            (
                range.clone(),
                HighlightStyle {
                    color: Some(crate::theme::accent_color()),
                    font_weight: Some(gpui::FontWeight::BOLD),
                    ..Default::default()
                },
            )
        }));
        let width = (label.chars().count() as f32 * 7.4 + 24.)
            .clamp(120., 520.)
            .min((viewport.width.as_f32() - 8.).max(1.));
        let left = x.clamp(4., (viewport.width.as_f32() - width - 4.).max(4.));
        let below = y < 60.;
        Some(
            surface()
                .id("editor-signature")
                .absolute()
                .left(px(left))
                .w(px(width))
                .px_2()
                .py_1()
                .map(|d| {
                    if below {
                        d.top(px(y + self.line_height + 2.))
                    } else {
                        d.bottom(px(viewport.height.as_f32() - y + 2.))
                    }
                })
                .child(
                    div()
                        .font_family(crate::fonts::mono())
                        .text_color(crate::theme::content(0.75))
                        .child(text),
                )
                .when_some(
                    signature
                        .documentation
                        .as_ref()
                        .and_then(|text| text.lines().find(|line| !line.trim().is_empty()))
                        .map(|line| line.trim().to_owned()),
                    |d, line| {
                        d.child(
                            div()
                                .text_size(px(11.))
                                .text_color(crate::theme::content(0.5))
                                .truncate()
                                .child(line),
                        )
                    },
                )
                .into_any_element(),
        )
    }
    /// Everything the extension points draw above the text.
    pub(in crate::input) fn code_popovers(&self, cx: &App) -> Vec<AnyElement> {
        let Some(ext) = self.code.as_ref().and_then(|code| code.ext.as_ref()) else {
            return Vec::new();
        };
        self.gutter_tooltip()
            .into_iter()
            .chain(self.hover_popover())
            .chain(self.signature_popover())
            .chain(ext.picker.as_ref().map(|picker| {
                menu_popover(&picker.menu, Anchor::Point(picker.position), cx)
                    .max_height(PICKER_MAX_HEIGHT)
                    .without_animation()
                    .into_any_element()
            }))
            .chain(ext.gutter_menu.as_ref().map(|open| {
                menu_popover(&open.menu, Anchor::Point(open.position), cx)
                    .without_animation()
                    .into_any_element()
            }))
            .collect()
    }
}

fn target_row(n: usize, target: &ResolvedTarget, root: &Path) -> MenuItem {
    let path = &target.location.path;
    let shown = path.strip_prefix(root).unwrap_or(path);
    let row = MenuAction::new(
        n.to_string(),
        format!("{}:{}", shown.display(), target.location.line),
    );
    if target.text.is_empty() {
        row.into()
    } else {
        row.description(target.text.clone()).into()
    }
}

fn usage_file_name(path: &Path, root: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned()
        })
}

fn usage_column_widths(targets: &[ResolvedTarget], root: &Path) -> (f32, f32) {
    let max_name = targets
        .iter()
        .map(|target| usage_file_name(&target.location.path, root).chars().count())
        .max()
        .unwrap_or(0);
    let max_digits = targets
        .iter()
        .map(|target| target.location.line.to_string().len())
        .max()
        .unwrap_or(1);
    let name_width = (max_name as f32 * 7.2 + 8.).clamp(80., 180.);
    let line_width = (max_digits as f32 * 7. + 4.).max(24.);
    (name_width, line_width)
}

fn usage_row(
    n: usize,
    target: &ResolvedTarget,
    root: &Path,
    name_width: f32,
    line_width: f32,
) -> MenuItem {
    let path = &target.location.path;
    let name = usage_file_name(path, root);
    let relative = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned();
    MenuAction::new(n.to_string(), name.clone())
        .file_icon(name)
        .columns(RowColumns {
            label_width: name_width,
            meta_width: line_width,
            meta: target.location.line.to_string().into(),
            text: target.text.clone().into(),
        })
        .footer(relative)
        .into()
}

fn usage_count_label(shown: usize, total: usize) -> SharedString {
    if shown < total {
        format!("{shown}+ usages").into()
    } else if total == 1 {
        "1 usage".into()
    } else {
        format!("{total} usages").into()
    }
}

fn usages_picker_items(
    usages: &UsagesPicker,
    targets: &[ResolvedTarget],
    root: &Path,
) -> Vec<MenuItem> {
    let title: SharedString = if usages.symbol.is_empty() {
        "Usages".into()
    } else {
        format!("Usages of {}", usages.symbol).into()
    };
    let shown = usages.shown.min(targets.len());
    let count = usage_count_label(shown, targets.len());
    let heading = if usages.has_handler {
        MenuItem::HeadingButton(
            title,
            count,
            RowButton::icon(OPEN_USAGES_TAB_ID, "panel-right", "Open in Usages Tab"),
        )
    } else {
        MenuItem::Heading(title, count)
    };
    let mut items = Vec::with_capacity(shown + 3);
    items.push(heading);
    items.push(MenuItem::Separator);
    if targets.is_empty() {
        items.push(MenuItem::Note("Nothing found".into()));
    } else {
        let (name_width, line_width) = usage_column_widths(&targets[..shown], root);
        items.extend(
            targets[..shown]
                .iter()
                .enumerate()
                .map(|(n, target)| usage_row(n, target, root, name_width, line_width)),
        );
        if shown < targets.len() {
            items.push(
                MenuAction::new(MORE_USAGES_ID, "More usages…")
                    .keep_open()
                    .into(),
            );
        }
    }
    items
}
