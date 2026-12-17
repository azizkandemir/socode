//! Native port of `src/shared/ui/ImageLightbox.tsx`: a full-screen image
//! with a gallery bar under it (previous and next, zoom, Annotate, copy and
//! download), as a chat's images open in Orca.
use crate::input::{self, Input};
use crate::theme::{black, content, floating_fill, icon, tip, white};
use gpui::{
    AnyElement, App, Bounds, BoxShadow, ClipboardItem, Context, CursorStyle, Entity, EventEmitter,
    FocusHandle, Focusable, Image, ImageFormat, ImgResourceLoader, KeyBinding, MouseButton, Pixels,
    Point, RenderImage, Role, SharedString, Size, Subscription, Window, actions, canvas, div, img,
    point, prelude::*, px, size,
};
use socode_core::image_annotation::Mark;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Source {
    Path(PathBuf),
    Embedded { data: Arc<str>, mime: SharedString },
}

impl Source {
    fn read(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::Path(path) => std::fs::read(path).map_err(|error| error.to_string()),
            Self::Embedded { data, .. } => socode_core::composer::decode_image_data(data),
        }
    }

    fn mime(&self) -> &str {
        match self {
            Self::Embedded { mime, .. } => mime,
            Self::Path(path) => match path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("svg") => "image/svg+xml",
                Some("bmp") => "image/bmp",
                Some("tif" | "tiff") => "image/tiff",
                _ => socode_core::composer::image_mime(path).unwrap_or("image/png"),
            },
        }
    }

    fn extension(&self) -> &'static str {
        match self.mime() {
            "image/jpeg" | "image/jpg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "image/svg+xml" => "svg",
            "image/bmp" => "bmp",
            "image/tiff" => "tiff",
            _ => "png",
        }
    }
}

/// One image of the gallery and the name shown over it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub source: Source,
    pub alt: SharedString,
}

impl Item {
    /// A name to save the image under: its own when it has one.
    fn file_name(&self) -> String {
        let alt = Path::new(self.alt.as_ref());
        if alt.extension().is_some() && alt.file_name().is_some() {
            return alt.file_name().unwrap().to_string_lossy().into_owned();
        }
        if let Source::Path(path) = &self.source
            && let Some(name) = path.file_name()
        {
            return name.to_string_lossy().into_owned();
        }
        format!("image.{}", self.source.extension())
    }
}

/// Opens the viewer on `items[index]`; the bar steps through the rest.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = image_lightbox, no_json)]
pub(crate) struct Open {
    pub items: Arc<[Item]>,
    pub index: usize,
}

impl Open {
    #[cfg(test)]
    pub(crate) fn single(source: Source, alt: impl Into<SharedString>) -> Self {
        Self {
            items: Arc::from([Item {
                source,
                alt: alt.into(),
            }]),
            index: 0,
        }
    }
}

actions!(
    image_lightbox,
    [
        Close, ZoomIn, ZoomOut, ResetZoom, Previous, Next, Annotate, CopyImage, CancelNote
    ]
);

/// The viewer's keys, except while a note is typed.
const VIEWER: &str = "ImageLightbox && !ImageNote";

pub(crate) fn bind(cx: &mut App) {
    for modifier in ["cmd", "ctrl"] {
        cx.bind_keys([
            KeyBinding::new(&format!("{modifier}-+"), ZoomIn, Some("ImageLightbox")),
            KeyBinding::new(&format!("{modifier}-="), ZoomIn, Some("ImageLightbox")),
            KeyBinding::new(&format!("{modifier}--"), ZoomOut, Some("ImageLightbox")),
            KeyBinding::new(&format!("{modifier}-0"), ResetZoom, Some("ImageLightbox")),
            KeyBinding::new(&format!("{modifier}-c"), CopyImage, Some(VIEWER)),
        ]);
    }
    cx.bind_keys([
        KeyBinding::new("escape", Close, Some("ImageLightbox")),
        KeyBinding::new("escape", CancelNote, Some("ImageNote")),
        KeyBinding::new("left", Previous, Some(VIEWER)),
        KeyBinding::new("right", Next, Some(VIEWER)),
        KeyBinding::new("c", Annotate, Some(VIEWER)),
    ]);
}

