use super::*;
use gpui::{AnyElement, ImageSource};
use std::{ops::Range, path::PathBuf};

#[derive(Clone)]
pub(crate) struct Attachment {
    name: SharedString,
    path: Option<PathBuf>,
    mime: SharedString,
    image: bool,
    data: Option<Arc<str>>,
}

impl Attachment {
    fn from_value(mut value: serde_json::Value) -> Self {
        let path = value["path"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let name = value["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| path.as_ref()?.file_name()?.to_str().map(str::to_owned))
            .unwrap_or_else(|| "Image".into());
        let mime = value["mimeType"].as_str().unwrap_or("").to_owned();
        let image = value["kind"] == "image"
            || mime.starts_with("image/")
            || path
                .as_ref()
                .is_some_and(|path| socode_core::composer::image_mime(path).is_some());
        let data = match value["data"].take() {
            serde_json::Value::String(data) if !data.is_empty() => Some(Arc::from(data)),
            _ => None,
        };
        Self {
            name: name.into(),
            path,
            mime: mime.into(),
            image,
            data,
        }
    }

    /// Everything a chip's size depends on. Embedded image data is skipped:
    /// it can be large, and chips have a fixed size.
    pub(super) fn hash_layout(&self, state: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        (&self.name, &self.path, &self.mime, self.image).hash(state);
    }

    /// The images a phase's tools returned, named after the file a tool read
    /// when it read one.
    pub(super) fn from_tools<'a>(calls: impl IntoIterator<Item = &'a ToolCall>) -> Arc<[Self]> {
        let mut files = Vec::new();
        for call in calls {
            let input: serde_json::Value = serde_json::from_str(&call.input).unwrap_or_default();
            let read = ["file_path", "path", "filePath"]
                .iter()
                .find_map(|key| input[key].as_str())
                .and_then(|path| std::path::Path::new(path).file_name())
                .map(|name| name.to_string_lossy().into_owned());
            for image in &call.images {
                let name = match (&read, call.images.len()) {
                    (Some(name), 1) => name.clone(),
                    _ => format!("Image {}", files.len() + 1),
                };
                files.push(Self {
                    name: name.into(),
                    path: image.path.clone(),
                    mime: image.mime_type.clone().into(),
                    image: true,
                    data: image.data.as_deref().map(Arc::from),
                });
            }
        }
        files.into()
    }

    pub(super) fn from_paths(paths: &[PathBuf]) -> Arc<[Self]> {
        let value = socode_core::transcript::attachments::from_paths(paths);
        value
            .as_array()
            .into_iter()
            .flatten()
            .cloned()
            .map(Self::from_value)
            .collect()
    }
}

pub(crate) fn message(rows: &[Row], end: usize, text: &str) -> (Option<String>, Arc<[Attachment]>) {
    if let Some(manifest) = rows
        .get(end)
        .filter(|row| row.role == socode_core::transcript::attachments::ROLE)
    {
        let files: Vec<serde_json::Value> =
            serde_json::from_str(&manifest.text).unwrap_or_default();
        return (
            None,
            files.into_iter().map(Attachment::from_value).collect(),
        );
    }
    let (body, paths) = socode_core::transcript::attachments::legacy_tail(text);
    (
        (!paths.is_empty()).then(|| body.to_owned()),
        Attachment::from_paths(&paths),
    )
}

/// Where a chip's pixels come from: the transcript's embedded copy, or a file.
#[derive(Clone)]
pub(crate) enum Origin {
    Embedded(Arc<str>),
    Path(PathBuf),
}

/// Where the full-screen viewer reads a file's pixels.
fn lightbox_source(file: &Attachment) -> Option<crate::image_lightbox::Source> {
    file.data
        .as_ref()
        .map(|data| crate::image_lightbox::Source::Embedded {
            data: data.clone(),
            mime: file.mime.clone(),
        })
        .or_else(|| file.path.clone().map(crate::image_lightbox::Source::Path))
}

/// A row's images as one gallery, and where file `ix` sits in it.
fn gallery(files: &[Attachment], ix: usize) -> Option<crate::image_lightbox::Open> {
    let mut index = None;
    let items: Vec<_> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.image)
        .filter_map(|(at, file)| {
            let source = lightbox_source(file)?;
            if at == ix {
                index = Some(at);
            }
            Some((
                at,
                crate::image_lightbox::Item {
                    source,
                    alt: file.name.clone(),
                },
            ))
        })
        .collect();
    let index = index?;
    Some(crate::image_lightbox::Open {
        index: items.iter().position(|(at, _)| *at == index)?,
        items: items.into_iter().map(|(_, item)| item).collect(),
    })
}

