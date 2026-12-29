//! Game-thread `RvtWorld` ECS resource managing RVT volumes, decals/stamps,
//! dirty-rect invalidation, and proactive camera/actor tile preloading.

use super::abi::{
    GpuRvtStamp, RvtDirtyRect, RvtFramePacket, RvtPreloadRequest, RvtVolumeDesc, RvtVolumeId,
};
use crate::layout::rvt::{MAX_STAMPS, MAX_VOLUMES};
use glam::DVec3;
use std::collections::VecDeque;

/// World-level ECS resource managing all Runtime Virtual Texture volumes, decals/stamps,
/// dirty-rect invalidation, and proactive camera/actor tile preloading.
#[derive(Default)]
pub struct RvtWorld {
    volumes: Vec<RvtVolumeDesc>,
    static_stamps: Vec<GpuRvtStamp>,
    dynamic_stamps: VecDeque<GpuRvtStamp>,
    pending_dirty: Vec<(RvtVolumeId, RvtDirtyRect)>,
    pending_full_invalidations: Vec<RvtVolumeId>,
    pending_preloads: Vec<RvtPreloadRequest>,
    last_camera_preload_xz: Option<[f64; 2]>,
}

impl RvtWorld {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a new RVT volume (up to `RVT_MAX_VOLUMES = 4`) and return its handle.
    pub fn register_volume(&mut self, desc: RvtVolumeDesc) -> RvtVolumeId {
        assert!(
            self.volumes.len() < MAX_VOLUMES as usize,
            "exceeded RVT_MAX_VOLUMES ({MAX_VOLUMES})"
        );
        let id = RvtVolumeId(self.volumes.len() as u16);
        self.volumes.push(desc);
        self.pending_full_invalidations.push(id);
        id
    }

    /// Reserve a slot for either kind of stamp. A static addition also shrinks
    /// the dynamic ring, so resolve eviction here, never by truncating a packet.
    fn reserve_stamp(&mut self, vol: RvtVolumeId, stamp: &GpuRvtStamp) {
        debug_assert!((vol.0 as usize) < self.volumes.len());
        debug_assert_ne!(stamp_mask(stamp) & (1 << vol.0), 0);
        if self.static_stamps.len() + self.dynamic_stamps.len() == MAX_STAMPS as usize {
            // Static stamps occupy at most half the pool.
            let oldest = self.dynamic_stamps.pop_front().unwrap();
            self.mark_stamp_dirty(&oldest);
        }
        self.mark_stamp_dirty(stamp);
    }

    fn mark_stamp_dirty(&mut self, stamp: &GpuRvtStamp) {
        let mask = stamp_mask(stamp);
        let rect = stamp.world_dirty_rect();
        for i in 0..self.volumes.len() {
            if mask & (1 << i) != 0 {
                self.pending_dirty.push((RvtVolumeId(i as u16), rect));
            }
        }
    }

    /// Add a persistent world-space decal/stamp and dirty its footprint.
    pub fn add_static_stamp(&mut self, vol: RvtVolumeId, stamp: GpuRvtStamp) {
        if self.static_stamps.len() < (MAX_STAMPS as usize / 2) {
            self.reserve_stamp(vol, &stamp);
            self.static_stamps.push(stamp);
        }
    }

    /// Add a dynamic stamp, evicting the oldest dynamic stamp when full.
    pub fn add_dynamic_stamp(&mut self, vol: RvtVolumeId, stamp: GpuRvtStamp) {
        self.reserve_stamp(vol, &stamp);
        self.dynamic_stamps.push_back(stamp);
    }

    /// Clear only the requested volume, preserving any other targets of a shared stamp.
    pub fn clear_static_stamps(&mut self, vol: RvtVolumeId) {
        self.static_stamps
            .retain_mut(clear_target(vol, &mut self.pending_dirty));
    }

    pub fn clear_dynamic_stamps(&mut self, vol: RvtVolumeId) {
        self.dynamic_stamps
            .retain_mut(clear_target(vol, &mut self.pending_dirty));
    }

    /// Refresh baked inputs such as the elevation limits of a palette coating mask.
    /// The live coverage and tint of this mask are evaluated by the sampler.
    pub fn invalidate_all(&mut self, vol: RvtVolumeId) {
        if !self.pending_full_invalidations.contains(&vol) {
            self.pending_full_invalidations.push(vol);
        }
    }

    /// Proactively preload fine RVT tiles around `center_xz` within `radius_m` (UE6 `RequestPreload`).
    pub fn request_preload(
        &mut self,
        vol: RvtVolumeId,
        center_xz: [f64; 2],
        radius_m: f64,
        min_mip: u8,
    ) {
        self.pending_preloads.push(RvtPreloadRequest {
            volume: vol,
            center_xz,
            radius_m: radius_m.max(1.0),
            min_mip,
        });
    }

    /// Drain per-frame RVT commands and snapshot active stamps for the Render Thread.
    pub fn drain_frame_packet(&mut self, camera_world_pos: DVec3) -> RvtFramePacket {
        let cam_xz = [camera_world_pos.x, camera_world_pos.z];
        let mut preloads = std::mem::take(&mut self.pending_preloads);
        // Proactively warm up fine/mid tiles around the camera on initial spawn or significant movement.
        let need_cam_preload = self.last_camera_preload_xz.is_none_or(|prev| {
            let dx = cam_xz[0] - prev[0];
            let dz = cam_xz[1] - prev[1];
            dx * dx + dz * dz > 16.0
        });
        if need_cam_preload {
            self.last_camera_preload_xz = Some(cam_xz);
            for (idx, desc) in self.volumes.iter().enumerate() {
                let vol = RvtVolumeId(idx as u16);
                let span = f64::from(desc.config.world_size_m);
                preloads.push(RvtPreloadRequest {
                    volume: vol,
                    center_xz: cam_xz,
                    radius_m: (span * 0.14).clamp(14.0, 48.0),
                    min_mip: 0,
                });
                preloads.push(RvtPreloadRequest {
                    volume: vol,
                    center_xz: cam_xz,
                    radius_m: (span * 0.45).clamp(48.0, 180.0),
                    min_mip: 2.min(desc.config.mip_count().saturating_sub(1)),
                });
            }
        }

        let mut stamps = Vec::with_capacity(self.static_stamps.len() + self.dynamic_stamps.len());
        stamps.extend_from_slice(&self.static_stamps);
        stamps.extend(self.dynamic_stamps.iter().copied());

        RvtFramePacket {
            volumes: self.volumes.clone(),
            dirty_rects: std::mem::take(&mut self.pending_dirty),
            full_invalidations: std::mem::take(&mut self.pending_full_invalidations),
            preloads,
            stamps,
        }
    }
}

fn stamp_mask(stamp: &GpuRvtStamp) -> u32 {
    (stamp.meta[1] + 0.5) as u32
}

fn clear_target(
    vol: RvtVolumeId,
    dirty: &mut Vec<(RvtVolumeId, RvtDirtyRect)>,
) -> impl FnMut(&mut GpuRvtStamp) -> bool + '_ {
    let bit = 1u32 << vol.0;
    move |stamp| {
        let mask = stamp_mask(stamp);
        if mask & bit == 0 {
            return true;
        }
        dirty.push((vol, stamp.world_dirty_rect()));
        let remaining = mask & !bit;
        stamp.meta[1] = remaining as f32;
        remaining != 0
    }
}
