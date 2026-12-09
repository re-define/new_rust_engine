//! Offline Generative Motion Asset Baking Pipeline (Canonical SOMA IR -> Motion Bank).
//! Converts offline clips produced by dedicated motion generation models (such as Kimodo-SOMA
//! or Diffusion/Flow-Matching models) into cleaned, foot-locked, warp-window-annotated
//! Motion Bank assets (`bank.json` + `poses.bin`) consumed by `engine-uaf`.
//! (Strictly offline asset cooking; no runtime async synthesis.)

use anyhow::{Result, ensure};
use glam::{Quat, Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CanonicalFrame {
    pub root_pos: [f32; 3],
    pub root_yaw: f32,
    pub bone_rotations: Vec<[f32; 4]>, // xyzw quaternions in SOMA bone order
    pub left_foot_pos: [f32; 3],
    pub right_foot_pos: [f32; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CanonicalMotionClip {
    pub name: String,
    pub fps: u32,
    pub bone_names: Vec<String>,
    pub frames: Vec<CanonicalFrame>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ExtractedWarpWindow {
    pub start_frame: usize,
    pub end_frame: usize,
    pub apex_height: f32,
}

/// Remove foot skating during low-velocity stance frames (offline cleanup pass).
pub fn clean_foot_lock(clip: &mut CanonicalMotionClip, height_thresh: f32, speed_thresh: f32) -> usize {
    if clip.frames.len() < 2 {
        return 0;
    }
    let dt = 1.0 / (clip.fps.max(1) as f32);
    let mut locked_frames = 0usize;
    for i in 1..clip.frames.len() {
        let prev_l = Vec3::from_array(clip.frames[i - 1].left_foot_pos);
        let cur_l = Vec3::from_array(clip.frames[i].left_foot_pos);
        if cur_l.y < height_thresh && (cur_l - prev_l).length() / dt < speed_thresh {
            clip.frames[i].left_foot_pos[0] = prev_l.x;
            clip.frames[i].left_foot_pos[2] = prev_l.z;
            locked_frames += 1;
        }
        let prev_r = Vec3::from_array(clip.frames[i - 1].right_foot_pos);
        let cur_r = Vec3::from_array(clip.frames[i].right_foot_pos);
        if cur_r.y < height_thresh && (cur_r - prev_r).length() / dt < speed_thresh {
            clip.frames[i].right_foot_pos[0] = prev_r.x;
            clip.frames[i].right_foot_pos[2] = prev_r.z;
            locked_frames += 1;
        }
    }
    locked_frames
}

/// Automatically detect airborne / vaulting Motion Warping windows from root elevation.
pub fn extract_warp_windows(clip: &CanonicalMotionClip, min_air_height: f32) -> Vec<ExtractedWarpWindow> {
    let mut windows = Vec::new();
    let mut start: Option<usize> = None;
    let mut apex = 0.0f32;
    for (i, f) in clip.frames.iter().enumerate() {
        let airborne = f.left_foot_pos[1] > min_air_height && f.right_foot_pos[1] > min_air_height;
        if airborne {
            if start.is_none() {
                start = Some(i);
                apex = f.root_pos[1];
            } else {
                apex = apex.max(f.root_pos[1]);
            }
        } else if let Some(s) = start.take() {
            windows.push(ExtractedWarpWindow {
                start_frame: s,
                end_frame: i,
                apex_height: apex,
            });
        }
    }
    if let Some(s) = start {
        windows.push(ExtractedWarpWindow {
            start_frame: s,
            end_frame: clip.frames.len().saturating_sub(1),
            apex_height: apex,
        });
    }
    windows
}

/// Offline cook a set of `CanonicalMotionClip`s into `bank.json` + `poses.bin`
/// compatible with `engine-uaf::MotionBank::load_from_dir`.
pub fn bake_offline_motion_bank(clips: &[CanonicalMotionClip], out_dir: &Path) -> Result<()> {
    ensure!(!clips.is_empty(), "cannot bake empty clip list");
    fs::create_dir_all(out_dir)?;
    let fps = clips[0].fps.max(1);
    let bones = &clips[0].bone_names;
    let width = 28 + 4 * bones.len();

    let mut raw_bin = Vec::<u8>::new();
    let mut clip_entries = Vec::new();

    for clip in clips {
        ensure!(clip.bone_names == *bones, "mismatched bone list in clip {}", clip.name);
        let n = clip.frames.len();
        clip_entries.push(serde_json::json!({ "name": clip.name, "frames": n }));
        for i in 0..n {
            let f = &clip.frames[i];
            let mut row = vec![0.0f32; width];
            // 3 future trajectory horizons (+0.2s, +0.4s, +0.6s)
            for (h_idx, sec) in [0.2f32, 0.4, 0.6].into_iter().enumerate() {
                let target_i = (i + (sec * fps as f32).round() as usize).min(n - 1);
                let tf = &clip.frames[target_i];
                let d_world = Vec2::new(tf.root_pos[0] - f.root_pos[0], tf.root_pos[2] - f.root_pos[2]);
                let (s, c) = (-f.root_yaw).sin_cos();
                let dx = d_world.x * c - d_world.y * s;
                let dz = d_world.x * s + d_world.y * c;
                let dyaw = tf.root_yaw - f.root_yaw;
                row[h_idx * 4] = dx;
                row[h_idx * 4 + 1] = dz;
                row[h_idx * 4 + 2] = dyaw.sin();
                row[h_idx * 4 + 3] = dyaw.cos();
            }
            // Foot positions
            row[12..15].copy_from_slice(&f.left_foot_pos);
            row[15..18].copy_from_slice(&f.right_foot_pos);
            // Heading + hip
            row[24] = f.root_yaw;
            row[25..28].copy_from_slice(&f.root_pos);
            // Normalized bone quaternions
            for (b_idx, q_arr) in f.bone_rotations.iter().enumerate() {
                let q = Quat::from_array(*q_arr).normalize();
                let base = 28 + b_idx * 4;
                row[base..base + 4].copy_from_slice(&q.to_array());
            }
            for val in row {
                raw_bin.extend_from_slice(&val.to_le_bytes());
            }
        }
    }

    let manifest = serde_json::json!({
        "version": 1,
        "fps": fps,
        "model": "offline-generative-baker",
        "bones": bones,
        "clips": clip_entries,
    });
    fs::write(out_dir.join("bank.json"), serde_json::to_string_pretty(&manifest)?)?;
    fs::write(out_dir.join("poses.bin"), &raw_bin)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_bake_roundtrip_into_uaf_motion_bank() {
        let dir = std::env::temp_dir().join("new_rust_engine_motion_bake_test");
        let _ = fs::remove_dir_all(&dir);
        let mut frames = Vec::new();
        for i in 0..30 {
            let t = i as f32 / 30.0;
            let foot_y = if (10..20).contains(&i) { 0.45 } else { 0.02 };
            frames.push(CanonicalFrame {
                root_pos: [0.0, 0.9 + foot_y * 0.5, t * 3.0],
                root_yaw: 0.0,
                bone_rotations: vec![[0.0, 0.0, 0.0, 1.0]; 4],
                left_foot_pos: [-0.12, foot_y, 0.0],
                right_foot_pos: [0.12, foot_y, 0.0],
            });
        }
        let mut clip = CanonicalMotionClip {
            name: "vault_gen".into(),
            fps: 30,
            bone_names: vec!["Hips".into(), "Spine".into(), "LeftLeg".into(), "RightLeg".into()],
            frames,
        };
        let locked = clean_foot_lock(&mut clip, 0.05, 0.2);
        assert!(locked > 0);
        let windows = extract_warp_windows(&clip, 0.2);
        assert_eq!(windows.len(), 1);

        bake_offline_motion_bank(&[clip], &dir).unwrap();
        let bank = engine_uaf::MotionBank::load_from_dir(&dir).unwrap();
        assert_eq!(bank.poses.len(), 30);
        assert_eq!(bank.bone_names.len(), 4);
        let _ = fs::remove_dir_all(&dir);
    }
}