impl Origin {
    fn of(file: &Attachment) -> Option<Self> {
        file.data
            .clone()
            .map(Self::Embedded)
            .or_else(|| file.path.clone().map(Self::Path))
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Embedded(a), Self::Embedded(b)) => Arc::ptr_eq(a, b),
            (Self::Path(a), Self::Path(b)) => a == b,
            _ => false,
        }
    }

    fn read(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::Embedded(data) => socode_core::composer::decode_image_data(data),
            Self::Path(path) => std::fs::read(path).map_err(|error| error.to_string()),
        }
    }
}

/// A chip covers 36px at up to 3x, so it keeps a sprite this tall, never the
/// full image. Opening the lightbox decodes the original separately.
const THUMBNAIL_SIDE: u32 = 108;
/// A tool's image shows as an 80px square, as Orca's transcript does.
pub(crate) const TILE_SIDE: f32 = 80.;
const TILE_PIXELS: u32 = 240;
/// A Mono chat's sent photo fits a 240px square, kept at 2x.
pub(crate) const PHOTO_SIDE: f32 = 240.;
const PHOTO_PIXELS: u32 = 480;

/// Images are decoded off-thread when their chip is first built. Releasing the
/// entity frees the GPU sprite too; GPUI keeps atlas entries until told.
pub(crate) struct Photo {
    origin: Origin,
    bytes: usize,
    mime: SharedString,
    source: Option<ImageSource>,
    /// Shown whole at its own shape, like a photo in a messaging app, rather
    /// than cropped into a square chip.
    whole: bool,
    /// A larger square crop, for the images a tool returned.
    tile: bool,
    /// The decoded sprite's pixel size, which gives a whole photo its shape.
    shape: Option<(u32, u32)>,
}

impl Photo {
    pub(crate) fn new(origin: Origin, mime: SharedString, cx: &mut Context<Self>) -> Self {
        Self::build(origin, mime, false, cx)
    }

    pub(crate) fn whole(origin: Origin, mime: SharedString, cx: &mut Context<Self>) -> Self {
        Self::build(origin, mime, true, cx)
    }

    pub(crate) fn tile(origin: Origin, mime: SharedString, cx: &mut Context<Self>) -> Self {
        let mut photo = Self::build_sized(origin, mime, false, TILE_PIXELS, cx);
        photo.tile = true;
        photo
    }

    fn build(origin: Origin, mime: SharedString, whole: bool, cx: &mut Context<Self>) -> Self {
        Self::build_sized(origin, mime, whole, THUMBNAIL_SIDE, cx)
    }

