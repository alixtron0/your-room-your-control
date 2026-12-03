// hardware probes: sysinfo, nvidia-smi and the lhm web api, sources as trait impls

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::net::ToSocketAddrs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Config;
use crate::sensors;

#[derive(Serialize, Clone)]
pub struct Metric {
    pub id: String,
    pub group: String,
    pub name: String,
    pub value: Option<f64>,
    pub unit: String,
}

pub trait Probe: Send {
    fn name(&self) -> &'static str;
    // (metrics, fresh, error); fresh means values were re-read this pass
    fn read(&mut self, store: &Store) -> (Vec<Metric>, bool, String);
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Widget {
    pub id: String,
    pub title: String,
    pub size: String,
    #[serde(default)]
    pub spark: bool,
    #[serde(default)]
    pub color: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub poll_seconds: u64,
    #[serde(default)]
    pub lhm_enabled: bool,
    #[serde(default)]
    pub lhm_url: String,
    #[serde(default)]
    pub kill_conflict: bool,
    #[serde(default)]
    pub widgets: Vec<Widget>,
}

pub struct Monitor {
    probes: Vec<Box<dyn Probe>>,
    by_probe: HashMap<&'static str, Vec<Metric>>,
    metrics: Vec<Metric>,
    errors: HashMap<String, String>,
    history: HashMap<String, Vec<f64>>,
    store: Store,
    last: Instant,
    polled: bool,
    snap: sensors::Snapshot,
    path: PathBuf,
}

const HISTORY_KEEP: usize = 240;

fn store_path() -> PathBuf {
    if let Ok(dir) = std::env::var("APPDATA").or_else(|_| std::env::var("XDG_CONFIG_HOME")) {
        let base = PathBuf::from(dir).join("roomctl");
        let _ = std::fs::create_dir_all(&base);
        return base.join("monitor.json");
    }
    PathBuf::from("monitor.json")
}

impl Monitor {
    pub fn new(cfg: &Config) -> Monitor {
        let path = store_path();
        let mut store = Store {
            poll_seconds: cfg.sensors.poll_seconds,
            lhm_enabled: true,
            lhm_url: cfg.sensors.lhm_url.clone(),
            kill_conflict: cfg.device.kill_conflict,
            widgets: Vec::new(),
        };
        let legacy = PathBuf::from("monitor.json");
        let text = std::fs::read_to_string(&path).or_else(|_| std::fs::read_to_string(&legacy));
        if let Ok(text) = text {
            if let Ok(loaded) = serde_json::from_str::<Store>(&text) {
                store = loaded;
            }
        }
        let mut m = Monitor {
            probes: Vec::new(),
            by_probe: HashMap::new(),
            metrics: Vec::new(),
            errors: HashMap::new(),
            history: HashMap::new(),
            store,
            last: Instant::now(),
            polled: false,
            snap: sensors::Snapshot::default(),
            path,
        };
        // fast local probes first, network probe (lhm) last so timeouts never delay initial data
        m.probes.push(Box::new(SysProbe::new()));
        m.probes.push(Box::new(MahmProbe::new()));
        m.probes.push(Box::new(NvidiaProbe::new()));
        m.probes.push(Box::new(LhmProbe::new()));
        m
    }

    pub fn poll(&mut self, force: bool) {
        self.poll_with(force, |_| {});
    }

    pub fn poll_with<F: FnMut(&Monitor)>(&mut self, force: bool, mut on_update: F) {
        if self.polled && !force && self.last.elapsed().as_secs() < self.store.poll_seconds.max(2) {
            return;
        }
        let store = self.store.clone();
        let n = self.probes.len();
        for idx in 0..n {
            let (name, found, fresh, err) = {
                let p = &mut self.probes[idx];
                let name = p.name();
                let (found, fresh, err) = p.read(&store);
                (name, found, fresh, err)
            };
            if !err.is_empty() {
                self.errors.insert(name.to_string(), err);
            } else {
                self.errors.remove(name);
                if fresh {
                    for m in &found {
                        if let Some(v) = m.value {
                            let h = self.history.entry(m.id.clone()).or_default();
                            h.push(round2(v));
                            if h.len() > HISTORY_KEEP {
                                h.remove(0);
                            }
                        }
                    }
                }
                self.by_probe.insert(name, found);
            }
            self.rebuild_metrics();
            on_update(self);
        }
        self.polled = true;
        self.last = Instant::now();
    }

