// media stream engine: a scene produces output, a sink takes it, the loop repeats

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use image::AnimationDecoder;

use crate::config::Config;
use crate::device::{self, MAX_STILLS, TYPE_GIF, WIDTH, HEIGHT};
use crate::{conflict, lights, monitor, render, sensors, session};

pub const KIND_DATA: &str = "data";
pub const KIND_IMAGE: &str = "image";
pub const KIND_ANIMATION: &str = "animation";

#[derive(Clone)]
pub struct Scene {
    pub name: String,
    pub path: PathBuf,
    pub kind: &'static str,
}

pub enum Output {
    Frame(Vec<u8>),
    Animation { frames: Vec<Vec<u8>>, total_ms: u16 },
}

pub trait Sink: Send + Sync {
    fn name(&self) -> &'static str;
    fn send(&self, id: &str, out: &Output, slot: u8, snap: &sensors::Snapshot) -> Result<(), String>;
}

// single reusable GIF slot 0: delete_all() once on startup guarantees slot 0 is always valid and never overflows flash
const LIVE_GIF_ID: &str = "b100c710000000000000000000000001";
const LIVE_GIF_SLOT: u8 = 0;

// first device is the lcd; tv and signalrgb take the same trait later
pub struct LcdSink {
    patched: Mutex<Option<u8>>,
    flash_ready: AtomicBool,
}

