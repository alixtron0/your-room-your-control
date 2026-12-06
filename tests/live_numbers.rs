// live numbers on the lcd must keep moving with the sensors; 694812d quantized
// data_key into buckets and froze the panel on the frame from stream start

use roomctl::{engine, sensors};

fn snap(load: f32) -> sensors::Snapshot {
    sensors::Snapshot {
        cpu_load: load,
        gpu_temp: Some(60),
        gpu_load: Some(30),
        ram_used: 4,
        ..Default::default()
    }
}

#[test]
fn key_moves_when_displayed_numbers_move() {
    let a = snap(41.0);
    let b = snap(43.0);
    assert_ne!(
        engine::display_key("scene", &a, 5),
        engine::display_key("scene", &b, 5),
        "two load readings must be two keys, not one bucket"
    );
}

#[test]
fn flash_rewrites_stay_gated_for_the_heap() {
    assert!(engine::resend_due("k1", "", 0), "first send is never gated");
    assert!(engine::resend_due("k1", "k0", engine::MIN_FLASH_GAP_MS));
    assert!(!engine::resend_due("k1", "k1", engine::MIN_FLASH_GAP_MS + 1000), "unchanged key: no rewrite");
    assert!(!engine::resend_due("k1", "k0", engine::MIN_FLASH_GAP_MS - 1), "gap not passed");
}
