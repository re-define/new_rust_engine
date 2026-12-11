//! Smooth 30-second 6-shot Citadel cinematic camera tour.

use crate::scene_common::{TourKey, sample_tour_spline};
use glam::{DVec3, Vec3};

pub const DEFAULT_TOUR_SECONDS: f32 = 30.0;

const KEYFRAMES: &[TourKey] = &[
    // Shot 1: High Sanctuary Approach over streamed outer estate & voxelized groves
    TourKey {
        t: 0.00,
        eye: Vec3::new(52.0, 32.0, 84.0),
        target: Vec3::new(0.0, 6.5, 0.0),
    },
    // Descending toward Corinthian Colonnade Ring & Imperial Jade / Gilded Bronze Dragons
    TourKey {
        t: 0.16,
        eye: Vec3::new(26.0, 9.5, 48.0),
        target: Vec3::new(4.0, 4.2, 12.0),
    },
    // Shot 2: Passing beside Colonnade Arch reliefs & Dragon Guardians
    TourKey {
        t: 0.32,
        eye: Vec3::new(21.5, 4.0, 25.5),
        target: Vec3::new(12.5, 2.8, 12.0),
    },
    // Shot 3: East Parkour Gallery & Silver-Wolf NPC cohort
    TourKey {
        t: 0.48,
        eye: Vec3::new(35.5, 3.6, 8.5),
        target: Vec3::new(27.5, 1.3, -2.5),
    },
    // Shot 4: Kinetic Rigid-Body Chute + Spring Trampoline Pads + Cascade Waterfall
    TourKey {
        t: 0.64,
        eye: Vec3::new(26.5, 5.2, -16.5),
        target: Vec3::new(14.5, 1.5, -16.0),
    },
    // Shot 5: Eye-level sweep through Plaza Crowd & Spinning Turntable Carousels
    TourKey {
        t: 0.80,
        eye: Vec3::new(9.5, 2.5, -18.5),
        target: Vec3::new(-4.5, 1.5, 2.0),
    },
    // Ascending orbital arc around West Moat & Runic Obelisks
    TourKey {
        t: 0.90,
        eye: Vec3::new(-19.5, 11.5, 7.5),
        target: Vec3::new(0.0, 4.8, 0.0),
    },
    // Shot 6: Rising past 16 HDR Emissive Runic Obelisks to Sunset/Twilight Panorama
    TourKey {
        t: 1.00,
        eye: Vec3::new(-32.0, 21.0, 38.0),
        target: Vec3::new(0.0, 7.2, 0.0),
    },
];

pub fn sample_tour(progress: f32) -> (DVec3, DVec3) {
    let (eye, target) = sample_tour_spline(KEYFRAMES, progress);
    (eye.as_dvec3(), target.as_dvec3())
}
