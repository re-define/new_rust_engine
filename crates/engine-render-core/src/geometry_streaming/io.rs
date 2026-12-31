//! File-backed pages are read, CRC checked and decoded on the shared IO pool.
//! Only the render thread can change page tables or choose a physical slot.
use super::*;
use anyhow::{Context, ensure};
use engine_assets::PageStreamingState;
use engine_jobs::io::IoContext;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct PageTarget {
    pub unit_id: u32,
    pub generation: u64,
    pub page_in_unit: u32,
}
impl PageTarget {
    pub(super) fn read(
        self,
        ctx: &mut IoContext<'_>,
        path: PathBuf,
        state: PageStreamingState,
    ) -> Result<ReadyStreamingPage> {
        let trace = ctx.trace();
        trace.mark(
            "NDAG",
            "Page",
            &[
                ("unit", self.unit_id.into()),
                ("page", self.page_in_unit.into()),
                ("generation", self.generation),
                ("offset", state.bulk_offset),
            ],
        );
        let bytes = ctx.read_range(
            &path,
            self.generation,
            state.bulk_offset,
            state.bulk_size as usize,
        )?;
        ensure!(!ctx.cancelled(), "page cancelled");
        let _decode = trace.span("IO", "DecodePage");
        self.decode_file_page(&path, state, &bytes)
    }

    /// Synchronous voxel fallback discovery and async reads consume the same
    /// stored range, including the fixups that will edit resident parent pages.
    pub(super) fn decode_file_page(
        self,
        path: &Path,
        state: PageStreamingState,
        bytes: &[u8],
    ) -> Result<ReadyStreamingPage> {
        let actual = engine_assets::crc32(bytes);
        ensure!(
            actual == state.page_crc32,
            "CRC32 mismatch in {} at {} for {self:?}, expected {:#x}, got {actual:#x}",
            path.display(),
            state.bulk_offset,
            state.page_crc32
        );
        ReadyStreamingPage::decode(self.unit_id, self.page_in_unit, state, bytes)
            .with_context(|| format!("invalid page {self:?} in {}", path.display()))
    }
}
impl GeometryStreamingSystem {
    pub(super) fn poll_reads(&mut self) {
        let failed = self.streamer.poll_ready_with_failures();
        for target in failed {
            self.accept_page_read(target, Err(anyhow::anyhow!("geometry page io failed")));
        }
        for ready in self.streamer.drain_ready(usize::MAX) {
            let mut page = ready.payload;
            ready.receipt.finish("PageReceived", self.frame_id);
            page.receipt = Some(ready.receipt);
            self.accept_page_read(ready.key, Ok(page));
        }
    }

    pub(super) fn accept_page_read(
        &mut self,
        target: PageTarget,
        data: Result<ReadyStreamingPage>,
    ) {
        let PageTarget {
            unit_id,
            generation,
            page_in_unit,
        } = target;
        let Some(asset) = self
            .assets
            .get_mut(unit_id as usize)
            .and_then(Option::as_mut)
        else {
            return;
        };
        if asset.generation != generation || page_in_unit < asset.num_root_pages {
            return;
        }
        let index = (page_in_unit - asset.num_root_pages) as usize;
        if index >= asset.stream_pending_io.len() {
            return;
        }
        match data {
            Ok(ready)
                if asset.stream_to_phys[index].is_none() && asset.stream_pending_io[index] =>
            {
                self.ready_stream_pages.push(ready);
            }
            _ => asset.stream_pending_io[index] = false,
        }
    }
}
