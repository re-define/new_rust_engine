//! Distances are course design, not conditions for choosing a ledge action.
use super::*;
use engine_assets::{AssetRegistry, MaterialAsset, primitives};
use engine_core::{AssetId, EntityTags as T};
use engine_world::EntitySpawnDesc;
use scene_shared::{
    landscape::{Cells, Tree, solid},
    paint,
};
use std::collections::HashMap;

pub(super) const TUNNEL_START: f32 = 19.8;
pub(super) const HIGH_BAR: f32 = 28.;
pub(super) const BOOST: f32 = 32.6;
pub(super) const STOP: f32 = 39.;
pub(super) const TURN: f32 = 98.;
const LOW_BAR: f32 = 5.5;
const PLATFORM: f32 = 12.3;

struct Yard<'a> {
    cells: Cells,
    assets: &'a AssetRegistry,
    shapes: HashMap<[u32; 3], AssetId>,
    cube: AssetId,
    steel: AssetId,
    white: AssetId,
    lamp: AssetId,
    orange: AssetId,
    mint: AssetId,
}

impl Yard<'_> {
    fn row(&self, material: AssetId, pos: [f32; 3], size: [f32; 3]) -> EntitySpawnDesc {
        let dimensions = Vec3::from_array(size);
        let mut tags = T::SPATIALLY_LOADED | T::VISIBLE;
        if dimensions.min_element() > 0.02 && material != self.lamp {
            tags |= T::CAST_SHADOW;
        }
        EntitySpawnDesc {
            mesh: self.cube,
            material,
            world_position: Vec3::from_array(pos).as_dvec3(),
            scale: dimensions,
            tags,
            ..Default::default()
        }
    }
    fn part(&mut self, material: AssetId, pos: [f32; 3], size: [f32; 3], rotation: Quat) {
        let mut row = self.row(material, pos, size);
        row.rotation = rotation;
        self.cells.add(row, row_is_landmark(size));
    }
    fn paint(&mut self, mat: AssetId, pos: [f32; 3], size: [f32; 3]) {
        self.part(mat, pos, size, Quat::IDENTITY);
    }
    fn block(&mut self, name: &str, mat: AssetId, pos: [f32; 3], size: [f32; 3]) {
        let mut row = self.row(mat, pos, size);
        row.name = name.into();
        row.tags |= T::PHYSICS_CAPABLE | T::STATIC_COLLIDER;
        row.physics_proxy = *self
            .shapes
            .entry(size.map(f32::to_bits))
            .or_insert_with(|| {
                solid(
                    self.assets,
                    &format!("Track box {size:?}"),
                    Vec3::from_array(size),
                )
            });
        self.cells.add(row, true);
    }
    fn obstacle(&mut self, name: &str, z: f32, height: f32, depth: f32, material: AssetId) {
        let w = 4.15;
        self.block(name, material, [0., height * 0.5, z], [w, height, depth]);
        for side in [-1., 1.] {
            // The trim projects past both faces of the obstacle. A flush
            // outer face produces depth ties along the entire side of a deck.
            let trim_width = 0.22;
            let x = side * (w * 0.5 - trim_width * 0.5 + 0.016);
            self.paint(
                self.steel,
                [x, height * 0.5, z],
                [trim_width, height + 0.014, depth + 0.032],
            );
            self.paint(
                self.white,
                [x, height - 0.17, z],
                [trim_width + 0.016, 0.095, depth + 0.048],
            );
            self.paint(
                self.white,
                [0., height - 0.09, z + side * (depth * 0.5 + 0.005)],
                [w - 0.46, 0.046, 0.012],
            );
            self.paint(
                self.steel,
                [0., 0.075, z + side * depth * 0.5],
                [w - 0.41, 0.15, 0.025],
            );
        }
        for i in -3..=3 {
            self.part(
                self.white,
                [i as f32 * 0.285, 0.29, z - depth * 0.5 - 0.009],
                [0.12, 0.19, 0.013],
                Quat::from_rotation_z(-0.49),
            );
        }
    }

    fn chevrons(&mut self, z: f32, color: AssetId) {
        for i in 0..2 {
            for side in [-1., 1.] {
                self.part(
                    color,
                    [side * 0.237, 0.016, z + i as f32 * 0.41],
                    [0.55, 0.012, 0.114],
                    Quat::from_rotation_y(side * 0.52),
                );
            }
        }
    }

    fn number(&mut self, digit: usize, z: f32, material: AssetId) {
        // Raised seven-segment bay number on the service wall.
        self.paint(self.steel, [6.85, 1.86, z], [0.24, 3.72, 2.16]);
        self.paint(material, [6.71, 3.51, z], [0.065, 0.23, 2.16]);
        self.paint(material, [6.71, 0.16, z], [0.065, 0.19, 2.16]);
        let bits = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d][digit];
        for (i, (y, dx, h, w)) in [
            (1., 0., 0.15, 0.92),
            (0.5, 0.51, 0.88, 0.16),
            (-0.5, 0.51, 0.88, 0.16),
            (-1., 0., 0.15, 0.92),
            (-0.5, -0.51, 0.88, 0.16),
            (0.5, -0.51, 0.88, 0.16),
            (0., 0., 0.15, 0.92),
        ]
        .into_iter()
        .enumerate()
        {
            if bits & (1 << i) != 0 {
                self.paint(self.white, [6.69, 1.86 + y, z + dx], [0.075, h, w]);
            }
        }
    }
}

