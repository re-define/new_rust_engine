use super::BodyKind;
use engine_core::EntityId;
use glam::{DVec3, Vec3};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SweepHit {
    pub toi: f32,
    /// Separation / contact normal on the swept query shape (or ray hit normal).
    pub normal: Vec3,
    /// True geometric face normal on the impacted target collider (equals `normal` for raycasts).
    pub surface_normal: Vec3,
    pub point: DVec3,
    pub hit_entity: Option<EntityId>,
    /// True when the query shape was already penetrating or within target distance at `toi == 0`.
    pub started_penetrating: bool,
}

/// Collision filter and optional substep selector for spatial queries.
/// Mirrors Rapier's symmetric `InteractionGroups` test plus same-owner bone exclusion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryFilter {
    /// Collision group memberships of the querying probe (`u32::MAX` = all).
    pub memberships: u32,
    /// Collision group mask accepted by the querying probe (`u32::MAX` = all).
    pub filter: u32,
    /// Optional entity excluded along with any proxies owned by it (and its owner, if it is a bone).
    /// When registered in the query world, its own `(memberships, filter)` are intersected with
    /// `(self.memberships, self.filter)` so queries match solver contact filtering identically.
    pub ignore: Option<EntityId>,
    /// Optional zero-based fixed substep index within the current frame for interpolated kinematics.
    pub substep: Option<u32>,
    /// Exclude non-walkable proxies (e.g. character capsules and physical bones) when probing floors.
    pub walkable_only: bool,
}

impl Default for QueryFilter {
    fn default() -> Self {
        Self::all()
    }
}

impl QueryFilter {
    pub const fn all() -> Self {
        Self {
            memberships: u32::MAX,
            filter: u32::MAX,
            ignore: None,
            substep: None,
            walkable_only: false,
        }
    }

    pub const fn ignoring(ignore: Option<EntityId>) -> Self {
        Self {
            ignore,
            ..Self::all()
        }
    }

    pub const fn walkable_only(mut self) -> Self {
        self.walkable_only = true;
        self
    }

    pub const fn with_groups(mut self, memberships: u32, filter: u32) -> Self {
        self.memberships = memberships;
        self.filter = filter;
        self
    }

    pub const fn with_substep(mut self, substep: Option<u32>) -> Self {
        self.substep = substep;
        self
    }
}

/// Read-only spatial query view consumed by Mover 2.0 & FootIK for deterministic Sweep & Slide adjudication.
pub trait PhysicsSceneQuery: Send + Sync {
    /// Direction is normalized here. TOI is distance in meters.
    fn raycast(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_dist: f32,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit>;
    fn raycast_filtered(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_dist: f32,
        filter: QueryFilter,
    ) -> Option<SweepHit> {
        self.raycast(origin, direction, max_dist, filter.ignore)
    }
    fn overlap_sphere(
        &self,
        origin: DVec3,
        radius: f32,
        ignore: Option<EntityId>,
        hits: &mut Vec<EntityId>,
    );
    fn overlap_sphere_filtered(
        &self,
        origin: DVec3,
        radius: f32,
        filter: QueryFilter,
        hits: &mut Vec<EntityId>,
    ) {
        self.overlap_sphere(origin, radius, filter.ignore, hits);
    }
    fn sweep_sphere(
        &self,
        origin: DVec3,
        radius: f32,
        delta: Vec3,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        self.sweep_capsule(origin, 0., radius, delta, ignore)
    }
    fn body_kind(&self, _entity: EntityId) -> Option<BodyKind> {
        None
    }
    /// Whether characters may stand on or step up onto `_entity` (`CanCharacterStepUpOn`).
    fn can_step_up(&self, _entity: EntityId) -> bool {
        true
    }
    /// Support and spring surfaces are queried by character controllers.
    fn surface_impulse(&self, _entity: EntityId) -> Option<Vec3> {
        None
    }
    /// Rigid-body per-substep `(world_translation_delta, yaw_delta_rad)` at `point` for a
    /// moving/rotating kinematic (or dynamic) support surface so grounded characters ride along.
    fn support_delta(&self, entity: EntityId, point: DVec3) -> Option<(DVec3, f32)> {
        self.support_delta_at(entity, point, None)
    }
    fn support_delta_at(
        &self,
        _entity: EntityId,
        _point: DVec3,
        _substep: Option<u32>,
    ) -> Option<(DVec3, f32)> {
        None
    }
    fn support(
        &self,
        feet: DVec3,
        step_up: f32,
        step_down: f32,
        ignore: EntityId,
    ) -> Option<SweepHit> {
        self.support_filtered(
            feet,
            step_up,
            step_down,
            QueryFilter::ignoring(Some(ignore)),
        )
    }
    fn support_filtered(
        &self,
        feet: DVec3,
        step_up: f32,
        step_down: f32,
        filter: QueryFilter,
    ) -> Option<SweepHit> {
        self.raycast_filtered(
            feet + DVec3::Y * f64::from(step_up),
            Vec3::NEG_Y,
            step_up + step_down,
            filter,
        )
        .filter(|h| !h.started_penetrating && h.normal.y >= 0.65)
    }
    fn raycast_down(
        &self,
        origin: DVec3,
        max_dist: f32,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        self.raycast(origin, Vec3::NEG_Y, max_dist, ignore)
    }
    /// TOI is a fraction of delta.
    fn sweep_capsule(
        &self,
        origin: DVec3,
        half_height: f32,
        radius: f32,
        delta: Vec3,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit>;
    fn sweep_capsule_filtered(
        &self,
        origin: DVec3,
        half_height: f32,
        radius: f32,
        delta: Vec3,
        filter: QueryFilter,
    ) -> Option<SweepHit> {
        self.sweep_capsule(origin, half_height, radius, delta, filter.ignore)
    }
}

/// Lightweight adapter binding a `PhysicsSceneQuery` trait object to a fixed substep index.
#[derive(Clone, Copy)]
pub struct SubstepQuery<'a> {
    inner: &'a dyn PhysicsSceneQuery,
    substep: u32,
}

impl<'a> SubstepQuery<'a> {
    pub fn new(inner: &'a dyn PhysicsSceneQuery, substep: u32) -> Self {
        Self { inner, substep }
    }

