//! Studio integration test module anchored on `engine-harness` headless capture helpers.

#[cfg(test)]
use crate::packages::{self, StudioScene};
#[cfg(test)]
use anyhow::Result;
#[cfg(test)]
use engine_harness::camera::{jitter, make_camera};
#[cfg(test)]
use engine_harness::capture::{MAX_WARMUP, QUIET, oscillation, settle_view, settled};
#[cfg(test)]
use engine_runtime::FrameInput;
#[cfg(test)]
use std::path::Path;

#[cfg(test)]
mod tests;
