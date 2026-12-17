//! The image viewer's Annotate reaches a chat composer: the marked copy of
//! the image joins the draft as an attachment with its `[Image #N]` marker,
//! after a numbered line for each note.
use super::*;

impl Shell {
    pub(super) fn send_image_notes(
        &mut self,
        owner: Option<i64>,
        notes: &crate::image_lightbox::Annotated,
        cx: &mut Context<Self>,
    ) {
        let Some((id, view)) = owner
            .filter(|id| self.session_summaries.contains_key(id))
            .and_then(|id| Some((id, self.ensure_session(id, cx)?)))
        else {
            return self.image_notes_failed(
                "There is no chat to send the notes to. Open the image from a chat to send notes."
                    .into(),
                cx,
            );
        };
        let store = self.store.clone();
        let png = notes.png.clone();
        let name = notes.name.clone();
        let work = cx.background_executor().spawn(async move {
            // Kept with the conversation, as pasted images are.
            let dir = locked(&store)?
                .thread_attachments_dir(id)?
                .unwrap_or_else(|| std::env::temp_dir().join("socode-attachments"));
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let stem = name.trim_end_matches(".png");
            let mut path = dir.join(&name);
            let mut n = 2;
            while path.exists() {
                path = dir.join(format!("{stem}-{n}.png"));
                n += 1;
            }
            std::fs::write(&path, png).map_err(|e| e.to_string())?;
            Ok::<_, String>(path)
        });
        let text = socode_core::image_annotation::notes_text(&notes.notes);
        cx.spawn(async move |this, cx| {
            let written = work.await;
            let _ = this.update(cx, |this, cx| match written {
                Ok(path) => {
                    this.add_to_chat(id, &text, cx);
                    view.update(cx, |chat, cx| chat.attach_files(vec![path], cx));
                    this.image_lightbox = None;
                    this.pending_chat_reveal = Some(id);
                    this.pending_composer_focus = Some(id);
                    cx.notify();
                }
                Err(error) => {
                    this.image_notes_failed(format!("Couldn’t add the notes: {error}"), cx)
                }
            });
        })
        .detach();
    }

    fn image_notes_failed(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some((view, _)) = &self.image_lightbox {
            view.update(cx, |viewer, cx| viewer.notes_failed(message.into(), cx));
        }
    }
}