    fn build_sized(
        origin: Origin,
        mime: SharedString,
        whole: bool,
        side: u32,
        cx: &mut Context<Self>,
    ) -> Self {
        let format = match mime.as_ref() {
            "image/jpeg" | "image/jpg" => gpui::ImageFormat::Jpeg,
            "image/gif" => gpui::ImageFormat::Gif,
            "image/webp" => gpui::ImageFormat::Webp,
            "image/svg+xml" => gpui::ImageFormat::Svg,
            "image/bmp" => gpui::ImageFormat::Bmp,
            "image/tiff" => gpui::ImageFormat::Tiff,
            _ => gpui::ImageFormat::Png,
        };
        let read = origin.clone();
        let work = cx.background_executor().spawn(async move {
            let bytes = read.read()?;
            let decoded = if whole {
                socode_core::composer::fit_bgra(&bytes, PHOTO_PIXELS)
            } else {
                socode_core::composer::thumbnail_bgra(&bytes, side)
            };
            Ok::<_, String>(match decoded {
                Ok(pixels) => Ok((
                    pixels.dimensions(),
                    Arc::new(gpui::RenderImage::new(vec![image::Frame::new(pixels)])),
                )),
                // SVG and formats the decoder lacks still go through GPUI.
                Err(_) => Err(Arc::new(gpui::Image::from_bytes(format, bytes))),
            })
        });
        cx.spawn(async move |this, cx| {
            let (shape, source) = match work.await {
                Ok(Ok((shape, sprite))) => (Some(shape), Some(ImageSource::Render(sprite))),
                Ok(Err(encoded)) => (None, Some(ImageSource::from(encoded))),
                Err(_) => (None, None),
            };
            let _ = this.update(cx, |this, cx| {
                this.shape = shape;
                this.source = source;
                cx.notify();
            });
        })
        .detach();
        cx.on_release(|this, cx| {
            if let Some(source) = this.source.take() {
                source.evict(cx);
            }
        })
        .detach();
        Self {
            bytes: match &origin {
                Origin::Embedded(data) => data.len(),
                Origin::Path(_) => 0,
            },
            origin,
            mime,
            source: None,
            whole,
            tile: false,
            shape: None,
        }
    }

    pub(crate) fn matches(&self, origin: &Origin, mime: &SharedString) -> bool {
        self.origin.same(origin) && &self.mime == mime
    }

    fn same_look(&self, look: Look) -> bool {
        (self.whole, self.tile) == (look == Look::Whole, look == Look::Tile)
    }
}

/// A whole photo's size: its own shape inside the photo square. Formats
/// decoded by GPUI, such as SVG, fill the square.
fn photo_size(shape: Option<(u32, u32)>) -> (f32, f32) {
    match shape {
        Some((w, h)) if w > 0 && h > 0 => {
            let scale = PHOTO_SIDE / w.max(h) as f32;
            ((w as f32 * scale).round(), (h as f32 * scale).round())
        }
        _ => (PHOTO_SIDE, PHOTO_SIDE),
    }
}

impl Render for Photo {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.whole {
            // AttachmentChip's `photo`: max-h-60 max-w-60 rounded-2xl.
            let (width, height) = photo_size(self.shape);
            let frame = div()
                .w(px(width))
                .h(px(height))
                .flex_shrink_0()
                .rounded(px(16.))
                .overflow_hidden();
            return match &self.source {
                Some(source) => frame
                    .child(
                        gpui::img(source.clone())
                            .size_full()
                            .rounded(px(16.))
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                    .into_any_element(),
                // Until it decodes, a quiet square holds the photo's place.
                None => frame.bg(content(0.06)).into_any_element(),
            };
        }
        if self.tile {
            let frame = div()
                .size(px(TILE_SIDE))
                .flex_shrink_0()
                .rounded(px(8.))
                .overflow_hidden()
                .border_1()
                .border_color(content(0.1))
                .bg(content(0.04));
            return match &self.source {
                Some(source) => frame
                    .child(
                        gpui::img(source.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                    .into_any_element(),
                None => frame
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("image-01", 16.))
                    .into_any_element(),
            };
        }
        if let Some(source) = &self.source {
            attachment_thumbnail(source.clone())
        } else {
            div()
                .size(px(36.))
                .flex_shrink_0()
                .rounded_lg()
                .bg(content(0.04))
                .flex()
                .items_center()
                .justify_center()
                .child(icon("file", 14.))
                .into_any_element()
        }
    }
}

impl TranscriptView {
    pub(super) fn attachment_row(
        &mut self,
        files: &[Attachment],
        key: &str,
        numbered: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let numbers = image_numbers(files);
        div()
            .flex()
            .flex_wrap()
            .gap_1p5()
            .children(files.iter().enumerate().map(|(ix, file)| {
                if file.image {
                    self.image_tile(files, key, ix, Look::Chip, cx)
                        .relative()
                        .size(px(36.))
                        .children(
                            numbers[ix]
                                .filter(|_| numbered)
                                .map(crate::theme::image_number_badge),
                        )
                        .into_any_element()
                } else {
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_1()
                        .py_1()
                        .rounded_md()
                        .bg(content(0.06))
                        .child(crate::file_icons::file_type_icon(
                            &file.name, false, false, 16.,
                        ))
                        .child(
                            div()
                                .max_w(px(140.))
                                .truncate()
                                .text_size(px(11.))
                                .child(file.name.clone()),
                        )
                        .into_any_element()
                }
            }))
            .into_any_element()
    }

