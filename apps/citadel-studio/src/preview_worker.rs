//! Dedicated non-blocking background worker thread rendering sub-window 3D/2D asset previews
//! into BGRA8 frames with request coalescing for responsive mouse orbit/zoom.

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
use engine_runtime::assets::AssetRegistry;
use engine_runtime::assets::preview::{
    PreviewCamera, PreviewViewport, render_material_preview, render_mesh_preview,
    render_skeleton_preview, render_texture_preview,
};
use engine_runtime::telemetry::{AssetCategory, AssetPreviewFrame, AssetPreviewRequest};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

enum PreviewMsg {
    Render(u64, Arc<AssetRegistry>, AssetPreviewRequest),
    Shutdown,
}

/// One writer replaces the unread item, while the consumer can race to take
/// it for processing. The writer keeps a receiver for eviction, so worker
/// liveness is observed on the *reply* channel when its writer goes away.
struct LatestSender<T> {
    tx: Sender<T>,
    unread: Receiver<T>,
}

fn latest_channel<T>() -> (LatestSender<T>, Receiver<T>) {
    let (tx, rx) = bounded(1);
    (
        LatestSender {
            tx,
            unread: rx.clone(),
        },
        rx,
    )
}

impl<T> LatestSender<T> {
    fn clear(&mut self) {
        // The consumer may already have taken this superseded value.
        drop(self.unread.try_recv());
    }

    fn send(&mut self, value: T) -> Result<()> {
        self.clear();
        // Only this writer can fill the slot. Never wait for the renderer.
        self.tx
            .try_send(value)
            .map_err(|_| anyhow::anyhow!("cannot replace preview slot"))
    }
}

/// Each request pins its own registry. Clearing or switching invalidates results
/// already in flight, including replies for identically named assets.
pub(super) struct PreviewWorker {
    assets: Arc<AssetRegistry>,
    generation: u64,
    clear_pending: bool,
    tx: LatestSender<PreviewMsg>,
    rx: Receiver<(u64, Arc<AssetPreviewFrame>)>,
    join: Option<JoinHandle<()>>,
}

impl PreviewWorker {
    pub(super) fn spawn(assets: Arc<AssetRegistry>, dag_cache_dir: PathBuf) -> Result<Self> {
        let (tx, msg_rx) = latest_channel::<PreviewMsg>();
        let (mut frame_tx, rx) = latest_channel();
        let join = thread::Builder::new()
            .name("studio-asset-preview".into())
            .spawn(move || {
                while let Ok(PreviewMsg::Render(generation, assets, req)) = msg_rx.recv() {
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

    pub(super) fn request(&mut self, req: AssetPreviewRequest) -> Result<()> {
        self.tx.send(PreviewMsg::Render(
            self.generation,
            Arc::clone(&self.assets),
            req,
        ))
    }

    pub(super) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.clear_pending = true;
        self.tx.clear();
    }

    pub(super) fn publish(
        &mut self,
        bridge: &mut engine_runtime::telemetry::EngineBridgeEnd,
    ) -> Result<()> {
        let frame = match self.rx.try_recv() {
            Ok((generation, result)) if generation == self.generation => Some(result),
            Ok(_) | Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                anyhow::bail!("asset preview thread exited unexpectedly")
            }
        };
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
    let viewport = PreviewViewport {
        width: req.width,
        height: req.height,
        camera: cam,
        mode: req.mode,
        light: req.light,
        show_grid: req.show_grid,
    };
    let out = match req.category {
        AssetCategory::Mesh => render_mesh_preview(
            assets,
            req.asset_id,
            req.material_override,
            Some(dag_cache_dir),
            viewport,
        )?,
        AssetCategory::Material => {
            render_material_preview(assets, req.asset_id, req.mat_shape, viewport)?
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine_runtime::telemetry::create_ui_bridge;

    fn request(seq: u64) -> AssetPreviewRequest {
        AssetPreviewRequest {
            seq,
            asset_id: Default::default(),
            category: AssetCategory::Mesh,
            material_override: None,
            width: 480,
            height: 360,
            yaw: 0.,
            pitch: 0.,
            zoom: 1.,
            pan: [0.; 2],
            mode: Default::default(),
            light: Default::default(),
            tex_channel: Default::default(),
            mat_shape: Default::default(),
            show_grid: false,
        }
    }

    #[test]
    fn pending_preview_and_reply_are_bounded_and_late_frames_do_not_cross_sessions() -> Result<()> {
        // Drive the worker end by hand to hold one old request across the
        // context switch, without sleeps or dependence on CPU render speed.
        let (tx, pending) = latest_channel();
        let (mut finished, rx) = latest_channel();
        let first = AssetRegistry::new();
        let mut worker = PreviewWorker {
            assets: Arc::clone(&first),
            generation: 0,
            clear_pending: false,
            tx,
            rx,
            join: None,
        };
        let (mut ui, mut engine) = create_ui_bridge();
        let frame = |seq| {
            Arc::new(AssetPreviewFrame {
                seq,
                asset_id: Default::default(),
                category: AssetCategory::Mesh,
                width: 0,
                height: 0,
                bgra8: Vec::new(),
                stats_lines: vec!["unavailable".into()],
            })
        };
        for seq in 1..=256 {
            worker.request(request(seq))?;
        }
        assert_eq!(pending.len(), 1);
        let PreviewMsg::Render(generation, assets, req) = pending.try_recv()? else {
            panic!("expected a render request");
        };
        assert!(Arc::ptr_eq(&assets, &first));
        assert_eq!(req.seq, 256);
        finished.send((generation, frame(41)))?;
        let obsolete = frame(42);
        finished.send((generation, Arc::clone(&obsolete)))?;
        finished.send((generation, frame(43)))?;
        assert_eq!(Arc::strong_count(&obsolete), 1);
        worker.publish(&mut engine)?;
        assert_eq!(ui.preview_rx.latest().as_ref().unwrap().seq, 43);

        worker.request(request(257))?;
        worker.set_context(AssetRegistry::new());
        assert!(pending.is_empty());
        drop(assets);
        assert_eq!(Arc::strong_count(&first), 1);
        finished.send((generation, frame(req.seq)))?;
        worker.publish(&mut engine)?;
        assert!(ui.preview_rx.latest().is_none());

        worker.request(request(258))?;
        let PreviewMsg::Render(fresh, assets, req) = pending.try_recv()? else {
            panic!("expected the new session's render request");
        };
        assert_ne!(generation, fresh);
        assert!(Arc::ptr_eq(&assets, &worker.assets));
        finished.send((fresh, frame(req.seq)))?;
        worker.publish(&mut engine)?;
        assert_eq!(ui.preview_rx.latest().as_ref().unwrap().seq, 258);
        worker.clear();
        finished.send((fresh, frame(259)))?;
        worker.publish(&mut engine)?;
        assert!(ui.preview_rx.latest().is_none());
        Ok(())
    }

    #[test]
    fn studio_stopped_preview_worker_reports_an_error_without_panicking() -> Result<()> {
        let mut worker = PreviewWorker::spawn(AssetRegistry::new(), PathBuf::new())?;
        worker.tx.send(PreviewMsg::Shutdown).unwrap();
        worker.join.take().unwrap().join().unwrap();
        let (_ui, mut engine) = create_ui_bridge();
        worker.clear();
        assert!(worker.publish(&mut engine).is_err());
        Ok(())
    }
}