fn row_is_landmark(size: [f32; 3]) -> bool {
    let s = Vec3::from_array(size);
    s.max_element() >= 3. && s.min_element() >= 0.04
}

pub(super) fn build(engine: &mut SceneBuilder, assets: &Path) -> Result<()> {
    let reg = engine.assets();
    let color = |name: &str, [r, g, b]: [f32; 3]| paint(&reg, name, [r, g, b, 1.], 0.10);
    let graphite = paint(&reg, "Powder-coated steel", [0.036, 0.059, 0.082, 1.], 0.41);
    let chalk = color("Porcelain", [0.78, 0.79, 0.72]);
    let asphalt = color("Blue rubber", [0.042, 0.085, 0.11]);
    let concrete = color("Concrete", [0.34, 0.38, 0.39]);
    let orange = color("Safety orange", [0.99, 0.18, 0.028]);
    let mint = color("Jade enamel", [0.018, 0.44, 0.41]);
    let yellow = color("Signal yellow", [1., 0.57, 0.025]);
    let red = color("Vermilion", [0.68, 0.063, 0.035]);
    let lamp = reg
        .insert_named(
            "Strip light",
            MaterialAsset {
                name: "Strip light".into(),
                base_color: [0.77, 0.96, 1., 1.],
                emissive: [1.2, 2.2, 2.4],
                ..Default::default()
            },
        )
        .id;
    let cube = reg.insert_named("Course panel", primitives::unit_cube()).id;
    let span = engine.world().config().chunk_size_m;
    let mut yard = Yard {
        cells: Cells::new(span),
        assets: &reg,
        shapes: HashMap::new(),
        cube,
        steel: graphite,
        white: chalk,
        lamp,
        orange,
        mint,
    };
    // Each section has its own streamed collider. A missing cell cannot be hidden
    // by a permanent plane under the track.
    let end = (TURN / span).ceil() * span;
    for section in -1..(end / span) as i32 {
        let z = (section as f32 + 0.5) * span;
        let track = if section % 2 == 0 { asphalt } else { graphite };
        yard.block("Track", track, [0., -0.21, z], [15., 0.42, span]);
        for side in [-1., 1.] {
            yard.block(
                "Perimeter curb",
                graphite,
                [side * 7.2, 0.53, z],
                [0.34, 1.06, span],
            );
            yard.paint(chalk, [side * 7.2, 1.085, z], [0.38, 0.05, span]);
            yard.paint(concrete, [side * 5.1, 0.002, z], [4., 0.004, span]);
            yard.paint(
                if z < 48. { mint } else { orange },
                [side * 2.76, 0.003, z],
                [0.57, 0.006, span],
            );
            yard.paint(chalk, [side * 2.42, 0.005, z], [0.094, 0.01, span]);
            yard.paint(chalk, [side * 3.1, 0.005, z], [0.048, 0.01, span]);
        }
        yard.paint(chalk, [0., 0.005, z - span * 0.5], [4.74, 0.01, 0.048]);
    }
    for side in [-1., 1.] {
        for i in 0..((end + 8.) / 2.) as i32 {
            let z = i as f32 * 2. - 7.;
            yard.paint(graphite, [side * 5.1, 0.006, z], [3.93, 0.006, 0.037]);
            yard.paint(chalk, [side * 2.68, 0.008, z], [0.38, 0.008, 0.08]);
            if i % 2 == 0 {
                yard.paint(chalk, [side * 7.2, 0.53, z], [0.41, 1.12, 0.16]);
                yard.paint(lamp, [side * 6.98, 0.79, z], [0.04, 0.09, 1.05]);
            }
        }
    }
    for z in [-7.6, end - 0.4] {
        yard.block("End curb", graphite, [0., 0.56, z], [14.1, 1.12, 0.38]);
    }
    yard.obstacle("Vault rail", LOW_BAR, 0.86, 0.46, orange);
    yard.obstacle("Mantle deck", PLATFORM, 1.17, 3.6, mint);
    for x in [-1.66, 1.66] {
        yard.paint(chalk, [x, 1.178, PLATFORM], [0.058, 0.015, 3.55]);
    }
    let tunnel = TUNNEL_START + 1.4;
    yard.block(
        "Slide canopy",
        yellow,
        [0., 1.315, tunnel],
        [4.25, 0.31, 2.8],
    );
    yard.block(
        "Cantilever",
        graphite,
        [2.16, 0.755, tunnel],
        [0.31, 1.51, 2.84],
    );
    for i in 0..5 {
        yard.paint(
            graphite,
            [0., 1.485, TUNNEL_START + 0.16 + 0.62 * i as f32],
            [4.28, 0.07, 0.12],
        );
    }
    for x in [-1.87, 1.87] {
        yard.paint(lamp, [x, 1.158, tunnel], [0.087, 0.01, 2.77]);
    }
    for i in 0..7 {
        yard.part(
            graphite,
            [-1.55 + 0.5 * i as f32, 1.315, TUNNEL_START - 0.012],
            [0.12, 0.235, 0.02],
            Quat::from_rotation_z(-0.48),
        );
    }
    for i in 0..3 {
        for side in [-1., 1.] {
            yard.part(
                graphite,
                [-2.137, 1.31, tunnel - 0.73 + 0.73 * i as f32 + side * 0.128],
                [0.018, 0.063, 0.31],
                Quat::from_rotation_x(-side * 0.51),
            );
        }
    }
    yard.obstacle("Double jump", HIGH_BAR, 1.54, 0.46, red);
    yard.obstacle("Stop wall", STOP, 2.8, 0.45, graphite);
    for (i, (z, mat)) in [
        (LOW_BAR, orange),
        (PLATFORM, mint),
        (tunnel, yellow),
        (HIGH_BAR, red),
        (BOOST + 1., mint),
    ]
    .into_iter()
    .enumerate()
    {
        yard.number(i + 1, z, mat);
    }
    for (z, mat) in [
        (2.4, orange),
        (8.3, mint),
        (17.8, yellow),
        (24.4, red),
        (31.5, mint),
        (33., mint),
        (34.5, mint),
    ] {
        yard.chevrons(z, mat);
    }
    yard.paint(chalk, [0., 0.006, -0.65], [4.73, 0.011, 0.16]);
    for i in 0..14 {
        yard.paint(
            if i % 2 == 0 { chalk } else { graphite },
            [(i as f32 - 6.5) * 0.33, 0.01, 37.],
            [0.33, 0.018, 0.33],
        );
    }
    yard.facility(concrete);
    yard.return_lane(assets, concrete, span, end)?;
    yard.cells.publish(engine.world());
    Ok(())
}