impl Sink for LcdSink {
    fn name(&self) -> &'static str {
        "lcd"
    }

    fn send(&self, _id: &str, out: &Output, _slot: u8, snap: &sensors::Snapshot) -> Result<(), String> {
        let inner = device::with(|dev| {
            let mut v = match self.patched.lock() {
                Ok(g) => *g,
                Err(e) => *e.into_inner(),
            };
            if v.is_none() {
                let detected = dev.draw_version().unwrap_or(0);
                match self.patched.lock() {
                    Ok(mut g) => *g = Some(detected),
                    Err(e) => *e.into_inner() = Some(detected),
                }
                v = Some(detected);
            }
            let draw_ver = v.unwrap_or(0);
            match out {
                Output::Frame(jpeg) if draw_ver > 0 => {
                    dev.set_mode(device::MODE_MOTION).map_err(|e| e.to_string())?;
                    let status = dev
                        .send_direct_frame(jpeg, [0, 0, WIDTH as u16, HEIGHT as u16])
                        .map_err(|e| e.to_string())?;
                    if status != device::DIRECT_GO {
                        return Err(format!("direct draw status {status:#04x}"));
                    }
                }
                Output::Frame(jpeg) => {
                    if !self.flash_ready.swap(true, Ordering::Relaxed) {
                        let _ = dev.delete_all();
                    }
                    let frames = vec![jpeg.clone(), jpeg.clone()];
                    dev.upload_animation(&frames, LIVE_GIF_ID, LIVE_GIF_SLOT, 2000)
                        .map_err(|e| e.to_string())?;
                    let _ = dev.set_mode(device::MODE_SITUATIONAL);
                    std::thread::sleep(Duration::from_millis(120));
                    dev.set_mode(device::MODE_MOTION).map_err(|e| e.to_string())?;
                    let _ = dev.set_slideshow(false);
                    dev.show_slot(LIVE_GIF_SLOT, TYPE_GIF)
                        .map_err(|e| e.to_string())?;
                }
                Output::Animation { frames, total_ms } => {
                    if !self.flash_ready.swap(true, Ordering::Relaxed) {
                        let _ = dev.delete_all();
                    }
                    dev.upload_animation(frames, LIVE_GIF_ID, LIVE_GIF_SLOT, *total_ms)
                        .map_err(|e| e.to_string())?;
                    let _ = dev.set_mode(device::MODE_SITUATIONAL);
                    std::thread::sleep(Duration::from_millis(120));
                    dev.set_mode(device::MODE_MOTION).map_err(|e| e.to_string())?;
                    let _ = dev.set_slideshow(false);
                    dev.show_slot(LIVE_GIF_SLOT, TYPE_GIF)
                        .map_err(|e| e.to_string())?;
                }
            }
            // feed so the firmware dashboard shows live values too
            let _ = sensors::feed(dev, snap);
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        inner
    }
}

pub struct Engine {
    cfg: Config,
    sink: Box<dyn Sink>,
    monitor: Mutex<monitor::Monitor>,
    monitor_cache: Mutex<String>,
    scenes: Mutex<Vec<Scene>>,
    scene: Mutex<String>,
    dashboard: Mutex<Option<u8>>,
    status: Mutex<String>,
    preview: Mutex<Vec<u8>>,
    slots: Mutex<Vec<Option<String>>>,
    tick: Mutex<u64>,
    running: AtomicBool,
    monitoring: AtomicBool,
    dirty: AtomicBool,
}

impl Engine {
    pub fn new(cfg: Config) -> Engine {
        let scenes = scan(&cfg);
        let saved = crate::prefs::get();
        let tick_ms = if saved.tick_ms >= 250 { saved.tick_ms } else { cfg.engine.tick_ms };
        let scene = if !saved.scene.is_empty() && scenes.iter().any(|s| s.name == saved.scene) {
            saved.scene.clone()
        } else {
            cfg.engine.scene.clone()
        };
        let monitor = monitor::Monitor::new(&cfg);
        Engine {
            cfg,
            sink: Box::new(LcdSink {
                patched: Mutex::new(None),
                flash_ready: AtomicBool::new(false),
            }),
            monitor: Mutex::new(monitor),
            monitor_cache: Mutex::new(String::new()),
            scenes: Mutex::new(scenes),
            scene: Mutex::new(scene),
            dashboard: Mutex::new(saved.dashboard),
            status: Mutex::new("engine idle".to_string()),
            preview: Mutex::new(Vec::new()),
            slots: Mutex::new(vec![None; MAX_STILLS]),
            tick: Mutex::new(tick_ms),
            running: AtomicBool::new(false),
            monitoring: AtomicBool::new(false),
            dirty: AtomicBool::new(true),
        }
    }

    pub fn set_tick(&self, ms: u64) {
        let clamped = ms.max(250);
        match self.tick.lock() {
            Ok(mut g) => *g = clamped,
            Err(e) => *e.into_inner() = clamped,
        }
        crate::prefs::update(|p| p.tick_ms = clamped);
    }

    fn tick(&self) -> u64 {
        match self.tick.lock() {
            Ok(g) => *g,
            Err(e) => *e.into_inner(),
        }
    }

    pub fn rescan(&self) {
        let found = scan(&self.cfg);
        match self.scenes.lock() {
            Ok(mut g) => *g = found,
            Err(e) => *e.into_inner() = found,
        }
    }

    pub fn set_scene(&self, name: &str) -> bool {
        let has = |list: &Vec<Scene>| list.iter().any(|s| s.name == name);
        let ok = match self.scenes.lock() {
            Ok(g) => has(&g),
            Err(e) => has(&e.into_inner()),
        };
        if !ok {
            return false;
        }
        match self.scene.lock() {
            Ok(mut g) => *g = name.to_string(),
            Err(e) => *e.into_inner() = name.to_string(),
        }
        match self.dashboard.lock() {
            Ok(mut g) => *g = None,
            Err(e) => *e.into_inner() = None,
        }
        self.dirty.store(true, Ordering::Relaxed);
        let chosen = name.to_string();
        crate::prefs::update(|p| {
            p.scene = chosen;
            p.dashboard = None;
        });
        true
    }

    pub fn set_dashboard(&self, layout: Option<u8>) {
        match self.dashboard.lock() {
            Ok(mut g) => *g = layout,
            Err(e) => *e.into_inner() = layout,
        }
        self.dirty.store(true, Ordering::Relaxed);
        crate::prefs::update(|p| p.dashboard = layout);
    }

    pub fn dashboard(&self) -> Option<u8> {
        match self.dashboard.lock() {
            Ok(g) => *g,
            Err(e) => *e.into_inner(),
        }
    }

    pub fn set_running(&self, on: bool) {
        self.running.store(on, Ordering::Relaxed);
        if on {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    pub fn set_monitoring(&self, on: bool) {
        self.monitoring.store(on, Ordering::Relaxed);
    }

    pub fn monitoring(&self) -> bool {
        self.monitoring.load(Ordering::Relaxed)
    }

    fn publish_cache(&self, m: &monitor::Monitor) {
        let base = m.json();
        match self.monitor_cache.lock() {
            Ok(mut c) => *c = base,
            Err(e) => *e.into_inner() = base,
        }
    }

    // refresh probes when the poll window passed; publish after each probe so fast sources
    // appear immediately before lhm attempts a network connect
    pub fn poll(&self, force: bool) -> sensors::Snapshot {
        match self.monitor.lock() {
            Ok(mut g) => {
                g.poll_with(force, |m| self.publish_cache(m));
                g.snapshot().clone()
            }
            Err(e) => {
                let mut m = e.into_inner();
                m.poll_with(force, |mon| self.publish_cache(mon));
                m.snapshot().clone()
            }
        }
    }

    // cached only. tauri commands run on the main thread and sysinfo would initialize com as
    // multithreaded there, so only the engine thread is allowed to poll
    pub fn monitor_snapshot(&self) -> sensors::Snapshot {
        match self.monitor.try_lock() {
            Ok(g) => g.snapshot().clone(),
            Err(_) => sensors::Snapshot::default(),
        }
    }

    // reads never wait on the poller: while a probe is fetching, the ui gets the
    // last snapshot, so first paint is instant and a slow lhm cannot stall the page
    pub fn monitor_json(&self) -> String {
        if let Ok(g) = self.monitor.try_lock() {
            let base = g.json();
            match self.monitor_cache.lock() {
                Ok(mut c) => *c = base,
                Err(e) => *e.into_inner() = base,
            }
        }
        let cached = match self.monitor_cache.lock() {
            Ok(c) => c.clone(),
            Err(e) => e.into_inner().clone(),
        };
        let mut v: serde_json::Value = match serde_json::from_str(&cached) {
            Ok(v) => v,
            Err(_) => return cached,
        };
        v["running"] = serde_json::Value::Bool(self.running());
        v["sink"] = serde_json::Value::String(self.sink.name().to_string());
        v.to_string()
    }

    pub fn history_json(&self, ids: &[String]) -> String {
        match self.monitor.try_lock() {
            Ok(g) => g.history_json(ids),
            Err(_) => "{}".to_string(),
        }
    }

    pub fn set_layout(&self, body: &str) -> bool {
        match self.monitor.lock() {
            Ok(mut g) => {
                let ok = g.set_layout(body);
                if ok {
                    self.publish_cache(&g);
                }
                ok
            }
            Err(e) => {
                let mut g = e.into_inner();
                let ok = g.set_layout(body);
                if ok {
                    self.publish_cache(&g);
                }
                ok
            }
        }
    }

    pub fn running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn scene_name(&self) -> String {
        match self.scene.lock() {
            Ok(g) => g.clone(),
            Err(e) => e.into_inner().clone(),
        }
    }

    pub fn status(&self) -> String {
        match self.status.lock() {
            Ok(g) => g.clone(),
            Err(e) => e.into_inner().clone(),
        }
    }

    pub fn preview(&self) -> Vec<u8> {
        match self.preview.lock() {
            Ok(g) => g.clone(),
            Err(e) => e.into_inner().clone(),
        }
    }

    pub fn preview_uri(&self) -> String {
        let frame = self.preview();
        if frame.is_empty() {
            return String::new();
        }
        format!("data:image/jpeg;base64,{}", b64(&frame))
    }

    pub fn slots(&self) -> Vec<Option<String>> {
        match self.slots.lock() {
            Ok(g) => g.clone(),
            Err(e) => e.into_inner().clone(),
        }
    }

    pub fn scenes(&self) -> Vec<(String, &'static str, bool)> {
        let active = self.scene_name();
        match self.scenes.lock() {
            Ok(g) => g.iter().map(|s| (s.name.clone(), s.kind, s.name == active)).collect(),
            Err(e) => e
                .into_inner()
                .iter()
                .map(|s| (s.name.clone(), s.kind, s.name == active))
                .collect(),
        }
    }

    pub fn scenes_json(&self) -> String {
        let items: Vec<String> = self
            .scenes()
            .iter()
            .map(|(n, k, a)| format!("{{\"name\":\"{}\",\"kind\":\"{k}\",\"active\":{a}}}", escape(n)))
            .collect();
        format!("[{}]", items.join(","))
    }

    pub fn status_json(&self) -> String {
        let s = self.monitor_snapshot();
        let slots: Vec<String> = self
            .slots()
            .iter()
            .map(|x| match x {
                Some(v) => format!("\"{}\"", escape(v)),
                None => "null".to_string(),
            })
            .collect();
        let dash = self.dashboard().map(|d| d.to_string()).unwrap_or_else(|| "null".into());
        format!(
            "{{\"running\":{},\"scene\":\"{}\",\"dashboard\":{},\"tick_ms\":{},\"status\":\"{}\",\"sink\":\"{}\",\"scenes\":{},\"slots\":[{}],\"sensors\":{{\"load\":{:.1},\"cpu\":{},\"gpu\":{},\"gpu_load\":{},\"ram_used\":{},\"ram_total\":{}}}}}",
            self.running(),
            escape(&self.scene_name()),
            dash,
            self.tick(),
            escape(&self.status()),
            self.sink.name(),
            self.scenes_json(),
            slots.join(","),
            s.cpu_load,
            s.cpu_temp.map(|t| format!("{t:.1}")).unwrap_or_else(|| "null".into()),
            s.gpu_temp.map(|t| t.to_string()).unwrap_or_else(|| "null".into()),
            s.gpu_load.map(|l| l.to_string()).unwrap_or_else(|| "null".into()),
            s.ram_used / 1024 / 1024,
            s.ram_total / 1024 / 1024
        )
    }

    fn set_status(&self, msg: &str) {
        match self.status.lock() {
            Ok(mut g) => *g = msg.to_string(),
            Err(e) => *e.into_inner() = msg.to_string(),
        }
    }

    fn set_preview(&self, frame: &[u8]) {
        match self.preview.lock() {
            Ok(mut g) => *g = frame.to_vec(),
            Err(e) => *e.into_inner() = frame.to_vec(),
        }
    }

    fn mark_slot(&self, slot: u8, scene: &str) {
        match self.slots.lock() {
            Ok(mut g) => g[slot as usize] = Some(scene.to_string()),
            Err(e) => e.into_inner()[slot as usize] = Some(scene.to_string()),
        }
    }

    fn current(&self) -> Option<Scene> {
        let name = self.scene_name();
        match self.scenes.lock() {
            Ok(g) => g.iter().find(|s| s.name == name).cloned(),
            Err(e) => e.into_inner().iter().find(|s| s.name == name).cloned(),
        }
    }

    pub fn kill_conflict(&self) -> bool {
        match self.monitor.lock() {
            Ok(g) => g.store().kill_conflict,
            Err(e) => e.into_inner().store().kill_conflict,
        }
    }

    pub fn conflict_status_json(&self) -> String {
        let running = conflict::list_conflicts();
        serde_json::json!({
            "running": running,
            "kill_conflict": self.kill_conflict(),
        })
        .to_string()
    }

    pub fn save_scene(&self, filename: &str, bytes: &[u8]) -> Result<String, String> {
        let safe: String = filename
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
            .collect();
        if safe.is_empty() || safe.starts_with('.') {
            return Err("invalid file name".to_string());
        }
        let path = PathBuf::from(&safe);
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let target_dir = match ext.as_str() {
            "html" | "htm" => resolve_dir(&self.cfg.engine.templates, true),
            "png" | "jpg" | "jpeg" | "gif" => resolve_dir(&self.cfg.engine.media, true),
            _ => return Err("supported formats: png, jpg, gif, html".to_string()),
        };
        let _ = std::fs::create_dir_all(&target_dir);
        let dest = target_dir.join(&safe);
        std::fs::write(&dest, bytes).map_err(|e| e.to_string())?;
        let stem = dest
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        self.rescan();
        self.set_scene(&stem);
        Ok(stem)
    }

    pub fn delete_scene(&self, name: &str) -> Result<(), String> {
        let found = match self.scenes.lock() {
            Ok(g) => g.iter().find(|s| s.name == name).cloned(),
            Err(e) => e.into_inner().iter().find(|s| s.name == name).cloned(),
        };
        let Some(scene) = found else {
            return Err(format!("scene {name} not found"));
        };
        std::fs::remove_file(&scene.path).map_err(|e| e.to_string())?;
        self.rescan();
        Ok(())
    }

    pub fn apply_lights(
        &self,
        mode: &str,
        r: u8,
        g: u8,
        b: u8,
        pace: u8,
        on: bool,
    ) -> Result<(), String> {
        let snap = self.monitor_snapshot();
        let cols = lights::colours_with(mode, (r, g, b), &snap);
        device::with(|dev| dev.send_lights(&cols, pace, on))
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }

    fn wait_tick(&self, ms: u64) {
        let total = ms.max(250);
        let mut waited = 0u64;
        while waited < total {
            if self.dirty.load(Ordering::Relaxed) {
                return;
            }
            let step = (total - waited).min(100);
            std::thread::sleep(Duration::from_millis(step));
            waited += step;
        }
    }

    pub fn run(&self) {
        let mut last_shown: Option<(PathBuf, SystemTime)> = None;
        let mut last_data_key = String::new();
        let mut active_dash: Option<u8> = None;

        loop {
            if !self.running.load(Ordering::Relaxed) {
                self.set_status("stream paused");
                self.wait_tick(300);
                continue;
            }
            let woke = self.dirty.swap(false, Ordering::Relaxed);

            // built-in firmware live dashboard: 1s live updates in RAM, zero loading screen
            if let Some(layout) = self.dashboard() {
                let snap = self.poll(true);
                let setup_needed = active_dash != Some(layout) || woke;
                let res = device::with(|dev| {
                    if setup_needed {
                        sync_local_time(dev);
                        if layout == 99 {
                            dev.set_mode(device::MODE_RECORDER).map_err(|e| e.to_string())?;
                            dev.set_recorder(false).map_err(|e| e.to_string())?;
                        } else {
                            dev.set_mode(device::MODE_SITUATIONAL).map_err(|e| e.to_string())?;
                            let style = if layout == 0 { 1 } else { 0 };
                            dev.set_dashboard(layout, style, 1).map_err(|e| e.to_string())?;
                        }
                    }
                    sensors::feed(dev, &snap).map_err(|e| e.to_string())
                });
                match res {
                    Ok(Ok(())) => {
                        active_dash = Some(layout);
                        last_shown = None;
                        self.set_status("live firmware dashboard (zero loading)");
                    }
                    Ok(Err(e)) => {
                        active_dash = None;
                        self.set_status(&format!("dashboard: {e}"));
                    }
                    Err(e) => {
                        active_dash = None;
                        self.set_status(&format!("dashboard: {e}"));
                    }
                }
                self.wait_tick(1000);
                continue;
            }
            active_dash = None;

            let scene = match self.current() {
                Some(s) => s,
                None => {
                    self.set_status("no active scene, pick one");
                    self.wait_tick(self.tick());
                    continue;
                }
            };

            let stamp = std::fs::metadata(&scene.path)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);

            let is_anim_tpl = scene.kind == KIND_DATA
                && render::anim_spec(&scene.path.display().to_string()).is_some();

            // static image/gif already displayed on the panel and unchanged: idle until scene changes
            if scene.kind != KIND_DATA
                && !woke
                && last_shown.as_ref() == Some(&(scene.path.clone(), stamp))
            {
                self.poll(false);
                self.wait_tick(self.tick());
                continue;
            }

            // live templates refresh fast local sensors (sysinfo + afterburner) every tick
            let snap = self.poll(scene.kind == KIND_DATA || woke);
            if scene.kind == KIND_DATA && !woke {
                let minute = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map(|d| d.as_secs() / 60)
                    .unwrap_or(0);
                let data_key = if is_anim_tpl {
                    // pure animated templates loop forever in cooler RAM with zero reload;
                    // templates with live sensor tokens refresh once per minute
                    let has_live_tokens = std::fs::read_to_string(&scene.path)
                        .map(|s| s.contains("{{cpu_") || s.contains("{{gpu_") || s.contains("{{ram_") || s.contains("{{ag_"))
                        .unwrap_or(false);
                    if has_live_tokens {
                        format!("{}|{}", scene.name, minute)
                    } else {
                        format!("{}|static_ram_loop", scene.name)
                    }
                } else {
                    format!(
                        "{}|{}|{}|{}|{}|{}",
                        scene.name,
                        minute,
                        snap.cpu_temp.map(|t| t.round() as i32).unwrap_or(-1),
                        snap.cpu_load.round() as i32,
                        snap.gpu_temp.unwrap_or(0),
                        snap.ram_used / (512 * 1024 * 1024)
                    )
                };
                if data_key == last_data_key {
                    self.wait_tick(self.tick());
                    continue;
                }
                last_data_key = data_key;
            } else {
                last_data_key.clear();
            }
            let out = match build_output(&scene, &self.cfg, &snap) {
                Err(e) => {
                    self.set_status(&format!("{}: {e}", scene.name));
                    self.wait_tick(self.tick());
                    continue;
                }
                Ok(o) => o,
            };

            if let Some(f) = first_frame(&out) {
                self.set_preview(f);
            }

            let slot = LIVE_GIF_SLOT;

            match self.sink.send(&device::file_id(&scene.name), &out, slot, &snap) {
                Ok(()) => {
                    last_shown = Some((scene.path.clone(), stamp));
                    self.set_status(&format!(
                        "streaming {} on {}, slot {slot}",
                        scene.name,
                        self.sink.name()
                    ));
                    self.mark_slot(slot, &scene.name);
                }
                Err(e) => {
                    last_shown = None;
                    if self.kill_conflict() && e.to_lowercase().contains("held") {
                        let note = conflict::terminate_conflicts();
                        self.set_status(&format!("{}: {e} ({note})", scene.name));
                    } else {
                        self.set_status(&format!("{}: {e}", scene.name));
                    }
                }
            }
            self.wait_tick(self.tick());
        }
    }
}

fn sync_local_time(dev: &device::Mystique) {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTimeWin {
            year: u16,
            month: u16,
            dow: u16,
            day: u16,
            hour: u16,
            min: u16,
            sec: u16,
            ms: u16,
        }
        unsafe extern "system" {
            fn GetLocalTime(st: *mut SystemTimeWin);
        }
        let mut st = SystemTimeWin { year: 0, month: 0, dow: 0, day: 0, hour: 0, min: 0, sec: 0, ms: 0 };
        unsafe { GetLocalTime(&mut st) };
        let _ = dev.set_time_local(st.year, st.month as u8, st.day as u8, st.hour as u8, st.min as u8, st.sec as u8);
    }
    #[cfg(not(windows))]
    {
        let _ = dev;
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn first_frame(out: &Output) -> Option<&[u8]> {
    match out {
        Output::Frame(j) => Some(j),
        Output::Animation { frames, .. } => frames.first().map(|f| f.as_slice()),
    }
}

fn resolve_dir(rel: &str, for_write: bool) -> PathBuf {
    let p = PathBuf::from(rel);
    if p.exists() {
        return p;
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|x| x.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    let candidates = [
        exe_dir.join(rel),
        PathBuf::from("..").join(rel),
        PathBuf::from("../..").join(rel),
    ];
    for c in &candidates {
        if c.exists() {
            return c.clone();
        }
    }
    if for_write {
        // prefer repo root ../../<rel> when running from gui/src-tauri
        if PathBuf::from("../../Cargo.toml").exists() {
            return PathBuf::from("../..").join(rel);
        }
    }
    p
}

fn scan(cfg: &Config) -> Vec<Scene> {
    let mut out = Vec::new();
    for rel in [&cfg.engine.templates, &cfg.engine.media] {
        let dir = resolve_dir(rel, false);
        let entries = match std::fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .map(|n| n.to_string_lossy().starts_with('.'))
                .unwrap_or(false)
            {
                continue;
            }
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let kind = match ext.as_str() {
                "html" | "htm" => KIND_DATA,
                "gif" => KIND_ANIMATION,
                "png" | "jpg" | "jpeg" => KIND_IMAGE,
                _ => continue,
            };
            let name = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !out.iter().any(|s: &Scene| s.name == name) {
                out.push(Scene { name, path, kind });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn build_output(scene: &Scene, cfg: &Config, snap: &sensors::Snapshot) -> Result<Output, String> {
    match scene.kind {
        KIND_DATA => {
            let data = data_map(snap, session::latest());
            let path = scene.path.display().to_string();
            if let Some((frames, total_ms)) = render::anim_spec(&path) {
                let list = render::render_animation(&path, &cfg.render, &data, frames, total_ms)
                    .map_err(|e| e.to_string())?;
                return Ok(Output::Animation {
                    frames: list,
                    total_ms,
                });
            }
            let jpeg = render::render_with(&path, &cfg.render, &data)
                .map_err(|e| e.to_string())?;
            Ok(Output::Frame(jpeg))
        }
        KIND_IMAGE => {
            let img = image::open(&scene.path).map_err(|e| e.to_string())?;
            Ok(Output::Frame(render::encode_jpeg_420(&img, cfg.render.jpeg_quality)?))
        }
        _ => {
            let bytes = std::fs::read(&scene.path).map_err(|e| e.to_string())?;
            let decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes))
                .map_err(|e| format!("gif: {e}"))?;
            let mut frames = Vec::new();
            let mut total: u64 = 0;
            let max_frames = cfg.engine.max_frames.min(30);
            let gif_quality = cfg.render.jpeg_quality.min(55);
            for frame in decoder.into_frames() {
                let frame = match frame {
                    Ok(f) => f,
                    Err(e) => return Err(format!("gif: {e}")),
                };
                let (numer, denom) = frame.delay().numer_denom_ms();
                let delay = ((numer / denom.max(1)).max(1)) as u64;
                if total + delay > 65535 || frames.len() as u16 >= max_frames {
                    break;
                }
                total += delay;
                let dyn_img = image::DynamicImage::ImageRgba8(frame.into_buffer());
                frames.push(render::encode_jpeg_420(&dyn_img, gif_quality)?);
            }
            if frames.is_empty() {
                return Err("gif has no frames".to_string());
            }
            Ok(Output::Animation {
                frames,
                total_ms: total as u16,
            })
        }
    }
}

// the values a template can ask for with {{name}}
pub fn data_map(snap: &sensors::Snapshot, s: Option<session::Session>) -> Vec<(String, String)> {
    let temp = snap.cpu_temp.map(|t| format!("{t:.0}")).unwrap_or_else(|| "-".to_string());
    let gpu = snap.gpu_temp.map(|t| format!("{t}")).unwrap_or_else(|| "-".to_string());
    let gpu_load = snap.gpu_load.map(|l| l.to_string()).unwrap_or_else(|| "-".to_string());
    let ram_used = snap.ram_used / 1024 / 1024;
    let ram_total = (snap.ram_total / 1024 / 1024).max(1);
    let ram_pct = (ram_used * 100) / ram_total;
    let ram_gb = format!("{:.1}", ram_used as f64 / 1024.0);
    let ram_total_gb = format!("{:.0}", ram_total as f64 / 1024.0);
    let load = format!("{:.0}", snap.cpu_load);
    let (provider, model, dir, last, reply, age, turns, tokens, status) = match s {
        None => (
            "Antigravity".to_string(),
            "Idle".to_string(),
            "no workspace".to_string(),
            "Waiting for next prompt...".to_string(),
            String::new(),
            0u64,
            0u32,
            "0".to_string(),
            "idle".to_string(),
        ),
        Some(x) => {
            let tok = if x.tokens >= 1000 {
                format!("{:.1}k", x.tokens as f64 / 1000.0)
            } else {
                x.tokens.to_string()
            };
            let st = if x.age_min <= 2 { "active" } else { "recent" }.to_string();
            (
                x.provider,
                x.model,
                base_name(&x.dir),
                x.last,
                x.reply,
                x.age_min,
                x.turns,
                tok,
                st,
            )
        }
    };
    let age_label = if age == 0 {
        "live now".to_string()
    } else {
        format!("{age}m ago")
    };
    vec![
        ("cpu_temp".to_string(), temp),
        ("cpu_load".to_string(), load),
        ("gpu_temp".to_string(), gpu),
        ("gpu_load".to_string(), gpu_load),
        ("ram_used".to_string(), format!("{ram_used}")),
        ("ram_total".to_string(), format!("{ram_total}")),
        ("ram_gb".to_string(), ram_gb),
        ("ram_total_gb".to_string(), ram_total_gb),
        ("ram_pct".to_string(), format!("{ram_pct}")),
        ("ag_provider".to_string(), provider),
        ("ag_model".to_string(), model.clone()),
        ("ag_dir".to_string(), dir.clone()),
        ("ag_last".to_string(), last.clone()),
        ("ag_reply".to_string(), reply),
        ("ag_age".to_string(), age_label),
        ("ag_turns".to_string(), turns.to_string()),
        ("ag_tokens".to_string(), tokens),
        ("ag_status".to_string(), status),
        ("claude_model".to_string(), model),
        ("claude_dir".to_string(), dir),
        ("claude_last".to_string(), last),
        ("claude_age".to_string(), format!("{age}")),
    ]
}

fn base_name(p: &str) -> String {
    let flat = p.replace('\\', "/");
    flat.split('/').filter(|x| !x.is_empty()).last().unwrap_or(p).to_string()
}

fn b64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = *chunk.get(1).unwrap_or(&0) as u32;
        let c = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (a << 16) | (b << 8) | c;
        s.push(T[((n >> 18) & 63) as usize] as char);
        s.push(T[((n >> 12) & 63) as usize] as char);
        s.push(if chunk.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        s.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    s
}