    #[inline]
    fn filter_for(&self, ignore: Option<EntityId>) -> QueryFilter {
        QueryFilter::ignoring(ignore).with_substep(Some(self.substep))
    }

    #[inline]
    fn with_default_substep(&self, filter: QueryFilter) -> QueryFilter {
        filter.with_substep(filter.substep.or(Some(self.substep)))
    }
}

impl PhysicsSceneQuery for SubstepQuery<'_> {
    fn raycast(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_dist: f32,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        self.inner
            .raycast_filtered(origin, direction, max_dist, self.filter_for(ignore))
    }

    fn raycast_filtered(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_dist: f32,
        filter: QueryFilter,
    ) -> Option<SweepHit> {
        self.inner.raycast_filtered(
            origin,
            direction,
            max_dist,
            self.with_default_substep(filter),
        )
    }

    fn overlap_sphere(
        &self,
        origin: DVec3,
        radius: f32,
        ignore: Option<EntityId>,
        hits: &mut Vec<EntityId>,
    ) {
        self.inner
            .overlap_sphere_filtered(origin, radius, self.filter_for(ignore), hits);
    }

    fn overlap_sphere_filtered(
        &self,
        origin: DVec3,
        radius: f32,
        filter: QueryFilter,
        hits: &mut Vec<EntityId>,
    ) {
        self.inner
            .overlap_sphere_filtered(origin, radius, self.with_default_substep(filter), hits);
    }

    fn body_kind(&self, entity: EntityId) -> Option<BodyKind> {
        self.inner.body_kind(entity)
    }

    fn can_step_up(&self, entity: EntityId) -> bool {
        self.inner.can_step_up(entity)
    }

    fn surface_impulse(&self, entity: EntityId) -> Option<Vec3> {
        self.inner.surface_impulse(entity)
    }

    fn support_delta_at(
        &self,
        entity: EntityId,
        point: DVec3,
        substep: Option<u32>,
    ) -> Option<(DVec3, f32)> {
        self.inner
            .support_delta_at(entity, point, substep.or(Some(self.substep)))
    }

    fn sweep_capsule(
        &self,
        origin: DVec3,
        half_height: f32,
        radius: f32,
        delta: Vec3,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        self.inner.sweep_capsule_filtered(
            origin,
            half_height,
            radius,
            delta,
            self.filter_for(ignore),
        )
    }

    fn sweep_capsule_filtered(
        &self,
        origin: DVec3,
        half_height: f32,
        radius: f32,
        delta: Vec3,
        filter: QueryFilter,
    ) -> Option<SweepHit> {
        self.inner.sweep_capsule_filtered(
            origin,
            half_height,
            radius,
            delta,
            self.with_default_substep(filter),
        )
    }
}
