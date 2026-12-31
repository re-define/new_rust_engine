//! Renderer-facing temporal image reconstruction contract (re-exported from `engine-render-api`)
//! plus GPU-allocated input-resolution guide images (`GuideImages`).

mod images;
pub use engine_render_api::reconstruction::*;
pub use images::GuideImages;
pub(crate) use images::PendingGuides;
