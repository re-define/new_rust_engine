//! Keep at most one asset window per Studio view, including while GPUI opens it.
use super::{StudioView, preview_window::AssetPreviewView};
use engine_telemetry::{ProjectSessionId, SceneAssetSummary};
use gpui::{Context, WindowHandle};

pub(super) enum Preview {
    Closed,
    Opening {
        latest: Option<SceneAssetSummary>,
    },
    Visible {
        handle: WindowHandle<AssetPreviewView>,
        last_seq: u64,
    },
}

impl StudioView {
    pub(super) fn close_preview(&mut self, cx: &mut Context<Self>) {
        if let Preview::Visible { handle, .. } =
            std::mem::replace(&mut self.preview, Preview::Closed)
        {
            // The preview may already have been closed by its own title bar.
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    pub(super) fn open_asset_preview(
        &mut self,
        session: ProjectSessionId,
        summary: SceneAssetSummary,
        cx: &mut Context<Self>,
    ) {
        if self.closing || self.project.session != Some(session) {
            return;
        }
        match &mut self.preview {
            Preview::Opening { latest } => {
                *latest = Some(summary);
                return;
            }
            Preview::Visible { handle, .. } => {
                if handle
                    .update(cx, |view, window, cx| {
                        view.set_asset(summary.clone(), window, cx);
                        window.activate_window();
                    })
                    .is_ok()
                {
                    return;
                }
            }
            Preview::Closed => {}
        }
        self.preview = Preview::Opening { latest: None };
        let opening =
            AssetPreviewView::open_window(session, summary, self.bridge.cmd_tx.clone(), cx);
        cx.spawn(async move |owner, cx| {
            let opened = opening.await;
            let accepted = owner.update(cx, |this, cx| {
                // Never consume a pending selection from a newer project.
                if this.project.session != Some(session) {
                    return false;
                }
                let Preview::Opening { latest } = &mut this.preview else {
                    return false;
                };
                let handle = match &opened {
                    Ok(handle) => *handle,
                    Err(error) => {
                        eprintln!("[Studio UI] Could not open asset preview: {error:#}");
                        this.preview = Preview::Closed;
                        return true;
                    }
                };
                let latest = latest.take();
                // Submit only the final selection after the owner and session are confirmed.
                this.preview = match handle.update(cx, |view, window, cx| {
                    if let Some(asset) = latest {
                        view.set_asset(asset, window, cx);
                    } else {
                        view.dispatch_request(cx);
                    }
                }) {
                    Ok(()) => Preview::Visible {
                        handle,
                        last_seq: 0,
                    },
                    Err(_) => Preview::Closed,
                };
                true
            });
            if !matches!(accepted, Ok(true))
                && let Ok(handle) = opened
            {
                // The main view closed or changed sessions while the window was opening.
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
    }

    pub(super) fn poll_preview(&mut self, cx: &mut Context<Self>) {
        if let Preview::Visible { handle, last_seq } = &mut self.preview {
            let frame = self.bridge.preview_rx.latest().as_deref();
            let seq = frame.map_or(0, |f| f.seq);
            if seq != *last_seq {
                *last_seq = seq;
                if handle
                    .update(cx, |view, _, cx| view.apply_frame(frame, cx))
                    .is_err()
                {
                    self.preview = Preview::Closed;
                }
            }
        }
    }
}