    fn rebuild_metrics(&mut self) {
        self.metrics.clear();
        for p in &self.probes {
            if let Some(list) = self.by_probe.get(p.name()) {
                self.metrics.extend(list.iter().cloned());
            }
        }
        self.snap = build_snap(&self.metrics);
    }

    fn save(&mut self) {
        if let Ok(json) = serde_json::to_string(&self.store) {
            let _ = std::fs::write(&self.path, json);
        }
    }

    pub fn set_layout(&mut self, body: &str) -> bool {
        let v: Value = match serde_json::from_str::<Value>(body) {
            Ok(v) if v.is_object() => v,
            _ => return false,
        };
        if let Some(w) = v.get("widgets") {
            if let Ok(ws) = serde_json::from_value::<Vec<Widget>>(w.clone()) {
                self.store.widgets = ws;
            }
        }
        if let Some(p) = v.get("poll_seconds").and_then(|p| p.as_u64()) {
            self.store.poll_seconds = p.max(1).min(300);
        }
        if let Some(u) = v.get("lhm_url").and_then(|u| u.as_str()) {
            self.store.lhm_url = u.to_string();
        }
        if let Some(e) = v.get("lhm_enabled").and_then(|e| e.as_bool()) {
            self.store.lhm_enabled = e;
        }
        if let Some(k) = v.get("kill_conflict").and_then(|k| k.as_bool()) {
            self.store.kill_conflict = k;
        }
        self.save();
        true
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn metrics(&self) -> &Vec<Metric> {
        &self.metrics
    }

    pub fn snapshot(&self) -> &sensors::Snapshot {
        &self.snap
    }

    pub fn json(&self) -> String {
        let sources: Vec<Value> = self
            .probes
            .iter()
            .map(|p| {
                serde_json::json!({
                    "name": p.name(),
                    "error": self.errors.get(p.name()).cloned().unwrap_or_default(),
                })
            })
            .collect();
        let metrics: Vec<Value> = self
            .metrics
            .iter()
            .map(|m| {
                serde_json::json!({
                    "id": m.id,
                    "group": m.group,
                    "name": m.name,
                    "value": m.value,
                    "unit": m.unit,
                })
            })
            .collect();
        let widgets: Vec<Value> = self
            .store
            .widgets
            .iter()
            .map(|w| {
                serde_json::json!({
                    "id": w.id,
                    "title": w.title,
                    "size": w.size,
                    "spark": w.spark,
                    "color": w.color,
                })
            })
            .collect();
        serde_json::json!({
            "sources": sources,
            "poll_seconds": self.store.poll_seconds,
            "kill_conflict": self.store.kill_conflict,
            "lhm": {
                "enabled": self.store.lhm_enabled,
                "url": self.store.lhm_url,
            },
            "metrics": metrics,
            "widgets": widgets,
        })
        .to_string()
    }

    pub fn history_json(&self, ids: &[String]) -> String {
        let mut map = serde_json::Map::new();
        for id in ids {
            if let Some(h) = self.history.get(id) {
                map.insert(
                    id.clone(),
                    Value::Array(h.iter().map(|v| Value::from(*v)).collect()),
                );
            }
        }
        Value::Object(map).to_string()
    }
}

// the values the engine already relies on, read back out of the flat metric list
fn build_snap(metrics: &[Metric]) -> sensors::Snapshot {
    let get = |id: &str| metrics.iter().find(|m| m.id == id).and_then(|m| m.value);
    let cpu_temp = metrics
        .iter()
        .find(|m| {
            m.unit == "C"
                && (m.group == "cpu" || m.group == "thermal")
                && (m.name.to_lowercase().contains("cpu") || m.name.to_lowercase().contains("package"))
        })
        .and_then(|m| m.value);
    let cpu_freq_ghz = metrics
        .iter()
        .find(|m| m.group == "cpu" && m.name.to_lowercase().contains("clock"))
        .and_then(|m| m.value.map(|v| if m.unit == "MHz" { (v / 1000.0) as f32 } else { v as f32 }));
    sensors::Snapshot {
        cpu_load: get("sys.load").unwrap_or(0.0) as f32,
        ram_used: (get("sys.mem_used").unwrap_or(0.0) * 1048576.0) as u64,
        ram_total: (get("sys.mem_total").unwrap_or(0.0) * 1048576.0) as u64,
        gpu_temp: get("gpu.temp").map(|t| t as u32),
        gpu_load: get("gpu.load").map(|l| l as u32),
        cpu_temp: cpu_temp.map(|t| t as f32),
        cpu_freq_ghz,
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn slug(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

struct SysProbe {
    sys: sysinfo::System,
    nets: sysinfo::Networks,
    comps: sysinfo::Components,
    disks: sysinfo::Disks,
    first: bool,
}

impl SysProbe {
    fn new() -> SysProbe {
        SysProbe {
            sys: sysinfo::System::new_all(),
            nets: sysinfo::Networks::new_with_refreshed_list(),
            // components use wmi over com, and sysinfo initializes com as multithreaded on the
            // thread that first refreshes them. build empty here so the real init happens on the
            // engine thread on the first read. tauri needs single threaded com on the main thread
            comps: sysinfo::Components::new(),
            disks: sysinfo::Disks::new_with_refreshed_list(),
            first: true,
        }
    }
}

impl Probe for SysProbe {
    fn name(&self) -> &'static str {
        "sysinfo"
    }

    fn read(&mut self, _store: &Store) -> (Vec<Metric>, bool, String) {
        if self.first {
            self.comps.refresh(true);
            self.first = false;
        } else {
            self.sys.refresh_all();
            self.nets.refresh(false);
            self.comps.refresh(false);
            self.disks.refresh(false);
        }
        let mut out = Vec::new();
        let add = |out: &mut Vec<Metric>, id: &str, group: &str, name: &str, value: Option<f64>, unit: &str| {
            out.push(Metric {
                id: id.to_string(),
                group: group.to_string(),
                name: name.to_string(),
                value,
                unit: unit.to_string(),
            });
        };
        add(&mut out, "sys.load", "cpu", "cpu load", Some(self.sys.global_cpu_usage() as f64), "%");
        add(&mut out, "sys.mem_used", "system", "memory used", Some(self.sys.used_memory() as f64 / 1048576.0), "MB");
        add(&mut out, "sys.mem_total", "system", "memory total", Some(self.sys.total_memory() as f64 / 1048576.0), "MB");
        add(&mut out, "sys.swap_used", "system", "swap used", Some(self.sys.used_swap() as f64 / 1048576.0), "MB");
        add(&mut out, "sys.uptime", "system", "uptime", Some(sysinfo::System::uptime() as f64 / 60.0), "min");
        add(&mut out, "sys.procs", "system", "processes", Some(self.sys.processes().len() as f64), "");
        for (i, c) in self.sys.cpus().iter().enumerate().take(32) {
            add(&mut out, &format!("sys.core{i}"), "cpu", &format!("core {i}"), Some(c.cpu_usage() as f64), "%");
        }
        for c in &self.comps {
            let id = format!("sys.{}", slug(c.label()));
            add(&mut out, &id, "thermal", c.label(), c.temperature().map(|t| t as f64), "C");
        }
        for d in &self.disks {
            if d.total_space() == 0 {
                continue;
            }
            let base = format!("sys.{}", slug(&d.name().to_string_lossy()));
            let u = d.usage();
            add(&mut out, &format!("{base}.activity"), "storage", &format!("{} activity", d.name().to_string_lossy()), Some((u.read_bytes + u.written_bytes) as f64 / 1048576.0), "MB/poll");
            add(&mut out, &format!("{base}.used"), "storage", &format!("{} used", d.name().to_string_lossy()), Some((d.total_space() - d.available_space()) as f64 / 1048576.0), "MB");
        }
        for (name, data) in &self.nets {
            let base = format!("sys.{}", slug(name));
            add(&mut out, &format!("{base}.rx"), "network", &format!("{name} rx"), Some(data.received() as f64 / 1024.0), "KB/s");
            add(&mut out, &format!("{base}.tx"), "network", &format!("{name} tx"), Some(data.transmitted() as f64 / 1024.0), "KB/s");
            add(&mut out, &format!("{base}.errrx"), "network", &format!("{name} rx errors"), Some(data.errors_on_received() as f64), "");
            add(&mut out, &format!("{base}.errtx"), "network", &format!("{name} tx errors"), Some(data.errors_on_transmitted() as f64), "");
        }
        (out, true, String::new())
    }
}

struct MahmProbe;

impl MahmProbe {
    fn new() -> MahmProbe {
        MahmProbe
    }
}

// reads live hardware telemetry from MSI Afterburner shared memory (MAHMSharedMemory)
impl Probe for MahmProbe {
    fn name(&self) -> &'static str {
        "afterburner"
    }

    #[cfg(not(windows))]
    fn read(&mut self, _store: &Store) -> (Vec<Metric>, bool, String) {
        (Vec::new(), false, "windows only".to_string())
    }

    #[cfg(windows)]
    fn read(&mut self, _store: &Store) -> (Vec<Metric>, bool, String) {
        use std::ffi::c_void;

        const FILE_MAP_READ: u32 = 0x0004;
        const MAHM_SIG: u32 = 0x4D41_484D;

        unsafe extern "system" {
            fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
            fn MapViewOfFile(handle: *mut c_void, access: u32, hi: u32, lo: u32, bytes: usize) -> *const u8;
            fn UnmapViewOfFile(ptr: *const c_void) -> i32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }

        let wide: Vec<u16> = "MAHMSharedMemory\0".encode_utf16().collect();
        let handle = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) };
        if handle.is_null() {
            return (Vec::new(), false, "not running".to_string());
        }
        let base = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0) };
        if base.is_null() {
            unsafe { CloseHandle(handle) };
            return (Vec::new(), false, "map failed".to_string());
        }