    /// The images a phase's tools returned, as 80px squares under its header.
    pub(super) fn tool_image_row(
        &mut self,
        files: &[Attachment],
        key: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .debug_selector(|| "tool-images".into())
            .pt_1()
            .pb_1()
            .flex()
            .flex_wrap()
            .gap_1p5()
            .children((0..files.len()).map(|ix| {
                self.image_tile(files, &format!("tool-{key}"), ix, Look::Tile, cx)
                    .size(px(TILE_SIDE))
                    .rounded(px(8.))
                    .hover(|s| s.opacity(0.85))
                    .tooltip(crate::theme::tip(files[ix].name.clone()))
                    .into_any_element()
            }))
            .into_any_element()
    }

    /// A Mono chat's sent images, shown whole above the bubble like photos
    /// in a messaging app.
    pub(super) fn photo_row(
        &mut self,
        files: &[Attachment],
        key: &str,
        numbered: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .max_w_full()
            .flex()
            .flex_wrap()
            .justify_end()
            .gap_1p5()
            .children((0..files.len()).map(|ix| {
                self.image_tile(files, &format!("photo-{key}"), ix, Look::Whole, cx)
                    .relative()
                    .rounded(px(16.))
                    .when(numbered, |d| {
                        d.child(crate::theme::image_number_badge_inset(ix + 1, 6.))
                    })
                    .into_any_element()
            }))
            .into_any_element()
    }

    /// An image that opens full screen. Its decoded sprite is cached by `key`
    /// and position, within a bound on how many and how large.
    fn image_tile(
        &mut self,
        files: &[Attachment],
        key: &str,
        ix: usize,
        look: Look,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let file = &files[ix];
        let photo = if let Some(origin) = Origin::of(file) {
            let key = format!("{key}-{ix}");
            let cached = self
                .attachment_images
                .get(&key)
                .filter(|photo| {
                    let photo = photo.read(cx);
                    photo.matches(&origin, &file.mime) && photo.same_look(look)
                })
                .cloned();
            let photo = cached.unwrap_or_else(|| {
                let mime = file.mime.clone();
                let photo = cx.new(|cx| match look {
                    Look::Whole => Photo::whole(origin, mime, cx),
                    Look::Tile => Photo::tile(origin, mime, cx),
                    Look::Chip => Photo::new(origin, mime, cx),
                });
                self.attachment_images.insert(key.clone(), photo.clone());
                // Bound decoded image ownership while scrolling long histories.
                while self.attachment_images.len() > 32
                    || self
                        .attachment_images
                        .values()
                        .map(|photo| photo.read(cx).bytes)
                        .sum::<usize>()
                        > 64 * 1024 * 1024
                {
                    let Some(old) = self
                        .attachment_images
                        .keys()
                        .find(|old| **old != key)
                        .cloned()
                    else {
                        break;
                    };
                    self.attachment_images.remove(&old);
                }
                photo
            });
            photo.into_any_element()
        } else {
            icon("file", 16.).into_any_element()
        };
        let open = gallery(files, ix);
        div()
            .id(SharedString::from(format!("attachment-{key}-{ix}")))
            .flex_shrink_0()
            .role(Role::Button)
            .focusable()
            .debug_selector(move || format!("transcript-image-{ix}"))
            .aria_label(format!("Open {} full screen", file.name))
            .when_some(open, |d, open| {
                d.cursor(gpui::CursorStyle::PointingHand)
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        window.dispatch_action(Box::new(open.clone()), cx);
                    })
            })
            .child(photo)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Chip,
    Whole,
    Tile,
}

