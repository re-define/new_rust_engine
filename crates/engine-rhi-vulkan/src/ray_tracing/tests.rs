use super::*;
use crate::mega::{RayInstance, RayTopLevel};
use crate::{DeferredDeletionQueue, ResourceSite, ResourceValidation};
use engine_rhi::{DescriptorSetHandle, RayTracingBackend, RayTracingTier, ResourceSiteDesc};

#[test]
fn standard_khr_blas_build_refit_and_tlas_on_gpu() -> Result<()> {
    let validation = ResourceValidation::capture();
    let device = VulkanDevice::with_diagnostics(false, Default::default(), validation.clone())?;
    let caps = device.ray_tracing_capabilities();
    if !caps.supports_standard_khr() {
        return Ok(());
    }
    assert!(caps.tier() >= RayTracingTier::StandardKhr);

    let positions = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let indices = KhrBlasIndices::new(&device, &[0, 1, 2])?;
    assert!(KhrBlasTemplate::new(&indices, 2, true).is_err());
    let template = KhrBlasTemplate::new(&indices, positions.len(), true)?;
    assert!(KhrBlas::build_dynamic(&template, &positions[..2]).is_err());
    let (mut blas, build_cmd) = KhrBlas::build_dynamic(&template, &positions)?;
    let (other, other_cmd) = KhrBlas::build_dynamic(&template, &positions)?;
    assert_ne!(blas.address, 0);
    assert_ne!(blas.address, other.address);
    assert_eq!(blas.index_address(), other.index_address());
    assert_ne!(blas.vertex_address(), other.vertex_address());
    assert_eq!(blas.layout.scratch().handle, other.layout.scratch().handle);
    assert!(blas.take_static_scratch().is_none());

    let mut frame = validation.frame(1, DescriptorSetHandle::null()).unwrap();
    let site = ResourceSiteDesc::new("RayScene", "KhrBlasPool", "Graphics");
    indices.declare(frame.as_mut(), site)?;
    template.declare(frame.as_mut(), site)?;
    blas.declare(frame.as_mut(), site)?;
    other.declare(frame.as_mut(), site)?;
    let allocation = Arc::downgrade(&indices.buffer);
    let shared_layout = Arc::downgrade(&template.0);
    drop(template);
    drop(indices);
    let build_site = ResourceSite::new("RHI", "KhrBlasBuild", "Compute");
    build_cmd.validate(&mut frame, build_site)?;
    other_cmd.validate(&mut frame, build_site)?;

    let mut tlas = None;
    let top_cmd = RayTopLevel::prepare(
        &device,
        &mut tlas,
        &[RayInstance {
            transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
            id_and_mask: 0xFF00_0001,
            flags: 0,
            blas: blas.address,
        }],
    )?;
    device.immediate_submit_raw(|cmd| {
        build_cmd.record(&device, cmd);
        other_cmd.record(&device, cmd);
        top_cmd.record(&device, cmd);
    })?;
    assert_ne!(tlas.as_ref().unwrap().address, 0);
    drop(tlas);

    // Retiring one pose must leave the other pose's topology usable by a real refit.
    drop(other);
    let deformed = [[0.0, 0.25, 0.0], [1.0, 0.25, 0.0], [0.0, 1.25, 0.0]];
    let refit_cmd = blas.refit(&deformed)?;
    refit_cmd.validate(&mut frame, build_site)?;
    device.immediate_submit_raw(|cmd| {
        refit_cmd.record(&device, cmd);
    })?;
    let deferred = DeferredDeletionQueue::default();
    deferred.push(2, blas);
    deferred.collect(1);
    assert!(allocation.upgrade().is_some());
    assert!(shared_layout.upgrade().is_some());
    deferred.collect(2);
    assert!(allocation.upgrade().is_none());
    assert!(shared_layout.upgrade().is_none());
    drop(device);
    validation.finish()
}