const MIN_SCALE: f32 = 1.;
const MAX_SCALE: f32 = 8.;
const DOUBLE_CLICK_SCALE: f32 = 2.5;
const KEY_ZOOM_STEP: f32 = 1.25;
/// Room the bar takes under the image, and the title over it.
const CHROME: f32 = 56.;
/// A click without a drag marks a box this share of the image's short side.
const CLICK_MARK: f32 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    scale: f32,
    x: f32,
    y: f32,
}
impl View {
    const IDENTITY: Self = Self {
        scale: 1.,
        x: 0.,
        y: 0.,
    };

    fn clamp(self, viewport: Size<Pixels>, image: Size<Pixels>) -> Self {
        if self.scale <= MIN_SCALE {
            return Self::IDENTITY;
        }
        let max_x = ((image.width.as_f32() * self.scale - viewport.width.as_f32()) / 2.).max(0.);
        let max_y = ((image.height.as_f32() * self.scale - viewport.height.as_f32()) / 2.).max(0.);
        Self {
            x: self.x.clamp(-max_x, max_x),
            y: self.y.clamp(-max_y, max_y),
            ..self
        }
    }

    fn zoom_at(
        self,
        scale: f32,
        pointer: Point<Pixels>,
        viewport: Size<Pixels>,
        image: Size<Pixels>,
    ) -> Self {
        let scale = scale.clamp(MIN_SCALE, MAX_SCALE);
        let dx = pointer.x.as_f32() - viewport.width.as_f32() / 2.;
        let dy = pointer.y.as_f32() - viewport.height.as_f32() / 2.;
        let ratio = scale / self.scale;
        Self {
            scale,
            x: dx - ratio * (dx - self.x),
            y: dy - ratio * (dy - self.y),
        }
        .clamp(viewport, image)
    }
}

fn fitted_size(natural: Size<Pixels>, viewport: Size<Pixels>) -> Size<Pixels> {
    let ratio = ((viewport.width.as_f32() - 48.).max(0.) / natural.width.as_f32().max(1.))
        .min(
            (viewport.height.as_f32() - 48. - 2. * CHROME).max(0.)
                / natural.height.as_f32().max(1.),
        )
        .min(1.);
    size(natural.width * ratio, natural.height * ratio)
}

/// A point of the screen as a fraction of the image's width and height.
fn fraction(position: Point<Pixels>, bounds: Bounds<Pixels>) -> Point<f32> {
    point(
        ((position.x - bounds.left()).as_f32() / bounds.size.width.as_f32().max(1.)).clamp(0., 1.),
        ((position.y - bounds.top()).as_f32() / bounds.size.height.as_f32().max(1.)).clamp(0., 1.),
    )
}

/// The box a drag from `a` to `b` marks, or a small one around a click.
fn mark_between(a: Point<f32>, b: Point<f32>, image: Size<Pixels>) -> Mark {
    let (w, h) = (image.width.as_f32().max(1.), image.height.as_f32().max(1.));
    let dragged = (a.x - b.x).abs() * w >= 6. || (a.y - b.y).abs() * h >= 6.;
    if dragged {
        return Mark {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            width: (a.x - b.x).abs(),
            height: (a.y - b.y).abs(),
        };
    }
    let side = w.min(h) * CLICK_MARK;
    let (width, height) = ((side / w).min(1.), (side / h).min(1.));
    Mark {
        x: (b.x - width / 2.).clamp(0., 1. - width),
        y: (b.y - height / 2.).clamp(0., 1. - height),
        width,
        height,
    }
}

fn mark_bounds(mark: Mark, image: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(
        point(
            image.left() + image.size.width * mark.x,
            image.top() + image.size.height * mark.y,
        ),
        size(
            image.size.width * mark.width,
            image.size.height * mark.height,
        ),
    )
}

pub(crate) struct Closed;
/// Annotate's "Add to chat": the image with its numbered boxes burned in,
/// and each box's note in order.
pub(crate) struct Annotated {
    pub png: Vec<u8>,
    pub notes: Vec<String>,
    pub name: String,
}

struct Note {
    mark: Mark,
    text: SharedString,
}

struct Editing {
    mark: Mark,
    input: Entity<Input>,
    _submitted: Subscription,
}

#[derive(Default)]
struct Annotation {
    notes: Vec<Note>,
    drawing: Option<(Point<f32>, Point<f32>)>,
    editing: Option<Editing>,
    error: Option<SharedString>,
    sending: bool,
}

