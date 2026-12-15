use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

const SITE: ResourceSite = ResourceSite {
    system: "Lighting",
    pass: "Direct",
    queue: "Compute",
};
fn packet(frame: Box<ResourceFrame>) -> crate::RhiFramePacket {
    crate::RhiFramePacket {
        frame_index: 5,
        resources: Some(frame),
        transfer_copies: vec![],
        image_copies: vec![],
        batches: vec![],
        present_blit_src: None,
    }
}
fn fixture() -> ResourceValidation {
    let v = ResourceValidation::capture();
    let id = v.allocation("test allocation", 64, 2048);
    v.0.as_ref().unwrap().lock().unwrap().create(
        Key::Buffer(2),
        "vertices",
        Some(id),
        0,
        1024,
        0x1000,
    );
    v
}
fn image_fixture(v: &ResourceValidation) {
    let mut r = v.0.as_ref().unwrap().lock().unwrap();
    r.create(Key::Image(7), "depth", Some(1), 64, 256, 0);
    r.child(Key::View(8), "depth view", Key::Image(7));
    r.child(
        Key::Descriptor {
            set: 0,
            binding: 0,
            slot: 1,
        },
        "sample",
        Key::View(8),
    );
}
fn frame(v: &ResourceValidation) -> Box<ResourceFrame> {
    v.frame(5, vk::DescriptorSet::null()).unwrap()
}
#[test]
fn recycled_handle_and_destroyed_parent_cannot_reserve_a_signal() -> Result<()> {
    let v = fixture();
    let handle = vk::Buffer::from_raw(2);
    let mut f = frame(&v);
    f.import_buffer(handle);
    f.buffer(handle, SITE, false)?;
    {
        let mut registry = v.0.as_ref().unwrap().lock().unwrap();
        registry.destroy(Key::Buffer(2), 0);
        registry.create(Key::Buffer(2), "replacement", Some(1), 0, 1024, 0x1000);
    }
    assert!(
        f.buffer(handle, SITE, true)
            .unwrap_err()
            .to_string()
            .contains("stale")
    );
    let timeline = AtomicU64::new(17);
    let msg = v
        .reserve(&mut packet(f), &timeline)
        .unwrap_err()
        .to_string();
    assert!(msg.contains("Direct") && msg.contains("destroyed"));
    assert_eq!(timeline.load(Ordering::Relaxed), 17);
    Ok(())
}
#[test]
fn device_address_and_dma_ranges_are_checked_before_reservation() -> Result<()> {
    let v = fixture();
    let mut f = frame(&v);
    f.device_address(0x13f0, 16, SITE, false)?;
    assert!(f.device_address(0x13f0, 17, SITE, false).is_err());
    assert!(f.device_address(0x0fff, 1, SITE, false).is_err());
    let mut p = packet(f);
    p.transfer_copies.push(crate::StagingCopyCmd {
        src_buffer: vk::Buffer::from_raw(2),
        dst_buffer: vk::Buffer::from_raw(2),
        src_offset: 32,
        dst_offset: u64::MAX,
        size: 128,
    });
    let timeline = AtomicU64::new(0);
    assert!(v.reserve(&mut p, &timeline).is_err());
    assert_eq!(timeline.load(Ordering::Relaxed), 0);
    Ok(())
}
#[test]
fn slot_protects_its_view_image_and_allocation_until_completion() -> Result<()> {
    let v = fixture();
    image_fixture(&v);
    let set = vk::DescriptorSet::null();
    let mut f = frame(&v);
    f.sampled_slot(1, SITE)?;
    let mut p = packet(f);
    let at = v.reserve(&mut p, &AtomicU64::new(12))?;
    assert_eq!(at, 13);
    assert_eq!(v.stats().checked_references, 4);
    assert!(v.retire(set, 0, 1, at));
    p.resources.as_ref().unwrap().before_execute(at)?;
    assert!(frame(&v).sampled_slot(1, SITE).is_err());
    v.reclaim(set, 0, 1, at);
    {
        let mut r = v.0.as_ref().unwrap().lock().unwrap();
        for k in [
            Key::View(8),
            Key::Image(7),
            Key::Buffer(2),
            Key::Allocation(1),
        ] {
            r.destroy(k, at)
        }
    }
    assert_eq!(v.stats().created, v.stats().destroyed);
    v.finish()
}
#[test]
fn early_destruction_and_duplicate_retirement_report_the_consumer() -> Result<()> {
    let v = fixture();
    image_fixture(&v);
    let mut f = frame(&v);
    f.sampled_slot(1, SITE)?;
    let mut p = packet(f);
    let at = v.reserve(&mut p, &AtomicU64::new(2))?;
    let set = vk::DescriptorSet::null();
    assert!(!v.retire(set, 0, 1, at - 1));
    assert!(v.retire(set, 0, 1, at));
    assert!(!v.retire(set, 0, 1, at));
    v.0.as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .destroy(Key::Image(7), at - 1);
    assert_eq!(v.stats().faults, 3);
    assert!(p.resources.as_ref().unwrap().before_execute(at).is_err());
    assert!(v.finish().unwrap_err().to_string().contains("Lighting"));
    Ok(())
}
#[test]
fn declared_alias_must_match_bound_bytes_and_view() {
    let v = fixture();
    image_fixture(&v);
    let mut f = frame(&v);
    f.import_image(
        vk::Image::from_raw(7),
        vk::ImageView::from_raw(8),
        Some((1, 64..320)),
    );
    assert_eq!(v.stats().faults, 0);
    f.import_image(
        vk::Image::from_raw(7),
        vk::ImageView::from_raw(9),
        Some((1, 65..320)),
    );
    assert_eq!(v.stats().faults, 2);
}
