// roomctl: mystique screen, pump lights, sensors, room devices, tv

use roomctl::{config, conflict, device, engine, lights, render, sensors, session, ui};

use std::thread::sleep;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("help");
    match cmd {
        "probe" => probe(),
        "status" => println!("{}", sensors::snapshot().line()),
        "show" => show(&args),
        "diag" => diag(),
        "state" => state(),
        "ui" => ui(),
        "stream" => stream(),
        "run" => run(),
        _ => usage(),
    }
}

fn usage() {
    println!("usage: roomctl [probe|status|show <template> [slot]|state|ui|stream|run]");
}

// the stream engine with no ui: scenes stream to the lcd until stopped
fn stream() {
    let cfg = config::Config::load();
    conflict::ensure_free(&cfg);
    let engine = engine::Engine::new(cfg);
    engine.set_running(true);
    engine.run();
}

fn state() {
    let cfg = config::Config::load();
    conflict::ensure_free(&cfg);
    let mut dev = match device::Mystique::open() {
        Ok(d) => d,
        Err(e) => {
            println!("open: {e}");
            return;
        }
    };
    match dev.state() {
        Ok(r) => println!("state: {}", device::hex(&r)),
        Err(e) => println!("state: {e}"),
    }
    dev.close();
}

fn ui() {
    let cfg = config::Config::load();
    conflict::ensure_free(&cfg);
    ui::serve(&cfg);
}

fn probe() {
    conflict::ensure_free(&config::Config::load());
    let mut dev = match device::Mystique::open() {
        Ok(d) => d,
        Err(e) => {
            println!("open: {e}");
            return;
        }
    };
    match dev.uuid() {
        Ok(u) => println!("uuid: {u}"),
        Err(e) => println!("uuid: {e}"),
    }
    match dev.draw_version() {
        Ok(0) => println!("firmware: stock, no direct draw patch"),
        Ok(v) => println!("firmware: patched, draw version {v}"),
        Err(e) => println!("version: {e}"),
    }
    dev.close();
}

fn diag() {
    let args: Vec<String> = std::env::args().collect();
    let ftype: u8 = if args.get(2).map(String::as_str) == Some("jpg") {
        device::TYPE_JPG
    } else {
        device::TYPE_GIF
    };
    let slot: u8 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
    let dev = match device::Mystique::open() {
        Ok(d) => d,
        Err(e) => {
            println!("usb open error: {e}");
            return;
        }
    };
    let _ = dev.set_mode(device::MODE_MOTION);
    let _ = dev.set_slideshow(false);
    let sh = dev.send(device::CMD_SHOW_SLOT, &[ftype, slot]);
    println!("show_slot(ftype={ftype}, slot={slot}): {:?}", sh.map(|b| device::hex(&b[..4])));
}

// one frame or animation: render a template, put it in a storage slot, show it
fn show(args: &[String]) {
    let cfg = config::Config::load();
    let template = args.get(2).cloned().unwrap_or(cfg.render.template.clone());
    let slot: u8 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let data = engine::data_map(&sensors::snapshot(), session::latest());
    conflict::ensure_free(&cfg);

    if let Some((frames_n, total_ms)) = render::anim_spec(&template) {
        let frames = match render::render_animation(&template, &cfg.render, &data, frames_n, total_ms) {
            Ok(f) => f,
            Err(e) => {
                println!("render anim: {e}");
                return;
            }
        };
        let total_bytes: usize = frames.iter().map(|f| f.len()).sum();
        println!("anim: {} frames, {} bytes total, {} ms", frames.len(), total_bytes, total_ms);
        let mut dev = match device::Mystique::open() {
            Ok(d) => d,
            Err(e) => {
                println!("open: {e}");
                return;
            }
        };
        let del = dev.delete_all();
        println!("delete_all: {del:?}");
        if let Err(e) = dev.upload_animation(&frames, "b100c710000000000000000000000001", slot, total_ms) {
            println!("upload_animation: {e}");
        } else {
            let _ = dev.set_mode(device::MODE_SITUATIONAL);
            std::thread::sleep(Duration::from_millis(120));
            let m = dev.set_mode(device::MODE_MOTION);
            let _ = dev.set_slideshow(false);
            let s = dev.show_slot(slot, device::TYPE_GIF);
            println!("show_slot(gif, {slot}): mode={m:?} show={s:?}");
        }
        dev.close();
        return;
    }

    let jpeg = match render::render_with(&template, &cfg.render, &data) {
        Ok(j) => j,
        Err(e) => {
            println!("render: {e}");
            return;
        }
    };
    println!("frame: {} bytes", jpeg.len());
    let mut dev = match device::Mystique::open() {
        Ok(d) => d,
        Err(e) => {
            println!("open: {e}");
            return;
        }
    };
    if let Err(e) = dev.upload(&jpeg, &device::file_id(&template), slot) {
        println!("upload: {e}");
    }
    dev.close();
}

fn run() {
    let cfg = config::Config::load();
    conflict::ensure_free(&cfg);

    let mut dev = match device::Mystique::open() {
        Ok(d) => Some(d),
        Err(e) => {
            println!("device: {e}");
            None
        }
    };
    let patched = match dev.as_ref() {
        Some(d) => d.draw_version().unwrap_or(0),
        None => 0,
    };
    if patched > 0 {
        println!("run: patched firmware, draw version {patched}");
    } else {
        println!("run: stock firmware, lights need the patch and frames go through slots");
    }

    loop {
        let snap = sensors::snapshot();
        println!("{}", snap.line());
        if let Some(d) = dev.as_mut() {
            let c = lights::colours(&cfg.lights.mode, &snap);
            if patched > 0 {
                if let Err(e) = lights::apply(d, &c, cfg.lights.pace) {
                    println!("lights: {e}");
                }
            }
        }
        sleep(Duration::from_secs(cfg.sensors.poll_seconds));
    }
}