pub(crate) struct ImageLightbox {
    items: Arc<[Item]>,
    index: usize,
    image: Option<Arc<RenderImage>>,
    failed: bool,
    /// Bumped on every image change, so a late decode never shows over the
    /// image that replaced it.
    generation: usize,
    focus: FocusHandle,
    restore: Option<FocusHandle>,
    viewport: Size<Pixels>,
    image_size: Size<Pixels>,
    view: View,
    transition: Option<(View, Instant)>,
    drag: Option<(View, Point<Pixels>)>,
    annotation: Option<Annotation>,
    copied: Option<Instant>,
    notice: Option<SharedString>,
}
impl EventEmitter<Closed> for ImageLightbox {}
impl EventEmitter<Annotated> for ImageLightbox {}

impl ImageLightbox {
    pub(crate) fn new(open: Open, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let restore = window.focused(cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // GPUI keeps decoded files and atlas sprites until told; closing the
        // preview must give back the full-resolution copy.
        cx.on_release(|this, cx| this.release(cx)).detach();
        let items = if open.items.is_empty() {
            Arc::from([Item {
                source: Source::Path(PathBuf::new()),
                alt: "Image".into(),
            }])
        } else {
            open.items
        };
        let mut this = Self {
            index: open.index.min(items.len() - 1),
            items,
            image: None,
            failed: false,
            generation: 0,
            focus,
            restore,
            viewport: window.viewport_size(),
            image_size: size(px(0.), px(0.)),
            view: View::IDENTITY,
            transition: None,
            drag: None,
            annotation: None,
            copied: None,
            notice: None,
        };
        this.load(cx);
        this
    }

    /// Which image shows, and how many the gallery has.
    #[cfg(test)]
    pub(crate) fn position(&self) -> (usize, usize) {
        (self.index, self.items.len())
    }

    fn item(&self) -> &Item {
        &self.items[self.index]
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let Source::Embedded { data, mime } = &self.item().source else {
            return;
        };
        let data = data.clone();
        let format = ImageFormat::from_mime_type(mime).unwrap_or(ImageFormat::Png);
        let renderer = cx.svg_renderer();
        let work = cx.background_executor().spawn(async move {
            let bytes = socode_core::composer::decode_image_data(&data).ok()?;
            Image::from_bytes(format, bytes)
                .to_image_data(renderer)
                .ok()
        });
        cx.spawn(async move |this, cx| {
            let image = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    if let Some(image) = image {
                        cx.drop_image(image, None);
                    }
                    return;
                }
                this.failed = image.is_none();
                this.image = image;
                cx.notify();
            });
        })
        .detach();
    }

    fn release(&mut self, cx: &mut App) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image, None);
        }
        if let Source::Path(path) = &self.items[self.index].source {
            cx.remove_asset::<ImgResourceLoader>(&path.clone().into());
        }
    }

    fn show(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index == self.index || index >= self.items.len() {
            return;
        }
        self.release(cx);
        self.index = index;
        self.failed = false;
        self.image_size = size(px(0.), px(0.));
        self.view = View::IDENTITY;
        self.transition = None;
        self.drag = None;
        self.annotation = None;
        self.notice = None;
        window.focus(&self.focus, cx);
        self.load(cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.annotation.is_some() {
            return;
        }
        let index = if forward {
            self.index + 1
        } else {
            self.index.wrapping_sub(1)
        };
        self.show(index, window, cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(restore) = self.restore.take() {
            window.focus(&restore, cx);
        }
        cx.emit(Closed);
        cx.stop_propagation();
    }

    /// Escape leaves Annotate first, then the viewer.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.annotation.take().is_some() {
            window.focus(&self.focus, cx);
            cx.stop_propagation();
            cx.notify();
        } else {
            self.close(window, cx);
        }
    }

    fn displayed_view(&self) -> View {
        let Some((from, born)) = self.transition else {
            return self.view;
        };
        let t = crate::reveal::bezier(
            (born.elapsed().as_secs_f32() / 0.06).min(1.),
            0.,
            0.,
            0.58,
            1.,
        );
        View {
            scale: from.scale + (self.view.scale - from.scale) * t,
            x: from.x + (self.view.x - from.x) * t,
            y: from.y + (self.view.y - from.y) * t,
        }
    }

    fn set_view(&mut self, next: View, cx: &mut Context<Self>) {
        let next = next.clamp(self.viewport, self.image_size);
        if next != self.view {
            self.transition = self
                .drag
                .is_none()
                .then(|| (self.displayed_view(), Instant::now()));
            self.view = next;
            cx.notify();
        }
    }

    fn zoom_at(&mut self, scale: f32, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        self.set_view(
            self.view
                .zoom_at(scale, pointer, self.viewport, self.image_size),
            cx,
        );
    }

    fn zoom_key(&mut self, factor: f32, cx: &mut Context<Self>) {
        self.zoom_at(
            self.view.scale * factor,
            point(self.viewport.width / 2., self.viewport.height / 2.),
            cx,
        );
        cx.stop_propagation();
    }

    fn image_bounds(&self, view: View) -> Bounds<Pixels> {
        let dimensions = size(
            self.image_size.width * view.scale,
            self.image_size.height * view.scale,
        );
        Bounds::new(
            point(
                (self.viewport.width - dimensions.width) / 2. + px(view.x),
                (self.viewport.height - dimensions.height) / 2. + px(view.y),
            ),
            dimensions,
        )
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let source = self.item().source.clone();
        let format = ImageFormat::from_mime_type(source.mime()).unwrap_or(ImageFormat::Png);
        let work = cx.background_executor().spawn(async move { source.read() });
        cx.spawn(async move |this, cx| {
            let bytes = work.await;
            let _ = this.update(cx, |this, cx| {
                match bytes {
                    Ok(bytes) => {
                        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
                            format, bytes,
                        )));
                        this.copied = Some(Instant::now());
                        this.notice = None;
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(1500))
                                .await;
                            let _ = this.update(cx, |_, cx| cx.notify());
                        })
                        .detach();
                    }
                    Err(error) => this.notice = Some(format!("Couldn’t copy: {error}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let item = self.item().clone();
        let directory = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Downloads"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let picker = cx.prompt_for_new_path(&directory, Some(&item.file_name()));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picker.await else {
                return;
            };
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let bytes = item.source.read()?;
                    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
                    Ok::<_, String>(path)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.notice = Some(match outcome {
                    Ok(path) => format!(
                        "Saved to {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                    Err(error) => format!("Couldn’t save: {error}").into(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_annotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.annotation.take().is_none() && self.image.is_some() {
            self.drag = None;
            self.annotation = Some(Annotation::default());
        }
        self.notice = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn begin_note(&mut self, mark: Mark, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut input = Input::field("Note", "Add a comment…", content(0.35), cx);
            input.set_font_size(13.);
            input
        });
        let submitted = cx.subscribe_in(
            &input,
            window,
            |this, _, _: &input::Submitted, window, cx| this.commit_note(window, cx),
        );
        window.focus(&input.focus_handle(cx), cx);
        if let Some(annotation) = &mut self.annotation {
            annotation.error = None;
            annotation.editing = Some(Editing {
                mark,
                input,
                _submitted: submitted,
            });
        }
        cx.notify();
    }

    fn commit_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.annotation.as_mut().and_then(|a| a.editing.take()) else {
            return;
        };
        let text = editing.input.read(cx).content.clone();
        if let Some(annotation) = &mut self.annotation {
            annotation.notes.push(Note {
                mark: editing.mark,
                text,
            });
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn cancel_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(annotation) = &mut self.annotation {
            annotation.editing = None;
        }
        window.focus(&self.focus, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn remove_note(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(annotation) = &mut self.annotation
            && ix < annotation.notes.len()
        {
            annotation.notes.remove(ix);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn send_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.commit_note(window, cx);
        let Some(annotation) = &mut self.annotation else {
            return;
        };
        if annotation.sending {
            return;
        }
        if annotation.notes.is_empty() {
            annotation.error = Some("Drag over the image to mark what a note is about.".into());
            cx.notify();
            return;
        }
        annotation.sending = true;
        annotation.error = None;
        let marks: Vec<Mark> = annotation.notes.iter().map(|note| note.mark).collect();
        let notes: Vec<String> = (annotation.notes.iter())
            .map(|note| note.text.to_string())
            .collect();
        let item = self.item().clone();
        let work = cx.background_executor().spawn(async move {
            let bytes = item.source.read()?;
            socode_core::image_annotation::annotate_png(&bytes, &marks)
        });
        let name = Path::new(&self.item().file_name())
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".into());
        cx.spawn(async move |this, cx| {
            let png = work.await;
            let _ = this.update(cx, |this, cx| {
                match png {
                    Ok(png) => cx.emit(Annotated {
                        png,
                        notes,
                        name: format!("{name}-annotated.png"),
                    }),
                    Err(error) => {
                        if let Some(annotation) = &mut this.annotation {
                            annotation.sending = false;
                            annotation.error =
                                Some(format!("Couldn’t annotate this image: {error}").into());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The chat could not take the notes; they stay for another try.
    pub(crate) fn notes_failed(&mut self, message: SharedString, cx: &mut Context<Self>) {
        if let Some(annotation) = &mut self.annotation {
            annotation.sending = false;
            annotation.error = Some(message);
            cx.notify();
        }
    }

    fn mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let bounds = self.image_bounds(self.displayed_view());
        let inside = self.image.is_some() && bounds.contains(&event.position);
        if self.annotation.is_some() {
            // A click away from the image keeps the notes; Escape leaves.
            if inside {
                self.commit_note(window, cx);
                let at = fraction(event.position, bounds);
                if let Some(annotation) = &mut self.annotation {
                    annotation.drawing = Some((at, at));
                }
                cx.notify();
            }
            return;
        }
        if !inside {
            self.close(window, cx);
        } else if event.click_count == 2 {
            self.drag = None;
            if self.view.scale > MIN_SCALE {
                self.set_view(View::IDENTITY, cx);
            } else {
                self.zoom_at(DOUBLE_CLICK_SCALE, event.position, cx);
            }
        } else if self.view.scale > MIN_SCALE {
            self.transition = None;
            self.drag = Some((self.view, event.position));
            cx.notify();
        }
    }

    fn finish_drawing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((from, to)) = self.annotation.as_mut().and_then(|a| a.drawing.take()) else {
            return;
        };
        let image = self.image_bounds(self.displayed_view()).size;
        self.begin_note(mark_between(from, to, image), window, cx);
    }

    fn title(&self) -> AnyElement {
        div()
            .absolute()
            .top(px(16.))
            .left(px(20.))
            .right(px(72.))
            .h(px(36.))
            .flex()
            .items_center()
            .debug_selector(|| "image-lightbox-title".into())
            .child(
                div()
                    .truncate()
                    .text_size(px(13.))
                    .text_color(white(0.85))
                    .child(self.item().alt.clone()),
            )
            .into_any_element()
    }

    fn notes_overlay(&self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(annotation) = &self.annotation else {
            return Vec::new();
        };
        let box_for = |mark: Mark, number: Option<usize>, id: usize, cx: &mut Context<Self>| {
            let area = mark_bounds(mark, bounds);
            div()
                .absolute()
                .left(area.left())
                .top(area.top())
                .w(area.size.width)
                .h(area.size.height)
                .border_2()
                .border_color(gpui::rgb(0xff3b30))
                .rounded(px(3.))
                .when_some(number, |d, number| {
                    d.child(
                        div()
                            .id(("image-note", id))
                            .debug_selector(move || format!("image-note-{number}"))
                            .group("image-note")
                            .absolute()
                            .top(px(-10.))
                            .left(px(-10.))
                            .size(px(20.))
                            .rounded_full()
                            .bg(gpui::rgb(0xff3b30))
                            .text_color(white(1.))
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .role(Role::Button)
                            .aria_label(format!("Remove note {number}"))
                            .tooltip(tip(format!("Remove note {number}")))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_note(id, cx)))
                            .child(
                                div()
                                    .group_hover("image-note", |s| s.invisible())
                                    .child(number.to_string()),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .invisible()
                                    .group_hover("image-note", |s| s.visible())
                                    .child(icon("close", 12.).text_color(white(1.))),
                            ),
                    )
                })
                .into_any_element()
        };
        let mut layers: Vec<AnyElement> = (annotation.notes.iter().enumerate())
            .map(|(ix, note)| box_for(note.mark, Some(ix + 1), ix, cx))
            .collect();
        if let Some((from, to)) = annotation.drawing {
            layers.push(box_for(mark_between(from, to, bounds.size), None, 0, cx));
        }
        if let Some(editing) = &annotation.editing {
            let number = annotation.notes.len() + 1;
            layers.push(box_for(editing.mark, Some(number), usize::MAX, cx));
            let area = mark_bounds(editing.mark, bounds);
            const CARD_W: f32 = 280.;
            const CARD_H: f32 = 76.;
            let left = area
                .left()
                .as_f32()
                .min(self.viewport.width.as_f32() - CARD_W - 12.)
                .max(12.);
            let below = area.bottom().as_f32() + 8.;
            let top = if below + CARD_H < self.viewport.height.as_f32() - CHROME - 8. {
                below
            } else {
                (area.top().as_f32() - CARD_H - 8.).max(12.)
            };
            layers.push(
                div()
                    .id("image-note-editor")
                    .key_context("ImageNote")
                    .debug_selector(|| "image-note-editor".into())
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(CARD_W))
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .rounded_lg()
                    .bg(floating_fill())
                    .border_1()
                    .border_color(content(0.12))
                    .shadow_lg()
                    .text_color(content(1.))
                    .on_action(
                        cx.listener(|this, _: &CancelNote, window, cx| {
                            this.cancel_note(window, cx)
                        }),
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px_1()
                            .py_1()
                            .rounded_md()
                            .bg(content(0.06))
                            .child(editing.input.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(content(0.5))
                            .child(format!("Note {number} · Enter to keep · Esc to discard")),
                    )
                    .into_any_element(),
            );
        }
        layers
    }

    fn bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = |id: &'static str, label: SharedString| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .role(Role::Button)
                .aria_label(label.clone())
                .h(px(32.))
                .min_w(px(32.))
                .px_2()
                .flex()
                .items_center()
                .justify_center()
                .gap_1p5()
                .rounded_lg()
                .text_size(px(13.))
                .text_color(white(0.85))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        let separator = || div().w(px(1.)).h(px(18.)).mx_1().bg(white(0.12));
        let disabled = |d: gpui::Stateful<gpui::Div>, off: bool| {
            if off {
                d.opacity(0.35).cursor_default()
            } else {
                d.hover(|s| s.bg(white(0.1)).text_color(white(1.)))
            }
        };
        let row = div()
            .id("image-lightbox-bar")
            .debug_selector(|| "image-lightbox-bar".into())
            .role(Role::Toolbar)
            .aria_label("Image viewer")
            .flex()
            .items_center()
            .gap_0p5()
            .p_1()
            .rounded_xl()
            .border_1()
            .border_color(white(0.12))
            .bg(gpui::rgb(0x1c1c1e))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let row = if let Some(annotation) = &self.annotation {
            let count = annotation.notes.len() + usize::from(annotation.editing.is_some());
            let hint: SharedString = if let Some(error) = &annotation.error {
                error.clone()
            } else if count == 0 {
                "Drag over the image to mark something, then write a note".into()
            } else if count == 1 {
                "1 note".into()
            } else {
                format!("{count} notes").into()
            };
            row.child(
                div()
                    .px_3()
                    .max_w(px(420.))
                    .truncate()
                    .text_size(px(13.))
                    .text_color(if annotation.error.is_some() {
                        gpui::rgb(0xff8a80).into()
                    } else {
                        white(0.7)
                    })
                    .child(hint),
            )
            .child(separator())
            .child(disabled(
                button("image-annotate-cancel", "Cancel annotating".into())
                    .tooltip(tip("Cancel annotating (Esc)"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_annotate(window, cx)))
                    .child("Cancel"),
                false,
            ))
            .child({
                let send = button("image-annotate-send", "Add to chat".into())
                    .bg(white(0.9))
                    .text_color(black(0.9))
                    .tooltip(tip("Add the marked image and notes to the chat"))
                    .on_click(cx.listener(|this, _, window, cx| this.send_notes(window, cx)))
                    .child(icon("annotate", 14.).text_color(black(0.9)))
                    .child(if annotation.sending {
                        "Adding…"
                    } else {
                        "Add to chat"
                    });
                if annotation.sending || count == 0 {
                    send.opacity(0.5).cursor_default()
                } else {
                    send.hover(|s| s.bg(white(1.)).text_color(black(1.)))
                }
            })
        } else {
            let many = self.items.len() > 1;
            let zoomed = self.view.scale > MIN_SCALE;
            let copied = self
                .copied
                .is_some_and(|at| at.elapsed() < Duration::from_millis(1500));
            row.when(many, |row| {
                let first = self.index == 0;
                let last = self.index + 1 == self.items.len();
                row.child(disabled(
                    button("image-previous", "Previous image".into())
                        .tooltip(tip("Previous image (←)"))
                        .on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx)))
                        .child(icon("chevron-left", 16.).text_color(white(0.85))),
                    first,
                ))
                .child(
                    div()
                        .debug_selector(|| "image-position".into())
                        .px_1()
                        .text_size(px(13.))
                        .text_color(white(0.85))
                        .child(format!("{} / {}", self.index + 1, self.items.len())),
                )
                .child(disabled(
                    button("image-next", "Next image".into())
                        .tooltip(tip("Next image (→)"))
                        .on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx)))
                        .child(icon("chevron-right", 16.).text_color(white(0.85))),
                    last,
                ))
                .child(separator())
            })
            .child(disabled(
                button("image-zoom-in", "Zoom in".into())
                    .tooltip(tip("Zoom in"))
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_key(KEY_ZOOM_STEP, cx)))
                    .child(icon("zoom-in", 16.).text_color(white(0.85))),
                self.view.scale >= MAX_SCALE || self.image.is_none(),
            ))
            .child(disabled(
                button("image-fit", "Fit to screen".into())
                    .tooltip(tip("Fit to screen"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_view(View::IDENTITY, cx);
                        cx.stop_propagation();
                    }))
                    .child(if zoomed {
                        format!("{:.0}%", self.view.scale * 100.)
                    } else {
                        "Fit".into()
                    }),
                false,
            ))
            .child(separator())
            .child(disabled(
                button("image-annotate", "Annotate".into())
                    .tooltip(tip("Mark parts of the image and send notes to the chat"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_annotate(window, cx)))
                    .child(icon("annotate", 15.).text_color(white(0.85)))
                    .child("Annotate")
                    .child(
                        div()
                            .px(px(5.))
                            .rounded(px(4.))
                            .bg(white(0.1))
                            .text_size(px(11.))
                            .text_color(white(0.6))
                            .child("C"),
                    ),
                self.image.is_none(),
            ))
            .child(separator())
            .child(disabled(
                button("image-copy", "Copy image".into())
                    .tooltip(tip(if copied { "Copied" } else { "Copy image" }))
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx)))
                    .child(
                        icon(if copied { "check" } else { "copy" }, 16.).text_color(white(0.85)),
                    ),
                false,
            ))
            .child(disabled(
                button("image-download", "Download image".into())
                    .tooltip(tip("Download image"))
                    .on_click(cx.listener(|this, _, _, cx| this.download(cx)))
                    .child(icon("download", 16.).text_color(white(0.85))),
                false,
            ))
        };
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(20.))
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .when_some(self.notice.clone(), |d, notice| {
                d.child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(black(0.6))
                        .text_size(px(12.))
                        .text_color(white(0.85))
                        .child(notice),
                )
            })
            .child(row)
            .into_any_element()
    }
}