        let read_u32 = |off: usize| -> u32 {
            let mut b = [0u8; 4];
            unsafe { std::ptr::copy_nonoverlapping(base.add(off), b.as_mut_ptr(), 4) };
            u32::from_le_bytes(b)
        };
        let read_f32 = |off: usize| -> f32 {
            let mut b = [0u8; 4];
            unsafe { std::ptr::copy_nonoverlapping(base.add(off), b.as_mut_ptr(), 4) };
            f32::from_le_bytes(b)
        };
        let read_cstr = |off: usize, max: usize| -> String {
            let slice = unsafe { std::slice::from_raw_parts(base.add(off), max) };
            let end = slice.iter().position(|&c| c == 0).unwrap_or(max);
            slice[..end]
                .iter()
                .map(|&b| if b == 0xB0 { '°' } else { b as char })
                .collect()
        };

        let sig = read_u32(0);
        let hdr_size = read_u32(8) as usize;
        let num_entries = (read_u32(12) as usize).min(512);
        let entry_size = read_u32(16) as usize;

        let mut out = Vec::new();
        if sig == MAHM_SIG && hdr_size >= 20 && entry_size >= 1304 {
            for i in 0..num_entries {
                let off = hdr_size + i * entry_size;
                let val = read_f32(off + 260 * 5);
                if !val.is_finite() || val.abs() > 1e30 {
                    continue;
                }
                let raw_name = read_cstr(off, 260);
                let raw_unit = read_cstr(off + 260, 260);
                let Some((group, name, unit)) = map_mahm(&raw_name, &raw_unit) else {
                    continue;
                };
                out.push(Metric {
                    id: format!("mahm.{}", slug(&raw_name)),
                    group: group.to_string(),
                    name,
                    value: Some(round2(val as f64)),
                    unit,
                });
            }
        }