/// Each file's image number, as the composer numbered them for
/// `[Image #N]`; `None` for files that are not images.
pub(super) fn image_numbers(files: &[Attachment]) -> Vec<Option<usize>> {
    let mut next = 0;
    files
        .iter()
        .map(|file| {
            file.image.then(|| {
                next += 1;
                next
            })
        })
        .collect()
}

pub(super) fn image_count(files: &[Attachment]) -> usize {
    files.iter().filter(|file| file.image).count()
}

/// Number a message's images when it has several, or when its text names
/// one by `[Image #N]`.
pub(super) fn numbers_images(files: &[Attachment], text: &str) -> bool {
    let images = image_count(files);
    images > 1
        || (images == 1
            && !socode_core::composer::image_markers::live_markers(text, images).is_empty())
}

/// The prompt's `[Image #N]` markers, drawn as quiet chips in the bubble.
pub(super) fn marker_styles(
    text: &str,
    images: usize,
) -> Vec<(Range<usize>, gpui::HighlightStyle)> {
    socode_core::composer::image_markers::live_markers(text, images)
        .into_iter()
        .map(|(range, _)| {
            (
                range,
                gpui::HighlightStyle {
                    color: Some(content(0.8)),
                    // No weight change: bubble widths are measured unstyled.
                    background_color: Some(content(0.1)),
                    ..Default::default()
                },
            )
        })
        .collect()
}

/// Splits a Mono chat message's files into the images shown whole above its
/// bubble and the files that stay inside it.
pub(super) fn split_photos(files: &[Attachment]) -> (Vec<Attachment>, Vec<Attachment>) {
    files
        .iter()
        .cloned()
        .partition(|file| file.image && Origin::of(file).is_some())
}

#[cfg(test)]
mod tests {
    #[test]
    fn photos_keep_their_shape_inside_the_photo_square() {
        assert_eq!(super::photo_size(Some((1920, 1080))), (240., 135.));
        assert_eq!(super::photo_size(Some((300, 900))), (80., 240.));
        assert_eq!(super::photo_size(None), (240., 240.));
    }

    #[test]
    fn only_images_with_pixels_leave_the_bubble() {
        let files = [
            serde_json::json!({"kind": "image", "name": "shot.png", "path": "/tmp/shot.png"}),
            serde_json::json!({"kind": "image", "name": "lost.png"}),
            serde_json::json!({"name": "notes.txt", "path": "/tmp/notes.txt"}),
        ]
        .map(super::Attachment::from_value);
        let (photos, rest) = super::split_photos(&files);
        let names = |files: &[super::Attachment]| {
            files.iter().map(|f| f.name.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(names(&photos), ["shot.png"]);
        assert_eq!(names(&rest), ["lost.png", "notes.txt"]);
    }

    use gpui::{
        Context, ImageSource, ImgResourceLoader, IntoElement, Render, Resource, Styled,
        TestAppContext, Window, img, px,
    };

    struct Viewer(ImageSource);

    impl Render for Viewer {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            img(self.0.clone()).size(px(2.))
        }
    }

    #[gpui::test]
    fn evicting_a_decoded_source_frees_its_sprite(cx: &mut TestAppContext) {
        let path = std::env::temp_dir().join(format!("photo-evict-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
            .save(&path)
            .unwrap();
        let resource = Resource::Path(path.clone().into());
        let source = ImageSource::Resource(resource.clone());
        let (_view, cx) = cx.add_window_view(|_, _| Viewer(source.clone()));
        cx.run_until_parked();
        let image = cx
            .update(|_, cx| cx.fetch_asset::<ImgResourceLoader>(&resource))
            .and_then(Result::ok)
            .expect("the image should have decoded");
        assert!(cx.update(|window, _| window.has_image_atlas_entry(&image)));

        // Views release their images from outside any window update.
        let app: &TestAppContext = cx;
        app.update(|cx| source.evict(cx));
        assert!(!cx.update(|window, _| window.has_image_atlas_entry(&image)));
        assert!(!cx.update(|_, cx| source.is_asset_cached(cx)));
        let _ = std::fs::remove_file(path);
    }
}
