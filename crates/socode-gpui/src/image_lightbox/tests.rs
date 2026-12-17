use super::*;
use gpui::{
    Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext, TouchPhase, VisualTestContext,
    WindowBounds, WindowOptions,
};

#[test]
fn fit_leaves_room_for_the_title_and_bar_without_upscaling_small_images() {
    let viewport = size(px(800.), px(600.));
    assert_eq!(
        fitted_size(size(px(100.), px(50.)), viewport),
        size(px(100.), px(50.))
    );
    assert_eq!(
        fitted_size(size(px(1600.), px(800.)), viewport),
        size(px(752.), px(376.))
    );
    // 24px padding on each side, and 56px each for the title and the bar.
    assert_eq!(
        fitted_size(size(px(1200.), px(1200.)), viewport),
        size(px(440.), px(440.))
    );
}

#[test]
fn zoom_keeps_the_pointer_pixel_fixed_and_clamps_pan_and_scale() {
    let viewport = size(px(800.), px(600.));
    let image = size(px(752.), px(552.));
    let pointer = point(px(500.), px(350.));
    let zoom = View::IDENTITY.zoom_at(2.5, pointer, viewport, image);
    assert_eq!(
        zoom,
        View {
            scale: 2.5,
            x: -150.,
            y: -75.
        }
    );
    assert_eq!((100. - zoom.x) / zoom.scale, 100.);
    assert_eq!((50. - zoom.y) / zoom.scale, 50.);
    assert_eq!(zoom.zoom_at(0.1, pointer, viewport, image), View::IDENTITY);
    assert_eq!(zoom.zoom_at(100., pointer, viewport, image).scale, 8.);
    assert_eq!(
        View {
            scale: 2.,
            x: 10000.,
            y: -10000.
        }
        .clamp(viewport, image),
        View {
            scale: 2.,
            x: 352.,
            y: -252.
        }
    );
    assert_eq!(
        View {
            scale: 8.,
            x: 100.,
            y: -100.
        }
        .clamp(viewport, size(px(20.), px(10.))),
        View {
            scale: 8.,
            x: 0.,
            y: 0.
        }
    );
}