impl Yard<'_> {
    fn facility(&mut self, concrete: AssetId) {
        // Open-air gallery beyond the track. The numbered exercise stations face the lane.
        for i in 0..8 {
            let z = -5. + i as f32 * 6.5;
            self.paint(self.steel, [9., 1.9, z], [2.6, 3.8, 6.46]);
            self.paint(concrete, [7.5, 1.05, z], [0.34, 2.1, 6.46]);
            self.paint(self.mint, [7.29, 1.72, z], [0.08, 0.34, 6.46]);
            self.paint(self.white, [7.42, 3.79, z], [0.78, 0.22, 6.48]);
            self.paint(self.lamp, [7.19, 3.62, z], [0.08, 0.065, 4.65]);
            for j in -2..=2 {
                self.paint(
                    self.steel,
                    [7.52, 2.88, z + 1.25 * j as f32],
                    [0.16, 1.58, 0.085],
                );
            }
            self.paint(
                self.white,
                [7.33, 3.2, z - (6.5 - 0.21) * 0.5],
                [0.37, 6.4, 0.21],
            );
            self.part(
                self.white,
                [7.81, 5.87, z - (6.5 - 0.21) * 0.5],
                [0.18, 1.52, 0.29],
                Quat::from_rotation_z(-0.8),
            );
            self.paint(self.orange, [8.36, 6.42, z], [0.65, 0.33, 6.52]);
            for side in [-1., 1.] {
                let x = side * (16. + ((i * 7) % 5) as f32 * 2.);
                let h = 5. + ((i * 11) % 7) as f32 * 1.4;
                self.paint(
                    if i % 3 == 1 { self.steel } else { concrete },
                    [x, h / 2. - 2., z],
                    [5., h, 5.96],
                );
                self.paint(self.steel, [x, h - 2.62, z], [5.15, 0.45, 6.01]);
                self.paint(self.white, [x + side, h - 1.72, z], [1.56, 0.62, 2.38]);
            }
        }
        for z in [-9.2, 45.2] {
            for x in [-6.5, 6.5] {
                self.block("Gate post", self.steel, [x, 2.7, z], [0.9, 5.4, 0.84]);
                self.paint(self.orange, [x, 3.87, z], [0.94, 0.57, 0.88]);
            }
            self.paint(self.steel, [0., 5.6, z], [14.8, 0.72, 1.12]);
            self.paint(self.lamp, [0., 5.22, z], [10.8, 0.055, 0.15]);
        }
    }
}

