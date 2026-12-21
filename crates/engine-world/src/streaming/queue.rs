//! Cell demand and publication policy. The shared IO executor owns workers,
//! priorities and cancellation. Each cold cell load reads its rows once on `IoPool`.

use super::{CellCounts, CellRows, ChunkSource};
use anyhow::Result;
use engine_jobs::io::{IoLane, IoPool, IoReceipt, IoRequest, IoTicket};
use glam::IVec3;
use std::collections::HashMap;

const MAX_PENDING: usize = 32;
struct Pending {
    ticket: IoTicket<CellRows>,
    requested: bool,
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
        self.lane = Some(pool.lane("WorldCell", MAX_PENDING + 1, 512 << 20));
    }

    pub fn waiting(&self) -> usize {
        self.pending.values().filter(|p| p.rows.is_none()).count()
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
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
        let priority = change.priority;
        if let Some(p) = self.pending.get_mut(&coord) {
            if priority > p.priority {
                p.ticket.promote(priority);
                p.priority = priority;
            }
            p.requested = true;
            return Ok(());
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
                (std::mem::size_of_val(bp.detail_entities.as_slice())
                    + std::mem::size_of_val(bp.shared_entities.as_slice())
                    + bp.fast_geo.as_ref().map_or(0, |fg| {
                        std::mem::size_of_val(fg.instances.as_slice())
                            + fg.clusters
                                .iter()
                                .map(|c| {
                                    c.len()
                                        * std::mem::size_of::<crate::FastGeoCompressedInstance>()
                                })
                                .sum::<usize>()
                            + std::mem::size_of_val(fg.colliders.as_slice())
                    })) as u64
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
                    format!("({}, {}, {})", coord.x, coord.y, coord.z),
                    &[],
                );
            }
            source.read_on(coord, Some(ctx))
        })?;
        if let Some(ticket) = ticket {
            self.pending.insert(
                coord,
                Pending {
                    ticket,
                    requested: true,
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
