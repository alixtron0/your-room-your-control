// upload path must match the confirmed working behavior of the genuine client:
// header+jpeg as one transfer, erase before each upload, single slot

use roomctl::device;

#[test]
fn header_and_jpeg_travel_as_one_transfer() {
    let jpeg = vec![0xFF, 0xD8, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    let p = device::upload_packet("b100c710000000000000000000000001", &jpeg, device::FILE_GIF, 1, 100, 0);
    assert_eq!(p.len(), 64 + jpeg.len(), "must be header plus jpeg in one buffer, no chunks");
    assert_eq!(&p[..4], b"DCLd");
    assert_eq!(&p[64..], &jpeg[..], "jpeg must follow the header with no gap or zero-length packet");
}

#[test]
fn finish_marker_is_64_bytes() {
    let m = device::finish_marker();
    assert_eq!(m.len(), 64, "genuine capture pads dcldfinish to 64 bytes");
    assert_eq!(&m[..10], b"dcldfinish");
}

#[test]
fn stream_writes_single_slot() {
    assert_eq!(roomctl::engine::live_slots(), vec![0], "no all-slot streaming");
}