impl Yard<'_> {
    fn return_lane(&mut self, assets: &Path, concrete: AssetId, span: f32, end: f32) -> Result<()> {
        // A second rail and deck straddle partition boundaries. The demo takes
        // the empty side lane on its way back, so both streaming directions are exercised.
        self.obstacle("Garden rail", 60., 0.96, 0.47, self.orange);
        self.obstacle("Garden deck", 73., 1.33, 3.4, self.mint);
        let pine = Tree::load(
            self.assets,
            assets,
            "imperial_pine",
            [0.048, 0.15, 0.068, 1.],
        )?;
        let banyan = Tree::load(
            self.assets,
            assets,
            "sacred_banyan",
            [0.19, 0.30, 0.062, 1.],
        )?;
        for i in 4..(end / span) as i32 {
            let z = i as f32 * span;
            for side in [-1., 1.] {
                self.paint(concrete, [side * 13., -0.45, z + 6.], [11., 0.68, span]);
                for j in 0..3 {
                    let x = side * (10.4 + ((i + j * 2) % 4) as f32);
                    let base = Vec3::new(x, -0.28, z + 1.6 + j as f32 * 4.);
                    let tree = if (i + j) % 3 == 0 { &banyan } else { &pine };
                    tree.plant(
                        &mut self.cells,
                        base,
                        6.2 + ((i * 5 + j * 7) % 6) as f32,
                        Quat::from_rotation_y(i as f32 * 2. + j as f32),
                    );
                }
                self.block(
                    "Tree walk post",
                    self.steel,
                    [side * 6.87, 2.65, z],
                    [0.38, 5.3, 0.45],
                );
                self.paint(self.lamp, [side * 6.66, 2.9, z], [0.05, 3.36, 0.22]);
                self.paint(self.orange, [side * 6.87, 4.9, z], [0.44, 0.37, 0.48]);
            }
            self.paint(self.steel, [0., 5.35, z], [14.06, 0.27, 0.48]);
            self.paint(self.lamp, [0., 5.19, z], [5.2, 0.06, 0.18]);
            self.chevrons(z + 2.6, self.orange);
        }
        for i in 0..8 {
            self.paint(
                self.orange,
                [0., 0.012, TURN - 1. + 0.22 * i as f32],
                [4.5, 0.02, 0.08],
            );
        }
        for i in 0..16 {
            let z = 3. + i as f32 * 6.;
            for side in [-1., 1.] {
                self.part(
                    self.mint,
                    [4.62 + side * 0.26, 0.016, z],
                    [0.62, 0.012, 0.14],
                    Quat::from_rotation_y(-side * 0.52),
                );
            }
        }
        Ok(())
    }
}
