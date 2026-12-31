//! Standalone declarative multi-column `ChooserTable<T>` (mirrors UE6 `UChooserTable`)
//! for selecting PoseSearch databases, animation clips, or sub-graphs prior to Motion Matching
//! based on `GameplayTag` hierarchy, speed range, movement-angle sector, and typed attributes.

mod actor;
pub(crate) use actor::ActorFilter;

use crate::{DatabaseSet, UafInstance};
use engine_core::{GameplayTag, GameplayTagContainer, GameplayTagRegistry};

/// Evaluatable column predicate on a [`ChooserRow`].
#[derive(Clone, Debug, PartialEq)]
pub enum ChooserColumn {
    /// Matches when the actor holds `tag` (exact or hierarchical descendant via `GameplayTagRegistry`).
    GameplayTag { tag: GameplayTag, exact: bool },
    /// Matches when actor planar speed lies in `[min, max]` m/s.
    SpeedRange { min: f32, max: f32 },
    /// Matches when signed movement-vs-facing angle (degrees in `[-180, 180]`) lies in `[min_deg, max_deg]`.
    /// Supports wrap-around sectors where `min_deg > max_deg` (e.g. `[135, -135]` for backward travel).
    AngleSector { min_deg: f32, max_deg: f32 },
    /// Matches a named boolean attribute (`fnv1a_64` hashed key).
    BoolEquals { key: u64, expected: bool },
    /// Matches a named float attribute within `[min, max]`.
    FloatRange { key: u64, min: f32, max: f32 },
    /// Matches a named enum/integer discriminant.
    EnumEquals { key: u64, expected: u32 },
}

impl ChooserColumn {
    #[inline]
    pub fn gameplay_tag(tag: GameplayTag, exact: bool) -> Self {
        Self::GameplayTag { tag, exact }
    }

    #[inline]
    pub fn speed_range(min: f32, max: f32) -> Self {
        Self::SpeedRange { min, max }
    }

    #[inline]
    pub fn angle_sector(min_deg: f32, max_deg: f32) -> Self {
        Self::AngleSector { min_deg, max_deg }
    }

    #[inline]
    pub fn bool_equals(name: &str, expected: bool) -> Self {
        Self::BoolEquals {
            key: engine_core::fnv1a_64(name.as_bytes()),
            expected,
        }
    }

    #[inline]
    pub fn float_range(name: &str, min: f32, max: f32) -> Self {
        Self::FloatRange {
            key: engine_core::fnv1a_64(name.as_bytes()),
            min,
            max,
        }
    }

    #[inline]
    pub fn enum_equals(name: &str, expected: u32) -> Self {
        Self::EnumEquals {
            key: engine_core::fnv1a_64(name.as_bytes()),
            expected,
        }
    }

    fn matches(&self, ctx: &ChooserEvalContext<'_>) -> bool {
        match *self {
            Self::GameplayTag { tag, exact } => {
                if exact {
                    ctx.tags.has_exact(tag)
                } else {
                    ctx.tags.has_matching(tag, ctx.registry)
                }
            }
            Self::SpeedRange { min, max } => ctx.speed >= min && ctx.speed <= max,
            Self::AngleSector { min_deg, max_deg } => {
                in_angle_sector(ctx.move_angle_deg, min_deg, max_deg)
            }
            Self::BoolEquals { key, expected } => ctx
                .bools
                .iter()
                .find_map(|&(k, v)| (k == key).then_some(v))
                .is_some_and(|v| v == expected),
            Self::FloatRange { key, min, max } => ctx
                .floats
                .iter()
                .find_map(|&(k, v)| (k == key).then_some(v))
                .is_some_and(|v| v >= min && v <= max),
            Self::EnumEquals { key, expected } => ctx
                .enums
                .iter()
                .find_map(|&(k, v)| (k == key).then_some(v))
                .is_some_and(|v| v == expected),
        }
    }
}

/// Read-only actor evaluation inputs passed into [`ChooserTable`].
pub struct ChooserEvalContext<'a> {
    pub tags: &'a GameplayTagContainer,
    pub registry: &'a GameplayTagRegistry,
    pub speed: f32,
    pub move_angle_deg: f32,
    pub bools: &'a [(u64, bool)],
    pub floats: &'a [(u64, f32)],
    pub enums: &'a [(u64, u32)],
}