#[gpui::test]
fn lightbox_handles_keyboard_pinch_wheel_drag_double_click_and_resize(cx: &mut TestAppContext) {
    cx.update(bind);
    let window = cx.update(|cx| cx.open_window(WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)), size(px(800.), px(600.)),
        ))),
        ..Default::default()
    }, |window, cx| cx.new(|cx| {
        let mut preview = ImageLightbox::new(Open::single(Source::Path("unused.png".into()), "Test image"), window, cx);
        preview.image = Some(Image::from_bytes(ImageFormat::Svg, br##"<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="1200"><rect width="1600" height="1200" fill="#4da3f5"/></svg>"##.to_vec()).to_image_data(cx.svg_renderer()).unwrap());
        preview
    })).unwrap());
    let visual = &mut VisualTestContext::from_window(window.into(), cx);
    visual.refresh().unwrap();
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    visual.simulate_keystrokes(&format!("{modifier}-="));
    window
        .update(visual, |view, _, _| assert_eq!(view.view.scale, 1.25))
        .unwrap();
    visual.simulate_keystrokes(&format!("{modifier}--"));
    window
        .update(visual, |view, _, _| assert_eq!(view.view, View::IDENTITY))
        .unwrap();
    let pointer = point(px(500.), px(350.));
    visual.simulate_mouse_move(pointer, None, Default::default());
    visual.simulate_event(gpui::PinchEvent {
        position: pointer,
        delta: 1.,
        modifiers: Default::default(),
        phase: TouchPhase::Moved,
    });
    window
        .update(visual, |view, _, _| {
            assert_eq!(
                view.view,
                View {
                    scale: 2.,
                    x: -100.,
                    y: -50.
                }
            )
        })
        .unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: pointer,
        delta: ScrollDelta::Pixels(point(px(20.), px(-30.))),
        modifiers: Default::default(),
        touch_phase: TouchPhase::Moved,
    });
    window
        .update(visual, |view, _, _| {
            assert_eq!(
                view.view,
                View {
                    scale: 2.,
                    x: -80.,
                    y: -80.
                }
            )
        })
        .unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: pointer,
        delta: ScrollDelta::Lines(point(0., 1.)),
        modifiers: Modifiers {
            control: true,
            ..Default::default()
        },
        touch_phase: TouchPhase::Moved,
    });
    window
        .update(visual, |view, _, _| {
            assert!((view.view.scale - 2. * 0.16_f32.exp()).abs() < 0.0001)
        })
        .unwrap();
    visual.simulate_keystrokes(&format!("{modifier}-0"));
    // Double-click a real image hitbox, then drag without a CSS transition.
    visual.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: pointer,
        click_count: 2,
        modifiers: Default::default(),
        first_mouse: false,
    });
    visual.simulate_mouse_up(pointer, MouseButton::Left, Default::default());
    window
        .update(visual, |view, _, _| {
            assert_eq!(view.view.scale, 2.5);
            view.transition = None;
        })
        .unwrap();
    visual.simulate_mouse_down(pointer, MouseButton::Left, Default::default());
    visual.simulate_mouse_move(
        point(px(520.), px(360.)),
        Some(MouseButton::Left),
        Default::default(),
    );
    window
        .update(visual, |view, _, _| {
            assert_eq!(
                view.view,
                View {
                    scale: 2.5,
                    x: -130.,
                    y: -65.
                }
            );
            assert!(view.transition.is_none());
        })
        .unwrap();
    visual.simulate_mouse_up(pointer, MouseButton::Left, Default::default());
    visual.simulate_resize(size(px(1000.), px(700.)));
    visual.refresh().unwrap();
    assert_eq!(
        visual.debug_bounds("image-lightbox").unwrap().size,
        size(px(1000.), px(700.))
    );
    visual.simulate_keystrokes(&format!("{modifier}-0"));
    window
        .update(visual, |view, _, _| assert_eq!(view.view, View::IDENTITY))
        .unwrap();
    visual.update(|_, cx| {
        let mut prefs = crate::settings::Preferences::default();
        prefs
            .keybindings
            .insert("View: Zoom In".into(), Some("alt-z".into()));
        crate::settings::apply_keybindings(&prefs, cx);
    });
    visual.simulate_keystrokes(&format!("{modifier}-="));
    window
        .update(visual, |view, _, _| assert_eq!(view.view, View::IDENTITY))
        .unwrap();
    visual.simulate_keystrokes("alt-z");
    window
        .update(visual, |view, _, _| {
            assert_eq!(view.view.scale, KEY_ZOOM_STEP)
        })
        .unwrap();
}

