//! Cell demand and publication policy. The shared IO executor owns workers,
//! priorities and cancellation. Each cold cell load reads its rows once on `IoPool`.

use super::{CellCounts, CellRows, ChunkSource};
use anyhow::Result;
use engine_jobs::io::{IoLane, IoPool, IoReceipt, IoRequest, IoTicket};
use glam::IVec3;
use std::collections::HashMap;

const MAX_PENDING: usize = 32;
const MAX_PAYLOAD_BYTES: u64 = 512 << 20;
struct Pending {
    ticket: IoTicket<(CellRows, u64)>,
    requested: bool,
    bytes: u64,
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
        self.lane = Some(pool.lane("WorldCell", MAX_PENDING + 1, MAX_PAYLOAD_BYTES));
    }

    pub fn collect_stats(&self, stats: &mut super::StreamingStats) {
        for p in self.pending.values() {
            if p.rows.is_some() {
                stats.ready_bytes += p.bytes;
            } else {
                stats.pending_reads += 1;
                stats.pending_read_bytes += p.bytes;
            }
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn drain(&mut self) {
        for p in self.pending.values_mut() {
            // An admission error can skip discard_unrequested. Reset even
            // decoded cells here so only this pass can protect a ticket.
            p.requested = false;
            if p.rows.is_none()
                && let Some(value) = p.ticket.poll()
            {
                p.ticket.receipt().finish("CellReceived", self.frame);
                p.bytes = value.as_ref().map_or(0, |(_, bytes)| *bytes);
                p.rows = Some(value.map(|(rows, _)| rows));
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
        staging_bytes: u64,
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
        // Keep the reservation through publication. A completed I/O ticket has already
        // released the lane quota but its decoded vectors still occupy queue memory.
        let estimated_bytes = source.reservation();
        anyhow::ensure!(
            estimated_bytes <= MAX_PAYLOAD_BYTES,
            "cell {coord:?} exceeds the streaming queue budget"
        );
        let mut used = staging_bytes + self.pending.values().map(|p| p.bytes).sum::<u64>();
        while self.pending.len() >= MAX_PENDING || used + estimated_bytes > MAX_PAYLOAD_BYTES {
            let Some((&victim, entry)) = self
                .pending
                .iter()
                .filter(|(_, p)| p.priority < priority && !p.requested)
                .min_by_key(|(_, p)| (p.priority, std::cmp::Reverse(p.ticket.receipt().id)))
            else {
                return Ok(());
            };
            used -= entry.bytes;
            self.cancel(victim);
        }
        if self.lane.is_none() {
            self.use_pool(&IoPool::new(workers, Default::default())?)
        }
        self.generation += 1;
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
            let rows = source.read_on(coord, Some(ctx))?;
            // Count file-owned vectors on the I/O worker while they are hot.
            // Memory blueprints share their FastGeo Arc and already know the row cost.
            let bytes = match source {
                ChunkSource::Memory { row_bytes, .. } => row_bytes,
                ChunkSource::File { .. } => super::source::payload_bytes(
                    &rows.detail,
                    &rows.shared,
                    rows.fast_geo.as_deref(),
                ),
            };
            anyhow::ensure!(
                bytes <= MAX_PAYLOAD_BYTES,
                "decoded cell {coord:?} exceeds the streaming queue budget"
            );
            Ok((rows, bytes))
        })?;
        if let Some(ticket) = ticket {
            self.pending.insert(
                coord,
                Pending {
                    ticket,
                    requested: true,
                    bytes: estimated_bytes,
                    priority,
                    rows: None,
                },
            );
        }
        Ok(())
    }

    pub fn keep(&mut self, coord: IVec3) {
        if let Some(p) = self.pending.get_mut(&coord) {
            p.requested = true;
        }
    }

    pub fn discard_unrequested(&mut self) {
        self.pending.retain(|_, p| {
            if !p.requested && p.rows.is_some() {
                p.ticket.receipt().finish("CellDiscard", self.frame)
            }
            p.requested
        });
    }

    pub fn finish_pending(&mut self, coord: IVec3) -> Result<Option<(CellRows, IoReceipt)>> {
        let Some(pending) = self.pending.remove(&coord) else {
            return Ok(None);
        };
        let receipt = pending.ticket.receipt().clone();
        let rows = match pending.rows {
            Some(result) => result?,
            None => {
                pending.ticket.promote(u16::MAX);
                let (rows, _) = pending.ticket.wait()?;
                receipt.finish("CellReceived", self.frame);
                rows
            }
        };
        Ok(Some((rows, receipt)))
    }

    pub fn ready(&self, coord: IVec3) -> Option<(CellCounts, u64)> {
        let pending = self.pending.get(&coord)?;
        let rows = pending.rows.as_ref()?;
        Some((
            rows.as_ref()
                .map_or_else(|_| CellCounts::default(), CellRows::counts),
            pending.bytes,
        ))
    }
}