impl<'a> ChooserEvalContext<'a> {
    pub fn new(
        tags: &'a GameplayTagContainer,
        registry: &'a GameplayTagRegistry,
        speed: f32,
        move_angle_deg: f32,
    ) -> Self {
        Self {
            tags,
            registry,
            speed,
            move_angle_deg,
            bools: &[],
            floats: &[],
            enums: &[],
        }
    }
}

/// One candidate row inside a [`ChooserTable`].
#[derive(Clone, Debug)]
pub struct ChooserRow<T, C = ChooserColumn> {
    pub columns: Vec<C>,
    pub priority: i32,
    pub weight: f32,
    pub output: T,
}

impl<T> ChooserRow<T> {
    pub fn new(output: T) -> Self {
        Self {
            columns: Vec::new(),
            priority: 0,
            weight: 1.0,
            output,
        }
    }

    pub fn with_column(mut self, col: ChooserColumn) -> Self {
        self.columns.push(col);
        self
    }

    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_weight(mut self, weight: f32) -> Self {
        self.weight = weight.max(0.0);
        self
    }
}

/// Declarative multi-column decision table selecting ranked or winning candidates `T`
/// (e.g. `DatabaseId`, `DatabaseSet`, clip names, or subgraph handles).
#[derive(Clone, Debug)]
pub struct ChooserTable<T, C = ChooserColumn> {
    rows: Vec<ChooserRow<T, C>>,
    fallback: Option<T>,
}

impl<T, C> Default for ChooserTable<T, C> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            fallback: None,
        }
    }
}

impl<T, C> ChooserTable<T, C> {
    pub fn with_fallback(mut self, fallback: T) -> Self {
        self.fallback = Some(fallback);
        self
    }

    pub fn add_row(&mut self, row: ChooserRow<T, C>) -> &mut Self {
        self.rows.push(row);
        self
    }

    pub fn rows(&self) -> &[ChooserRow<T, C>] {
        &self.rows
    }

    /// Borrow inputs in their native layout without materializing ranked
    /// candidates or per-actor columns.
    pub(crate) fn first_matching(&self, mut matches: impl FnMut(&C) -> bool) -> Option<&T> {
        let mut best: Option<(i32, &T)> = None;
        for row in &self.rows {
            if best.is_none_or(|(p, _)| row.priority > p) && row.columns.iter().all(&mut matches) {
                best = Some((row.priority, &row.output));
            }
        }
        best.map(|(_, out)| out).or(self.fallback.as_ref())
    }
}

impl<T> ChooserTable<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the highest-priority (breaking ties by author order) matching candidate,
    /// or the configured fallback if no row passes all its columns.
    pub fn evaluate_first(&self, ctx: &ChooserEvalContext<'_>) -> Option<&T> {
        self.first_matching(|column| column.matches(ctx))
    }

    /// Return all matching candidates sorted descending by `(priority, weight)` with author-order tie break.
    pub fn evaluate_ranked(&self, ctx: &ChooserEvalContext<'_>) -> Vec<(&T, f32)> {
        let mut matched: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.columns.iter().all(|c| c.matches(ctx)))
            .collect();
        matched.sort_unstable_by(|(i, a), (j, b)| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| b.weight.total_cmp(&a.weight))
                .then_with(|| i.cmp(j))
        });
        if matched.is_empty()
            && let Some(fb) = &self.fallback
        {
            return vec![(fb, 1.0)];
        }
        matched
            .into_iter()
            .map(|(_, row)| (&row.output, row.weight))
            .collect()
    }
}

impl ChooserTable<DatabaseSet> {
    /// Apply a one-shot manual override, including an explicit fallback.
    /// A miss returns `Ok(false)` and leaves any manual override unchanged.
    /// Use `MotionBank::set_databases(inst, None)` to resume automatic selection.
    pub fn apply_databases(
        &self,
        ctx: &ChooserEvalContext<'_>,
        bank: &crate::MotionBank,
        inst: &mut UafInstance,
    ) -> anyhow::Result<bool> {
        if let Some(dbs) = self.evaluate_first(ctx) {
            bank.set_databases(inst, Some(dbs))?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

pub(crate) fn in_angle_sector(deg: f32, min: f32, max: f32) -> bool {
    let deg = wrap_angle_deg(deg);
    if min <= max {
        (min..=max).contains(&deg)
    } else {
        deg >= min || deg <= max
    }
}

/// Normalize any angle in degrees into `(-180.0, 180.0]`.
#[inline]
pub fn wrap_angle_deg(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let wrapped = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if wrapped <= -180.0 { 180.0 } else { wrapped }
}