        unsafe {
            UnmapViewOfFile(base as *const c_void);
            CloseHandle(handle);
        }

        if out.is_empty() {
            return (Vec::new(), false, "no sensors".to_string());
        }
        (out, true, String::new())
    }
}

fn map_mahm(raw_name: &str, raw_unit: &str) -> Option<(&'static str, String, String)> {
    let low = raw_name.to_lowercase();
    // skip per-thread CPU1..CPU24 duplicates and noisy GPU engine/limit counters
    if low.starts_with("cpu") && low.as_bytes().get(3).is_some_and(|b| b.is_ascii_digit()) {
        return None;
    }
    if low.contains("engine ")
        || low.contains(" limit")
        || low.contains("dedicated memory")
        || low.contains("shared memory")
        || low.starts_with("net")
        || low.starts_with("ram ")
        || low.starts_with("commit ")
        || low.starts_with("free disk")
        || low.contains("read rate")
        || low.contains("write rate")
        || low.ends_with(" usage")
        || low == "frametime"
        || low == "ping"
    {
        return None;
    }

    let unit = match raw_unit.trim() {
        "°C" | "C" => "C".to_string(),
        "RPM" => "rpm".to_string(),
        "FPS" => "fps".to_string(),
        u => u.to_string(),
    };

    let group = if low.starts_with("cpu ") {
        if low.contains("fan") {
            "fan"
        } else if low.contains("voltage") {
            "voltage"
        } else {
            "cpu"
        }
    } else if low.contains("temperature") {
        "thermal"
    } else if low.contains("fan") {
        "fan"
    } else if low.contains("voltage") {
        "voltage"
    } else if low.starts_with("gpu") || low.starts_with("framerate") {
        "gpu"
    } else {
        return None;
    };

    let name = raw_name
        .replace("temperature", "temp")
        .replace("Temperature", "temp")
        .to_lowercase();
    Some((group, name, unit))
}

