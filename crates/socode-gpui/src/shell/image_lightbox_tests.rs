use super::*;
use base64::Engine;
use gpui::{TestAppContext, VisualTestContext, point};

#[gpui::test]
fn image_lightbox_opens_from_composer_and_sent_images_and_restores_focus(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::input::bind(cx);
        crate::image_lightbox::bind(cx);
        cx.set_reduce_motion(true);
    });
    let (window, _, active) = super::tests::window(cx);
    let visual = &mut VisualTestContext::from_window(window.into(), cx);
    let path = std::env::temp_dir().join(format!(
        "monocode-lightbox-{}.png",
        socode_core::mono::new_id()
    ));
    std::fs::write(&path, base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap()).unwrap();
    let input = window
        .update(visual, |shell, window, cx| {
            let input = shell.sessions[&active].read(cx).input.clone();
            shell.sessions[&active].update(cx, |view, cx| {
                view.input
                    .update(cx, |input, cx| input.set_text("Keep this draft".into(), cx));
                cx.notify();
            });
            window.focus(&input.focus_handle(cx), cx);
            input
        })
        .unwrap();
    visual.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                vec![path.clone()].into(),
            ))],
        })
    });
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    visual.simulate_keystrokes(&format!("{modifier}-v"));
    visual.run_until_parked();
    visual.refresh().unwrap();
    let thumbnail = visual.debug_bounds("composer-image-0").unwrap();
    visual.simulate_click(thumbnail.center(), Default::default());
    assert_eq!(
        visual.debug_bounds("image-lightbox").unwrap().size,
        window.update(visual, |_, w, _| w.viewport_size()).unwrap()
    );
    visual.simulate_keystrokes("escape");
    assert!(visual.debug_bounds("image-lightbox").is_none());
    window
        .update(visual, |shell, w, cx| {
            assert!(input.focus_handle(cx).is_focused(w));
            // The pasted image is named at the caret, as Claude Code does.
            assert_eq!(
                input.read(cx).content.as_ref(),
                "Keep this draft [Image #1] "
            );
            assert!(shell.image_lightbox.is_none());
        })
        .unwrap();

    // The remove button overlaps the thumbnail but must not open its preview.
    let thumbnail = visual.debug_bounds("composer-image-0").unwrap();
    visual.simulate_click(
        point(thumbnail.right() - px(4.), thumbnail.top() + px(4.)),
        Default::default(),
    );
    assert!(visual.debug_bounds("composer-image-0").is_none());
    assert!(visual.debug_bounds("image-lightbox").is_none());
    // Removing the image takes its marker, leaving the draft as it was.
    window
        .update(visual, |_, _, cx| {
            assert_eq!(input.read(cx).content.as_ref(), "Keep this draft");
        })
        .unwrap();

    let data = base64::engine::general_purpose::STANDARD.encode(br##"<svg xmlns="http://www.w3.org/2000/svg" width="640" height="480"><rect width="640" height="480" fill="#4da3f5"/></svg>"##);
    window.update(visual, |shell, _, cx| {
        shell.sessions[&active].update(cx, |view, cx| {
            view.summary.has_messages = true;
            cx.notify();
        });
        let transcript = shell.sessions[&active].read(cx).transcript.clone();
        transcript.update(cx, |view, cx| view.patch(0, vec![
            socode_core::transcript::Row { role: "user".into(), text: "Look at this".into(), first: true, sent_at: None },
            socode_core::transcript::Row { role: socode_core::transcript::attachments::ROLE.into(), text: serde_json::json!([{"kind":"image", "name":"Persisted image", "mimeType":"image/svg+xml", "data":data}]).to_string(), first: true, sent_at: None },
        ], cx));
    }).unwrap();
    visual.refresh().unwrap();
    let sent = visual.debug_bounds("transcript-image-0").unwrap();
    visual.simulate_click(sent.center(), Default::default());
    assert!(visual.debug_bounds("image-lightbox").is_some());
    assert!(visual.debug_bounds("lightbox-image").is_some());
    // A press on the backdrop closes immediately, just like onMouseDown in React.
    visual.simulate_mouse_down(point(px(4.), px(4.)), MouseButton::Left, Default::default());
    visual.simulate_mouse_up(point(px(4.), px(4.)), MouseButton::Left, Default::default());
    assert!(visual.debug_bounds("image-lightbox").is_none());
    let sent = visual.debug_bounds("transcript-image-0").unwrap();
    visual.simulate_click(sent.center(), Default::default());
    let close = visual.debug_bounds("close-image-preview").unwrap();
    visual.simulate_click(close.center(), Default::default());
    assert!(visual.debug_bounds("image-lightbox").is_none());
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn a_tools_images_show_under_its_phase_and_annotate_fills_the_draft(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::input::bind(cx);
        crate::image_lightbox::bind(cx);
        cx.set_reduce_motion(true);
    });
    let (window, _, active) = super::tests::window(cx);
    let visual = &mut VisualTestContext::from_window(window.into(), cx);
    let dir = tempfile::tempdir().unwrap();
    let png = socode_core::project_appearance::png_bytes(image::RgbaImage::from_pixel(
        64,
        48,
        image::Rgba([20, 40, 60, 255]),
    ))
    .unwrap();
    let paths: Vec<_> = ["a.png", "b.png"]
        .iter()
        .map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, &png).unwrap();
            path
        })
        .collect();
    let mut read = socode_core::tool::ToolCall::new("read-1", "Read");
    read.input = serde_json::json!({"file_path": "/work/v3a.png"}).to_string();
    read.state = socode_core::tool::ToolState::Completed;
    read.images = vec![socode_core::tool::ToolImage {
        mime_type: "image/png".into(),
        path: Some(paths[0].clone()),
        data: None,
    }];
    let mut shot =
        socode_core::tool::ToolCall::new("shot-1", "mcp__socode_browser__browser_screenshot");
    shot.state = socode_core::tool::ToolState::Completed;
    shot.images = vec![socode_core::tool::ToolImage {
        mime_type: "image/png".into(),
        path: Some(paths[1].clone()),
        data: None,
    }];
    let row = |role: &str, text: String| socode_core::transcript::Row {
        role: role.into(),
        text,
        first: true,
        sent_at: None,
    };
    window
        .update(visual, |shell, _, cx| {
            shell.sessions[&active].update(cx, |view, cx| {
                view.summary.has_messages = true;
                cx.notify();
            });
            let transcript = shell.sessions[&active].read(cx).transcript.clone();
            transcript.update(cx, |view, cx| {
                view.patch(
                    0,
                    vec![
                        row("user", "Render the stills".into()),
                        row("assistant", "Rendering test stills.".into()),
                        row("tool", serde_json::to_string(&read).unwrap()),
                        row("tool", serde_json::to_string(&shot).unwrap()),
                    ],
                    cx,
                )
            });
        })
        .unwrap();
    window
        .update(visual, |shell, window, cx| {
            let input = shell.sessions[&active].read(cx).input.clone();
            window.focus(&input.focus_handle(cx), cx);
        })
        .unwrap();
    visual.run_until_parked();
    visual.refresh().unwrap();
    // Both calls' images sit under the phase's header as 80px tiles.
    let row = visual.debug_bounds("tool-images").unwrap();
    let first = visual.debug_bounds("transcript-image-0").unwrap();
    let second = visual.debug_bounds("transcript-image-1").unwrap();
    assert_eq!(first.size, gpui::size(px(80.), px(80.)));
    assert_eq!(first.top(), second.top());
    assert!(row.contains(&first.center()) && row.contains(&second.center()));

    visual.simulate_click(second.center(), Default::default());
    let viewer = window
        .update(visual, |shell, _, _| {
            shell.image_lightbox.as_ref().map(|(v, _)| v.clone())
        })
        .unwrap()
        .expect("the tile opens the viewer");
    assert_eq!(visual.read(|cx| viewer.read(cx).position()), (1, 2));
    assert!(visual.debug_bounds("image-lightbox-bar").is_some());

    // Annotate's result joins the chat's draft: the notes, then the marked
    // image with its marker, and the viewer closes.
    let marked = png.clone();
    viewer.update(visual, |_, cx| {
        cx.emit(crate::image_lightbox::Annotated {
            png: marked,
            notes: vec!["Undo click lands late".into()],
            name: "v3a-annotated.png".into(),
        })
    });
    visual.run_until_parked();
    window
        .update(visual, |shell, _, cx| {
            assert!(shell.image_lightbox.is_none());
            let chat = shell.sessions[&active].read(cx);
            let attached = chat.draft_attachments();
            assert_eq!(attached.len(), 1);
            // A name already taken in the folder gets a number.
            let name = attached[0].file_name().unwrap().to_string_lossy();
            assert!(name.starts_with("v3a-annotated") && name.ends_with(".png"));
            assert_eq!(std::fs::read(&attached[0]).unwrap(), png);
            let _ = std::fs::remove_file(&attached[0]);
            assert_eq!(
                chat.input.read(cx).content.as_ref(),
                "Notes on the numbered boxes in the attached image:\n1. Undo click lands late\n\n[Image #1] "
            );
        })
        .unwrap();
}
