// the 14 pump lights: colours come from a mode, the packet goes through the device

use crate::device::{DeviceError, LIGHTS, Mystique};
use crate::sensors::Snapshot;

pub type Rgb = (u8, u8, u8);

pub fn colours(mode: &str, snap: &Snapshot) -> Vec<Rgb> {
    colours_with(mode, (56, 232, 255), snap)
}

pub fn colours_with(mode: &str, rgb: Rgb, snap: &Snapshot) -> Vec<Rgb> {
    match mode {
        "sensor" => sensor_mode(snap),
        "rainbow" => rainbow_mode(),
        "wave" => wave_mode(rgb),
        "solid" => solid(rgb.0, rgb.1, rgb.2),
        _ => solid(rgb.0, rgb.1, rgb.2),
    }
}

// cold end blue, hot end red, one side for the cpu, the other for the gpu
fn sensor_mode(snap: &Snapshot) -> Vec<Rgb> {
    let cpu = snap.cpu_temp.unwrap_or(45.0);
    let gpu = snap.gpu_temp.unwrap_or(45) as f32;
    let mut out = Vec::with_capacity(LIGHTS);
    for i in 0..LIGHTS {
        let temp = if i < 7 { cpu } else { gpu };
        let t = (temp / 90.0).clamp(0.0, 1.0);
        out.push((
            (40.0 + t * 200.0) as u8,
            (120.0 - t * 100.0) as u8,
            (200.0 - t * 160.0) as u8,
        ));
    }
    out
}

fn rainbow_mode() -> Vec<Rgb> {
    (0..LIGHTS)
        .map(|i| hsv_to_rgb((i as f32 / LIGHTS as f32) * 360.0, 0.9, 1.0))
        .collect()
}

fn wave_mode(rgb: Rgb) -> Vec<Rgb> {
    (0..LIGHTS)
        .map(|i| {
            let phase = (i as f32 / LIGHTS as f32) * std::f32::consts::TAU;
            let k = 0.25 + 0.75 * ((phase.sin() + 1.0) * 0.5);
            (
                (rgb.0 as f32 * k) as u8,
                (rgb.1 as f32 * k) as u8,
                (rgb.2 as f32 * k) as u8,
            )
        })
        .collect()
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Rgb {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h as u32) / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8)
}

fn solid(r: u8, g: u8, b: u8) -> Vec<Rgb> {
    vec![(r, g, b); LIGHTS]
}

pub fn apply(dev: &Mystique, colours: &[Rgb], pace: u8) -> Result<(), DeviceError> {
    dev.send_lights(colours, pace, true)
}