struct NvidiaProbe {
    metrics: Vec<Metric>,
    last: Instant,
    first: bool,
}

impl NvidiaProbe {
    fn new() -> NvidiaProbe {
        NvidiaProbe {
            metrics: Vec::new(),
            last: Instant::now(),
            first: true,
        }
    }
}

// one process spawn is not cheap, so the gpu is re-read at most every 15s
impl Probe for NvidiaProbe {
    fn name(&self) -> &'static str {
        "nvidia"
    }

    fn read(&mut self, _store: &Store) -> (Vec<Metric>, bool, String) {
        if !self.first && self.last.elapsed().as_secs() < 15 {
            return (self.metrics.clone(), false, String::new());
        }
        let mut cmd = Command::new("nvidia-smi");
        cmd.args([
            "--query-gpu=name,temperature.gpu,utilization.gpu,utilization.memory,memory.used,memory.total,power.draw,power.limit,fan.speed,clocks.current.sm",
            "--format=csv,noheader,nounits",
        ]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let out = cmd.output();
        let out = match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            Ok(o) => return (self.metrics.clone(), false, String::from_utf8_lossy(&o.stderr).trim().to_string()),
            Err(e) => return (self.metrics.clone(), false, e.to_string()),
        };
        self.metrics.clear();
        let fields = [
            "name", "temp", "load", "mem_load", "mem_used", "mem_total", "power", "power_limit", "fan", "sm_clock",
        ];
        for (i, line) in out.lines().enumerate() {
            let parts: Vec<String> = line.split(',').map(|p| p.trim().to_string()).collect();
            let prefix = if out.lines().count() > 1 { format!("gpu{}", i + 1) } else { "gpu".to_string() };
            for (j, f) in fields.iter().enumerate() {
                let Some(v) = parts.get(j) else { continue };
                if *f == "name" {
                    self.metrics.push(Metric {
                        id: format!("{prefix}.id"),
                        group: "gpu".to_string(),
                        name: "name".to_string(),
                        value: None,
                        unit: v.clone(),
                    });
                    continue;
                }
                let value = v.parse::<f64>().ok();
                let unit = match *f {
                    "temp" => "C",
                    "power" | "power_limit" => "W",
                    "fan" => "%",
                    "sm_clock" => "MHz",
                    "mem_used" | "mem_total" => "MB",
                    _ => "%",
                };
                self.metrics.push(Metric {
                    id: format!("{prefix}.{f}"),
                    group: "gpu".to_string(),
                    name: f.replace('_', " "),
                    value,
                    unit: unit.to_string(),
                });
            }
        }
        self.last = Instant::now();
        self.first = false;
        (self.metrics.clone(), true, String::new())
    }
}