#[gpui::test]
fn the_bar_steps_through_the_gallery_and_annotate_sends_numbered_notes(cx: &mut TestAppContext) {
    use std::{cell::RefCell, rc::Rc};
    cx.update(|cx| {
        crate::input::bind(cx);
        bind(cx);
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    let png = socode_core::project_appearance::png_bytes(image::RgbaImage::from_pixel(
        400,
        300,
        image::Rgba([0, 0, 0, 255]),
    ))
    .unwrap();
    std::fs::write(&path, &png).unwrap();
    let svg = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#4da3f5"/></svg>"##,
    );
    let items: Arc<[Item]> = Arc::from([
        Item {
            source: Source::Path(path.clone()),
            alt: "shot.png".into(),
        },
        Item {
            source: Source::Embedded {
                data: svg.into(),
                mime: "image/svg+xml".into(),
            },
            alt: "Image 2".into(),
        },
    ]);
    let window = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(800.), px(600.)),
                    ))),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| ImageLightbox::new(Open { items, index: 0 }, window, cx)),
            )
        })
        .unwrap();
    let visual = &mut VisualTestContext::from_window(window.into(), cx);
    let sent: Rc<RefCell<Vec<(Vec<String>, String, (u32, u32))>>> = Default::default();
    let closed = Rc::new(RefCell::new(0));
    let view = window.update(visual, |_, _, cx| cx.entity()).unwrap();
    let _subscriptions = visual.update(|_, cx| {
        let sent = sent.clone();
        let closed = closed.clone();
        [
            cx.subscribe(&view, move |_, event: &Annotated, _| {
                let image = image::load_from_memory(&event.png).unwrap();
                sent.borrow_mut().push((
                    event.notes.clone(),
                    event.name.clone(),
                    (image.width(), image.height()),
                ));
            }),
            cx.subscribe(&view, move |_, _: &Closed, _| *closed.borrow_mut() += 1),
        ]
    });
    visual.run_until_parked();
    visual.refresh().unwrap();
    let index = |visual: &mut VisualTestContext| window.update(visual, |v, _, _| v.index).unwrap();
    assert!(visual.debug_bounds("image-lightbox-bar").is_some());
    assert!(visual.debug_bounds("image-lightbox-title").is_some());
    // The arrow keys and the bar's buttons walk the gallery.
    visual.simulate_keystrokes("right");
    assert_eq!(index(visual), 1);
    visual.simulate_keystrokes("right");
    assert_eq!(index(visual), 1);
    visual.simulate_keystrokes("left");
    assert_eq!(index(visual), 0);
    visual.run_until_parked();
    visual.refresh().unwrap();
    let next = visual.debug_bounds("image-next").unwrap();
    visual.simulate_click(next.center(), Default::default());
    assert_eq!(index(visual), 1);
    assert_eq!(*closed.borrow(), 0);
    let previous = visual.debug_bounds("image-previous").unwrap();
    visual.simulate_click(previous.center(), Default::default());
    assert_eq!(index(visual), 0);
    visual.run_until_parked();
    visual.refresh().unwrap();
    assert!(window.update(visual, |v, _, _| v.image.is_some()).unwrap());

    // Annotate: drag a box, type its note ("c" is text there, not the
    // shortcut), keep it with Enter and send it to the chat.
    visual.simulate_keystrokes("c");
    assert!(
        window
            .update(visual, |v, _, _| v.annotation.is_some())
            .unwrap()
    );
    let image = visual.debug_bounds("lightbox-image").unwrap();
    assert_eq!(image.size, size(px(400.), px(300.)));
    let from = image.origin + point(px(100.), px(75.));
    let to = image.origin + point(px(300.), px(150.));
    visual.simulate_mouse_down(from, MouseButton::Left, Default::default());
    visual.simulate_mouse_move(to, Some(MouseButton::Left), Default::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Default::default());
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("image-note-editor").is_some());
    visual.simulate_keystrokes("c");
    visual.simulate_input("ut here");
    visual.simulate_keystrokes("enter");
    window
        .update(visual, |v, _, _| {
            let annotation = v.annotation.as_ref().unwrap();
            assert!(annotation.editing.is_none());
            assert_eq!(annotation.notes.len(), 1);
            assert_eq!(annotation.notes[0].text.as_ref(), "cut here");
            assert_eq!(
                annotation.notes[0].mark,
                Mark {
                    x: 0.25,
                    y: 0.25,
                    width: 0.5,
                    height: 0.25
                }
            );
        })
        .unwrap();
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("image-note-1").is_some());
    let send = visual.debug_bounds("image-annotate-send").unwrap();
    visual.simulate_click(send.center(), Default::default());
    visual.run_until_parked();
    assert_eq!(
        *sent.borrow(),
        [(
            vec!["cut here".to_owned()],
            "shot-annotated.png".to_owned(),
            (400, 300)
        )]
    );
    // Escape leaves Annotate before it closes the viewer.
    visual.simulate_keystrokes("escape");
    assert!(
        window
            .update(visual, |v, _, _| v.annotation.is_none())
            .unwrap()
    );
    assert_eq!(*closed.borrow(), 0);
    visual.simulate_keystrokes("escape");
    assert_eq!(*closed.borrow(), 1);
}

#[test]
fn a_click_marks_a_small_box_and_names_follow_the_file() {
    let image = size(px(400.), px(200.));
    let mark = mark_between(point(0.5, 0.5), point(0.501, 0.5), image);
    assert!((mark.width * 400. - 16.).abs() < 0.01 && (mark.height * 200. - 16.).abs() < 0.01);
    let corner = mark_between(point(0., 0.), point(0., 0.), image);
    assert_eq!((corner.x, corner.y), (0., 0.));
    let item = |source, alt: &str| Item {
        source,
        alt: alt.to_owned().into(),
    };
    assert_eq!(
        item(Source::Path("/tmp/a/v3a.png".into()), "Image 1").file_name(),
        "v3a.png"
    );
    assert_eq!(
        item(
            Source::Embedded {
                data: "".into(),
                mime: "image/jpeg".into()
            },
            "Image 1"
        )
        .file_name(),
        "image.jpg"
    );
}
