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
    Render(u64, Arc<AssetRegistry>, AssetPreviewRequest),
    Clear,
    Shutdown,
}

/// Each request pins its own registry. Clearing or switching invalidates results
/// already in flight, including replies for identically named assets.
pub(super) struct PreviewWorker {
    assets: Arc<AssetRegistry>,
    generation: u64,
    clear_pending: bool,
    tx: Sender<PreviewMsg>,
    rx: Receiver<(u64, Arc<AssetPreviewFrame>)>,
    join: Option<JoinHandle<()>>,
}

impl PreviewWorker {
    pub(super) fn spawn(assets: Arc<AssetRegistry>, dag_cache_dir: PathBuf) -> Result<Self> {
        let (tx, msg_rx) = unbounded::<PreviewMsg>();
        let (frame_tx, rx) = unbounded();
        let join = thread::Builder::new()
            .name("studio-asset-preview".into())
            .spawn(move || {
                while let Ok(first) = msg_rx.recv() {
                    // Every message supersedes queued requests, and Shutdown is terminal.
                    let (generation, assets, req) = match msg_rx.try_iter().last().unwrap_or(first)
                    {
                        PreviewMsg::Render(generation, assets, req) => (generation, assets, req),
                        PreviewMsg::Clear => continue,
                        PreviewMsg::Shutdown => break,
                    };
                    let frame = render_preview_request(&assets, &dag_cache_dir, &req)
                        .unwrap_or_else(|| AssetPreviewFrame {
                            seq: req.seq,
                            asset_id: req.asset_id,
                            category: req.category,
                            width: 0,
                            height: 0,
                            bgra8: Vec::new(),
                            stats_lines: vec!["Preview unavailable for this asset.".into()],
                        });
                    if frame_tx.send((generation, Arc::new(frame))).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            assets,
            generation: 0,
            clear_pending: false,
            tx,
            rx,
            join: Some(join),
        })
    }

    pub(super) fn set_context(&mut self, assets: Arc<AssetRegistry>) {
        self.assets = assets;
        self.clear();
    }

    pub(super) fn request(&self, req: AssetPreviewRequest) {
        self.tx
            .send(PreviewMsg::Render(
                self.generation,
                Arc::clone(&self.assets),
                req,
            ))
            .expect("preview thread terminated while accepting requests");
    }

    pub(super) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.clear_pending = true;
        self.tx
            .send(PreviewMsg::Clear)
            .expect("preview thread terminated while clearing");
    }

    pub(super) fn publish(
        &mut self,
        bridge: &mut engine_runtime::telemetry::EngineBridgeEnd,
    ) -> Result<()> {
        let mut frame = None;
        loop {
            match self.rx.try_recv() {
                Ok((generation, result)) if generation == self.generation => frame = Some(result),
                Ok(_) => continue,
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    anyhow::bail!("asset preview thread exited unexpectedly")
                }
            }
        }
        if self.clear_pending || frame.is_some() {
            *bridge.preview_tx.write_slot_mut() = frame;
            bridge.preview_tx.publish();
            self.clear_pending = false;
        }
        Ok(())
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        // Shutdown is best effort when a failed worker has already disconnected.
        let _ = self.tx.send(PreviewMsg::Shutdown);
        if let Some(join) = self.join.take()
            && join.join().is_err()
        {
            eprintln!("[Studio] Asset preview thread panicked");
        }
    }
}

fn render_preview_request(
    assets: &AssetRegistry,
    dag_cache_dir: &Path,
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
            Some(dag_cache_dir),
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