struct LhmProbe {
    metrics: Vec<Metric>,
    err: String,
    last: Instant,
    first: bool,
}

impl LhmProbe {
    fn new() -> LhmProbe {
        LhmProbe {
            metrics: Vec::new(),
            err: String::new(),
            last: Instant::now(),
            first: true,
        }
    }
}

// the lhm web api is the only source with motherboard sensors, voltages and fans;
// it needs LibreHardwareMonitor running with the remote web server enabled
impl Probe for LhmProbe {
    fn name(&self) -> &'static str {
        "lhm"
    }

    fn read(&mut self, store: &Store) -> (Vec<Metric>, bool, String) {
        if !store.lhm_enabled {
            return (self.metrics.clone(), false, "disabled".to_string());
        }
        // after a failure the status is held and the host retried at most every 30s,
        // so a dead lhm cannot make every poll slow. the first read still runs once
        if !self.err.is_empty() {
            if self.last.elapsed().as_secs() < 30 {
                return (self.metrics.clone(), false, self.err.clone());
            }
        } else if !self.first && self.last.elapsed().as_secs() < 10 {
            return (self.metrics.clone(), false, String::new());
        }
        let url = format!("{}/data.json", store.lhm_url.trim_end_matches('/'));
        let body = match fetch(&url) {
            Ok(b) => b,
            Err(e) => {
                self.err = format!("lhm offline ({e})");
                self.last = Instant::now();
                return (self.metrics.clone(), false, self.err.clone());
            }
        };
        let tree = match serde_json::from_str::<Value>(&body) {
            Ok(v) => v,
            Err(_) => return (self.metrics.clone(), false, "not json".to_string()),
        };
        self.metrics.clear();
        match &tree {
            Value::Array(arr) => {
                for n in arr {
                    walk(n, &mut Vec::new(), &mut self.metrics);
                }
            }
            Value::Object(o) => {
                let kids = o
                    .get("hardware")
                    .or_else(|| o.get("nodes"))
                    .or_else(|| o.get("children"))
                    .and_then(|v| v.as_array())
                    .cloned();
                if let Some(arr) = kids {
                    for n in arr {
                        walk(&n, &mut Vec::new(), &mut self.metrics);
                    }
                } else {
                    walk(&tree, &mut Vec::new(), &mut self.metrics);
                }
            }
            _ => {}
        }
        self.err.clear();
        self.last = Instant::now();
        self.first = false;
        (self.metrics.clone(), true, String::new())
    }
}