impl Render for ImageLightbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.image.is_none()
            && !self.failed
            && let Source::Path(path) = &self.item().source
            && let Some(result) = window.use_asset::<ImgResourceLoader>(&path.clone().into(), cx)
        {
            match result {
                Ok(image) => self.image = Some(image),
                Err(_) => self.failed = true,
            }
        }
        self.viewport = window.viewport_size();
        if let Some(image) = &self.image {
            let natural = image.size(0);
            self.image_size = fitted_size(
                size(px(natural.width.0 as f32), px(natural.height.0 as f32)),
                self.viewport,
            );
        }
        self.view = self.view.clamp(self.viewport, self.image_size);
        let view = self.displayed_view().clamp(self.viewport, self.image_size);
        if self
            .transition
            .is_some_and(|(_, born)| born.elapsed().as_secs_f32() < 0.06)
        {
            window.request_animation_frame();
        } else {
            self.transition = None;
        }
        let bounds = self.image_bounds(view);
        let zoomed = self.view.scale > MIN_SCALE;
        let annotating = self.annotation.is_some();
        let overlay = self.notes_overlay(bounds, cx);
        let title = self.title();
        let bar = self.bar(cx);
        div()
            .id("image-lightbox")
            .debug_selector(|| "image-lightbox".into())
            .role(Role::Dialog)
            .aria_label(format!("Image preview: {}", self.item().alt))
            .key_context("ImageLightbox")
            .absolute()
            .top_0()
            .left_0()
            .w(self.viewport.width)
            .h(self.viewport.height)
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &Close, window, cx| this.escape(window, cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_key(KEY_ZOOM_STEP, cx)))
            .on_action(
                cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_key(1. / KEY_ZOOM_STEP, cx)),
            )
            .on_action(cx.listener(|this, _: &ResetZoom, _, cx| {
                this.set_view(View::IDENTITY, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &Previous, window, cx| this.step(false, window, cx)))
            .on_action(cx.listener(|this, _: &Next, window, cx| this.step(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &Annotate, window, cx| this.toggle_annotate(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CopyImage, _, cx| this.copy(cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    this.mouse_down(event, window, cx)
                }),
            )
            // The click stops the release from reaching the chat below, and
            // with it this element's own mouse-up: it ends a drag here too.
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.drag = None;
                this.finish_drawing(window, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                let bounds = this.image_bounds(this.displayed_view());
                if let Some(annotation) = &mut this.annotation
                    && let Some((_, to)) = &mut annotation.drawing
                {
                    *to = fraction(event.position, bounds);
                    cx.notify();
                } else if let Some((origin, pointer)) = this.drag {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.set_view(
                            View {
                                x: origin.x + (event.position.x - pointer.x).as_f32(),
                                y: origin.y + (event.position.y - pointer.y).as_f32(),
                                ..origin
                            },
                            cx,
                        );
                    } else {
                        this.drag = None;
                        cx.notify();
                    }
                }
                cx.stop_propagation();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.drag = None;
                    this.finish_drawing(window, cx);
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.drag = None;
                    this.finish_drawing(window, cx);
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(16.));
                if event.modifiers.control || event.modifiers.platform {
                    // GPUI's wheel deltas have the opposite sign to DOM wheel deltas.
                    this.zoom_at(
                        this.view.scale * (delta.y.as_f32() * 0.01).exp(),
                        event.position,
                        cx,
                    );
                } else if this.view.scale > MIN_SCALE {
                    this.set_view(
                        View {
                            x: this.view.x + delta.x.as_f32(),
                            y: this.view.y + delta.y.as_f32(),
                            ..this.view
                        },
                        cx,
                    );
                }
                cx.stop_propagation();
            }))
            .on_pinch(cx.listener(|this, event: &gpui::PinchEvent, _, cx| {
                this.zoom_at(this.view.scale * (1. + event.delta), event.position, cx);
                cx.stop_propagation();
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    |bounds, _, window, _| {
                        let quad = gpui::fill(bounds, black(0.85));
                        #[cfg(any(target_os = "macos", target_os = "windows"))]
                        let quad = quad
                            .border_color(gpui::backdrop_blur_marker(4. * window.scale_factor()));
                        window.paint_quad(quad);
                    },
                )
                .absolute()
                .size_full(),
            )
            .when_some(self.image.clone(), |d, image| {
                d.child(
                    div()
                        .absolute()
                        .left(bounds.left())
                        .top(bounds.top())
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .debug_selector(|| "lightbox-image".into())
                        .cursor(if annotating {
                            CursorStyle::Crosshair
                        } else if !zoomed {
                            CursorStyle::PointingHand
                        } else if self.drag.is_some() {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        })
                        .shadow(vec![
                            BoxShadow::new(px(0.), px(25.), black(0.25))
                                .blur_radius(px(50.))
                                .spread_radius(px(-12.)),
                        ])
                        .child(img(image).size_full()),
                )
            })
            .children(overlay)
            .when(self.failed, |d| {
                d.child(
                    div()
                        .absolute()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(white(0.8))
                        .child("Couldn’t load image"),
                )
            })
            .child(title)
            .child(bar)
            .child(
                div()
                    .id("close-image-preview")
                    .group("image-preview-close")
                    .debug_selector(|| "close-image-preview".into())
                    .role(Role::Button)
                    .aria_label("Close image preview")
                    .tooltip(tip("Close (Esc)"))
                    .track_focus(&self.focus)
                    .absolute()
                    .top(px(16.))
                    .right(px(16.))
                    .size(px(36.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(white(0.15))
                    .bg(black(0.45))
                    .text_color(white(0.8))
                    .shadow_lg()
                    .cursor_pointer()
                    .hover(|s| s.bg(black(0.65)).text_color(white(1.)))
                    .focus_visible(|s| s.border_2().border_color(white(0.8)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
                    .child(
                        canvas(
                            |_, _, _| {},
                            |bounds, _, window, _| {
                                #[cfg(any(target_os = "macos", target_os = "windows"))]
                                window.paint_quad(
                                    gpui::fill(bounds, gpui::transparent_black())
                                        .corner_radii(px(18.))
                                        .border_color(gpui::backdrop_blur_marker(
                                            12. * window.scale_factor(),
                                        )),
                                );
                                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                                let _ = (bounds, window);
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        icon("close", 16.)
                            .text_color(white(0.8))
                            .group_hover("image-preview-close", |s| s.text_color(white(1.))),
                    ),
            )
    }
}

pub(crate) fn overlay(view: &Entity<ImageLightbox>) -> impl IntoElement {
    gpui::deferred(
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(view.clone()),
    )
    .with_priority(100)
}

#[cfg(test)]
mod tests;
