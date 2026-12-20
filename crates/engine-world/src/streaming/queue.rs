//! Cell demand and publication policy. The shared IO executor owns workers,
//! priorities and cancellation. Each replacement gets a new, private reply slot.
use super::{CellCounts, CellRows, ChunkResidency, ChunkSource};
use anyhow::Result;
use engine_jobs::io::{IoLane, IoPool, IoReceipt, IoRequest, IoTicket};
use glam::IVec3;
use std::collections::HashMap;

const MAX_PENDING: usize = 32;
struct Pending {
    ticket: IoTicket<CellRows>,
    requested: bool,
    detail: bool,
    priority: u16,
    rows: Option<Result<CellRows>>,
}
#[derive(Default)]
pub(crate) struct StreamQueue {
    pending: HashMap<IVec3, Pending>,
    lane: Option<IoLane>,
    generation: u64,
    pub frame: u64,
}
impl StreamQueue {
    pub fn use_pool(&mut self, pool: &IoPool) {
        // File-backed cell sizes are only known after validating their directory.
        // Count decoded work separately from the per-frame publication budget.
        self.lane = Some(pool.lane("WorldCell", MAX_PENDING + 1, 512 << 20));
    }
    pub fn waiting(&self) -> usize {
        self.pending.values().filter(|p| p.rows.is_none()).count()
    }
    pub fn drain(&mut self) {
        for p in self.pending.values_mut().filter(|p| p.rows.is_none()) {
            if let Some(value) = p.ticket.poll() {
                p.ticket.receipt().finish("CellReceived", self.frame);
                p.rows = Some(value);
            }
        }
    }
    pub fn cancel(&mut self, coord: IVec3) {
        if let Some(p) = self.pending.remove(&coord)
            && p.rows.is_some()
        {
            p.ticket.receipt().finish("CellDiscard", self.frame);
        }
    }
    pub fn request(
        &mut self,
        change: super::Transition,
        source: &ChunkSource,
        workers: usize,
    ) -> Result<()> {
        let coord = change.coord;
        let cold = change.cold();
        let detail = change.desired >= ChunkResidency::LoadedDormant;
        let priority = change.priority;
        if let Some(p) = self.pending.get_mut(&coord) {
            if p.detail == detail {
                if priority > p.priority {
                    p.ticket.promote(priority);
                    p.priority = priority;
                }
                p.requested = true;
                return Ok(());
            }
            self.cancel(coord);
        }
        if self.pending.len() >= MAX_PENDING {
            if let Some((&victim, _)) = self
                .pending
                .iter()
                .filter(|(_, p)| p.priority < priority && !p.requested)
                .min_by_key(|(_, p)| (p.priority, std::cmp::Reverse(p.ticket.receipt().id)))
            {
                self.cancel(victim);
            } else {
                return Ok(());
            }
        }
        if self.lane.is_none() {
            self.use_pool(&IoPool::new(workers, Default::default())?)
        }
        self.generation += 1;
        let estimated_bytes = match source {
            ChunkSource::Memory(bp) => {
                let rows = if detail {
                    &bp.detail_entities
                } else {
                    &bp.proxy_entities
                };
                (std::mem::size_of_val(rows.as_slice())
                    + if cold {
                        std::mem::size_of_val(bp.shared_entities.as_slice())
                            + bp.fast_geo.as_ref().map_or(0, |fg| {
                                std::mem::size_of_val(fg.instances.as_slice())
                                    + std::mem::size_of_val(fg.colliders.as_slice())
                            })
                    } else {
                        0
                    }) as u64
            }
            ChunkSource::File(_) => 64 << 10,
        };
        let spec = IoRequest {
            frame: self.frame,
            generation: self.generation,
            priority,
            estimated_bytes,
        };
        let source = source.clone();
        let ticket = self.lane.as_ref().unwrap().try_submit(spec, move |ctx| {
            let trace = ctx.trace();
            if trace.enabled() {
                trace.mark(
                    "Cell",
                    format!(
                        "({}, {}, {}) {}",
                        coord.x,
                        coord.y,
                        coord.z,
                        if detail { "detail" } else { "proxy" }
                    ),
                    &[],
                );
            }
            source.read_on(coord, detail, cold, Some(ctx))
        })?;
        if let Some(ticket) = ticket {
            self.pending.insert(
                coord,
                Pending {
                    ticket,
                    requested: true,
                    detail,
                    priority,
                    rows: None,
                },
            );
        }
        Ok(())
    }
    pub fn discard_unrequested(&mut self) {
        self.pending.retain(|_, p| {
            let keep = std::mem::take(&mut p.requested);
            if !keep && p.rows.is_some() {
                p.ticket.receipt().finish("CellDiscard", self.frame)
            }
            keep
        });
    }
    pub fn ready(&self, coord: IVec3) -> Option<CellCounts> {
        self.pending.get(&coord)?.rows.as_ref().map(|r| {
            r.as_ref()
                .map_or_else(|_| CellCounts::default(), CellRows::counts)
        })
    }
    pub fn take(&mut self, coord: IVec3) -> Result<(CellRows, IoReceipt)> {
        let pending = self.pending.remove(&coord).expect("pending cell");
        let rows = pending.rows.expect("ready checked before commit")?;
        Ok((rows, pending.ticket.receipt().clone()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ChunkBlueprint;
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    fn cold(coord: IVec3, state: ChunkResidency) -> super::super::Transition {
        super::super::Transition::new(
            0,
            coord,
            ChunkResidency::Unloaded,
            super::super::Demand {
                activity: Default::default(),
                state,
                distance_sq: 0.,
                gain: 0.,
                source_weight: 1.0,
            },
        )
    }
    #[test]
    fn detail_preempts_a_full_low_priority_horizon() -> Result<()> {
        let mut q = StreamQueue::default();
        let src = ChunkSource::Memory(Arc::new(Default::default()));
        for i in 0..MAX_PENDING {
            q.request(
                cold(IVec3::X * i as i32, ChunkResidency::ProxyOnly),
                &src,
                1,
            )?;
        }
        q.discard_unrequested();
        q.request(cold(IVec3::Z, ChunkResidency::ActiveSim), &src, 1)?;
        assert!(q.pending[&IVec3::Z].detail);
        assert_eq!(q.waiting(), MAX_PENDING);
        assert!(
            !q.pending
                .contains_key(&(IVec3::X * (MAX_PENDING as i32 - 1)))
        );
        Ok(())
    }
    #[test]
    fn replacing_cell_disconnects_old_completion() -> Result<()> {
        let mut q = StreamQueue::default();
        let coord = IVec3::Z;
        let src = |n| {
            ChunkSource::Memory(Arc::new(ChunkBlueprint {
                coord,
                detail_entities: vec![Default::default(); n],
                ..Default::default()
            }))
        };
        q.request(cold(coord, ChunkResidency::ActiveSim), &src(50), 2)?;
        let old = q.pending[&coord].ticket.receipt().id;
        q.cancel(coord);
        q.request(cold(coord, ChunkResidency::ActiveSim), &src(1), 2)?;
        let until = Instant::now() + Duration::from_secs(3);
        while q.ready(coord).is_none() {
            q.drain();
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        let (data, receipt) = q.take(coord)?;
        assert_ne!(old, receipt.id);
        assert_eq!(data.overlay.len(), 1);
        Ok(())
    }
}
