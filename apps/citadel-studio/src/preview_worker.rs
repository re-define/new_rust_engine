//! Dedicated non-blocking background worker thread rendering sub-window 3D/2D asset previews
//! into BGRA8 frames with request coalescing for responsive mouse orbit/zoom.

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, unbounded};
use engine_runtime::assets::AssetRegistry;
use engine_runtime::assets::preview::{
    PreviewCamera, render_material_preview, render_mesh_preview, render_skeleton_preview,
    render_texture_preview,
};
use engine_runtime::telemetry::{AssetCategory, AssetPreviewFrame, AssetPreviewRequest};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

enum PreviewMsg {
    SetContext {
        assets: Arc<AssetRegistry>,
        dag_cache_dir: Option<PathBuf>,
    },
    Render(AssetPreviewRequest),
    Clear,
    Shutdown,
}

/// Non-blocking background worker rendering sub-window 3D/2D asset previews into BGRA8 frames.
/// Coalesces bursty mouse-orbit requests so interactive dragging always renders the latest view.
pub(crate) struct PreviewWorker {
    tx: Sender<PreviewMsg>,
    pub(crate) rx: Receiver<Option<Arc<AssetPreviewFrame>>>,
    join: Option<JoinHandle<()>>,
}

impl PreviewWorker {
    pub(crate) fn spawn(
        assets: Arc<AssetRegistry>,
        dag_cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let (tx, msg_rx) = unbounded::<PreviewMsg>();
        let (frame_tx, frame_rx) = unbounded::<Option<Arc<AssetPreviewFrame>>>();
        let join = thread::Builder::new()
            .name("studio-asset-preview".into())
            .spawn(move || {
                let mut assets = assets;
                let mut dag_cache_dir = dag_cache_dir;
                while let Ok(first) = msg_rx.recv() {
                    let mut latest_req: Option<AssetPreviewRequest> = None;
                    let mut clear = false;

                    let mut process = |msg: PreviewMsg| -> bool {
                        match msg {
                            PreviewMsg::SetContext {
                                assets: next_assets,
                                dag_cache_dir: next_dir,
                            } => {
                                assets = next_assets;
                                dag_cache_dir = next_dir;
                                latest_req = None;
                                clear = true;
                                false
                            }
                            PreviewMsg::Render(req) => {
                                latest_req = Some(req);
                                clear = false;
                                false
                            }
                            PreviewMsg::Clear => {
                                latest_req = None;
                                clear = true;
                                false
                            }
                            PreviewMsg::Shutdown => true,
                        }
                    };
                    let mut shutdown = process(first);
                    while !shutdown {
                        let Ok(extra) = msg_rx.try_recv() else {
                            break;
                        };
                        shutdown = process(extra);
                    }
                    if shutdown {
                        break;
                    }
                    if clear {
                        let _ = frame_tx.send(None);
                    }
                    if let Some(req) = latest_req {
                        let frame = render_preview_request(&assets, dag_cache_dir.as_deref(), &req)
                            .unwrap_or_else(|| AssetPreviewFrame {
                                seq: req.seq,
                                asset_id: req.asset_id,
                                category: req.category,
                                width: 0,
                                height: 0,
                                bgra8: Vec::new(),
                                stats_lines: vec!["Preview unavailable for this asset.".into()],
                            });
                        let _ = frame_tx.send(Some(Arc::new(frame)));
                    }
                }
            })?;
        Ok(Self {
            tx,
            rx: frame_rx,
            join: Some(join),
        })
    }

    pub(crate) fn set_context(
        &self,
        assets: Arc<AssetRegistry>,
        dag_cache_dir: Option<PathBuf>,
    ) {
        let _ = self.tx.send(PreviewMsg::SetContext {
            assets,
            dag_cache_dir,
        });
    }

    pub(crate) fn request(&self, req: AssetPreviewRequest) {
        let _ = self.tx.send(PreviewMsg::Render(req));
    }

    pub(crate) fn clear(&self) {
        let _ = self.tx.send(PreviewMsg::Clear);
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(PreviewMsg::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn render_preview_request(
    assets: &AssetRegistry,
    dag_cache_dir: Option<&Path>,
    req: &AssetPreviewRequest,
) -> Option<AssetPreviewFrame> {
    let cam = PreviewCamera {
        yaw: req.yaw,
        pitch: req.pitch,
        zoom: req.zoom,
        pan: req.pan,
    };
    let out = match req.category {
        AssetCategory::Mesh => render_mesh_preview(
            assets,
            req.asset_id,
            req.material_override,
            dag_cache_dir,
            req.width,
            req.height,
            cam,
            req.mode,
            req.light,
            req.show_grid,
        )?,
        AssetCategory::Material => render_material_preview(
            assets,
            req.asset_id,
            req.width,
            req.height,
            cam,
            req.mat_shape,
            req.mode,
            req.light,
            req.show_grid,
        )?,
        AssetCategory::Texture => {
            render_texture_preview(assets, req.asset_id, req.width, req.height, req.tex_channel)?
        }
        AssetCategory::Skeleton => render_skeleton_preview(
            assets,
            req.asset_id,
            req.width,
            req.height,
            cam,
            req.light,
            req.show_grid,
        )?,
    };
    Some(AssetPreviewFrame {
        seq: req.seq,
        asset_id: req.asset_id,
        category: req.category,
        width: out.width,
        height: out.height,
        bgra8: out.bgra8,
        stats_lines: out.stats_lines,
    })
}