fn fetch(url: &str) -> Result<String, String> {
    let rest = url.strip_prefix("http://").ok_or("http url only")?;
    let (hostport, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = match hostport.split_once(':') {
        Some((h, p)) => (h, p.parse().unwrap_or(80)),
        None => (hostport, 80),
    };
    // bounded connect: an unreachable host must not stall the poller for the
    // os default (~20s), the ui shows sources from cache
    let addr = (host, port).to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("no address")?;
    let mut sock = TcpStream::connect_timeout(&addr, Duration::from_millis(800)).map_err(|e| format!("lhm offline ({e})"))?;
    sock.set_read_timeout(Some(Duration::from_millis(1000))).map_err(|e| e.to_string())?;
    let req = format!("GET /{path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    sock.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = sock.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > 128_000 {
            break;
        }
        let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n");
        if let Some(e) = head_end {
            let head = String::from_utf8_lossy(&raw[..e]).to_string();
            let cl = head
                .lines()
                .find(|l| l.to_lowercase().starts_with("content-length:"))
                .and_then(|l| l.split(':').nth(1))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if raw.len() >= e + 4 + cl && cl > 0 {
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&raw).to_string();
    let start = match (text.find('{'), text.find('[')) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return Err("no json from lhm".to_string()),
    };
    Ok(text[start..].to_string())
}

fn walk(node: &Value, path: &mut Vec<String>, out: &mut Vec<Metric>) {
    let name = node
        .get("name")
        .and_then(|v| v.as_str())
        .or_else(|| node.get("text").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    let container = node.get("sensors").is_some() || node.get("children").is_some();
    let pushed = !name.is_empty() && container;
    if pushed {
        path.push(slug(&name));
    }
    // flat entries where the node itself is the sensor
    let stype = node
        .get("type")
        .or_else(|| node.get("sensor_type"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    if !stype.is_empty() && !container && node.get("value").is_some() {
        emit(&stype, &name, node.get("value"), path, out);
    }
    if let Some(sensors) = node.get("sensors").and_then(|v| v.as_array()) {
        for s in sensors {
            let sname = s.get("name").and_then(|v| v.as_str()).unwrap_or("sensor").to_string();
            let stype = s
                .get("type")
                .or_else(|| s.get("sensor_type"))
                .and_then(|v| v.as_str())
                .unwrap_or("other")
                .to_lowercase();
            emit(&stype, &sname, s.get("value"), path, out);
        }
    }
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for c in children {
            walk(c, path, out);
        }
    }
    if pushed {
        path.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lhm_backs_off_after_failure() {
        let store = Store {
            lhm_enabled: true,
            lhm_url: "http://192.0.2.1:8085".to_string(),
            ..Default::default()
        };
        let mut probe = LhmProbe::new();
        let (_, _, err) = probe.read(&store);
        assert!(err.contains("offline"));

        let start = Instant::now();
        let (_, fresh, err2) = probe.read(&store);
        assert!(!fresh, "backoff must return the cache, not hit the network");
        assert_eq!(err2, err, "the offline state is kept between retries");
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn mahm_reads_cpu_temp_when_running() {
        let mut probe = MahmProbe::new();
        let (found, fresh, err) = probe.read(&Store::default());
        if err == "not running" {
            return;
        }
        assert!(fresh, "live afterburner read should be fresh");
        let snap = build_snap(&found);
        assert!(snap.cpu_temp.is_some(), "cpu_temp should be populated from afterburner");
        for m in &found {
            if m.group == "cpu" || m.group == "thermal" {
                println!("  [{}] {} = {:?} {}", m.group, m.name, m.value, m.unit);
            }
        }
        println!("  snapshot cpu_temp = {:?}", snap.cpu_temp);
    }
}

fn emit(stype: &str, name: &str, value: Option<&Value>, path: &[String], out: &mut Vec<Metric>) {
    let group = match stype {
        "temperature" => "thermal",
        "voltage" => "voltage",
        "fan" => "fan",
        "load" => "load",
        "frequency" => "clock",
        "throughput" => "storage",
        "level" => "power",
        _ => "other",
    };
    let v = value.and_then(|x| x.as_f64());
    let v = if group == "clock" { v.map(|x| x / 1000.0) } else { v };
    let unit = match group {
        "thermal" => "C",
        "voltage" => "V",
        "fan" => "rpm",
        "load" | "power" => "%",
        "clock" => "GHz",
        "storage" => "MB/s",
        _ => "",
    };
    let base = if path.is_empty() {
        slug(name)
    } else {
        format!("{}.{}", path.join("."), slug(name))
    };
    out.push(Metric {
        id: format!("lhm.{base}"),
        group: group.to_string(),
        name: name.to_string(),
        value: v,
        unit: unit.to_string(),
    });
}
