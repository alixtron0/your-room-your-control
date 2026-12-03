// bluetooth le rgb light discovery, persistent gatt daemon, screen ambilight & wave engine
// supports MELK-OA21 / ELK-BLEDOM (0xFFF0/0xFFF3, 7E..EF) and LEDDMX-03 (0xFFE0/0xFFE1, 7B..BF)

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::engine;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BleLight {
    pub mac: String,
    pub name: String,
    pub rssi: i16,
    pub family: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RgbSceneCfg {
    pub mode: String, // "manual", "ambilight", "thermal", "emerald_breathe", "blue_pulse", "cyber_wave", "aurora", "sunset", "midnight", "gaming_neon", "custom_wave"
    pub color_a: [u8; 3],
    pub color_b: [u8; 3],
    pub min_bright: u8,
    pub max_bright: u8,
    pub speed: u8,
    pub dual_zone: bool,
    pub sync_all: bool,
    pub sync_pc: bool,
    pub target_mac: String,
}

impl Default for RgbSceneCfg {
    fn default() -> Self {
        Self {
            mode: "manual".to_string(),
            color_a: [0, 255, 4],
            color_b: [0, 90, 255],
            min_bright: 15,
            max_bright: 100,
            speed: 55,
            dual_zone: true,
            sync_all: true,
            sync_pc: true,
            target_mac: String::new(),
        }
    }
}

struct Daemon {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

static KNOWN_LIGHTS: OnceLock<Mutex<Vec<BleLight>>> = OnceLock::new();
static SCENE_CFG: OnceLock<Mutex<RgbSceneCfg>> = OnceLock::new();
static ENGINE_STARTED: OnceLock<()> = OnceLock::new();
static DAEMON: OnceLock<Mutex<Option<Daemon>>> = OnceLock::new();

fn known_store() -> &'static Mutex<Vec<BleLight>> {
    KNOWN_LIGHTS.get_or_init(|| {
        let saved = crate::prefs::get().ble_lights;
        if !saved.is_empty() {
            return Mutex::new(saved);
        }
        Mutex::new(vec![
            BleLight {
                mac: "BE:28:91:00:6E:7C".to_string(),
                name: "MELK-OA21 7C".to_string(),
                rssi: -50,
                family: "melk".to_string(),
            },
            BleLight {
                mac: "41:42:CF:8F:B0:A7".to_string(),
                name: "LEDDMX-03-B0A7".to_string(),
                rssi: -40,
                family: "leddmx".to_string(),
            },
        ])
    })
}

fn scene_store() -> &'static Mutex<RgbSceneCfg> {
    SCENE_CFG.get_or_init(|| {
        let saved_mode = crate::prefs::get().rgb_mode;
        let mut cfg = RgbSceneCfg::default();
        if !saved_mode.is_empty() {
            cfg.mode = saved_mode;
        }
        Mutex::new(cfg)
    })
}

pub fn set_scene_cfg(cfg: RgbSceneCfg) {
    let m = cfg.mode.clone();
    match scene_store().lock() {
        Ok(mut g) => *g = cfg,
        Err(e) => *e.into_inner() = cfg,
    }
    crate::prefs::update(|p| p.rgb_mode = m);
}

pub fn get_scene_cfg() -> RgbSceneCfg {
    match scene_store().lock() {
        Ok(g) => g.clone(),
        Err(e) => e.into_inner().clone(),
    }
}

pub fn list_lights() -> Vec<BleLight> {
    match known_store().lock() {
        Ok(g) => g.clone(),
        Err(e) => e.into_inner().clone(),
    }
}

pub fn list_json() -> String {
    serde_json::to_string(&list_lights()).unwrap_or_else(|_| "[]".to_string())
}

pub fn scan_json(secs: u8) -> String {
    match scan_lights(secs) {
        Ok(list) => serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()),
        Err(_) => list_json(),
    }
}

pub fn detect_family(name: &str) -> &'static str {
    let low = name.to_lowercase();
    if low.contains("leddmx") || low.contains("dmx") || low.contains("triones") || low.contains("lotus") {
        "leddmx"
    } else if low.contains("melk") || low.contains("elk-") || low.contains("bledom") || low.contains("ledble") {
        "melk"
    } else {
        "unknown"
    }
}

fn bridge_exe() -> Result<PathBuf, String> {
    let dir = crate::prefs::state_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    let exe = dir.join("roomctl_ble_bridge_v3.exe");
    if exe.exists() {
        return Ok(exe);
    }
    let cs = dir.join("roomctl_ble_bridge_v3.cs");
    std::fs::write(&cs, BLE_BRIDGE_CS).map_err(|e| e.to_string())?;
    let csc = r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe";
    let mut cmd = Command::new(csc);
    cmd.args([
        "/nologo",
        &format!("/out:{}", exe.display()),
        r"/r:System.Drawing.dll",
        r"/r:System.Windows.Forms.dll",
        r"/r:C:\Windows\Microsoft.NET\Framework64\v4.0.30319\System.Runtime.dll",
        r"/r:C:\Windows\Microsoft.NET\Framework64\v4.0.30319\System.Runtime.InteropServices.WindowsRuntime.dll",
        r"/r:C:\Windows\System32\WinMetadata\Windows.Devices.winmd",
        r"/r:C:\Windows\System32\WinMetadata\Windows.Foundation.winmd",
        r"/r:C:\Windows\System32\WinMetadata\Windows.Storage.winmd",
        &cs.display().to_string(),
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| format!("csc: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ble bridge build failed: {}",
            String::from_utf8_lossy(&out.stdout)
        ));
    }
    Ok(exe)
}

fn daemon_cmd(line: &str) -> Result<String, String> {
    let lock = DAEMON.get_or_init(|| Mutex::new(None));
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if guard.is_none() {
        let exe = bridge_exe()?;
        let mut cmd = Command::new(exe);
        cmd.arg("daemon")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().map_err(|e| format!("ble daemon: {e}"))?;
        let stdin = child.stdin.take().ok_or("no daemon stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("no daemon stdout")?);
        *guard = Some(Daemon {
            _child: child,
            stdin,
            stdout,
        });
    }
    if let Some(d) = guard.as_mut() {
        if writeln!(d.stdin, "{line}").is_ok() && d.stdin.flush().is_ok() {
            let mut resp = String::new();
            if d.stdout.read_line(&mut resp).is_ok() && !resp.trim().is_empty() {
                return Ok(resp.trim().to_string());
            }
        }
    }
    // restart daemon once on broken pipe
    *guard = None;
    Err("ble daemon disconnected".to_string())
}

fn run_bridge(args: &[&str]) -> Result<String, String> {
    let exe = bridge_exe()?;
    let mut cmd = Command::new(exe);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| format!("ble bridge: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if !stdout.is_empty() { stdout } else { stderr })
    }
}

pub fn scan() {
    match scan_lights(6) {
        Ok(list) => {
            for l in list {
                println!("ble: {} ({}) rssi={} family={}", l.name, l.mac, l.rssi, l.family);
            }
        }
        Err(e) => println!("ble scan failed: {e}"),
    }
}

pub fn scan_lights(secs: u8) -> Result<Vec<BleLight>, String> {
    let sec_s = secs.clamp(2, 15).to_string();
    let out = run_bridge(&["scan", &sec_s])?;
    let mut found = Vec::new();
    for line in out.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() < 3 {
            continue;
        }
        let mac = parts[0].trim().to_string();
        let rssi = parts[1].trim().parse::<i16>().unwrap_or(-99);
        let name = parts[2].trim().to_string();
        let fam = detect_family(&name);
        if fam != "unknown" {
            found.push(BleLight {
                mac,
                name,
                rssi,
                family: fam.to_string(),
            });
        }
    }
    if !found.is_empty() {
        match known_store().lock() {
            Ok(mut g) => *g = found.clone(),
            Err(e) => *e.into_inner() = found.clone(),
        }
        let save = found.clone();
        crate::prefs::update(|p| p.ble_lights = save);
    }
    Ok(list_lights())
}

fn target_uuids(family: &str) -> (&'static str, &'static str) {
    match family {
        "leddmx" => (
            "0000ffe0-0000-1000-8000-00805f9b34fb",
            "0000ffe1-0000-1000-8000-00805f9b34fb",
        ),
        _ => (
            "0000fff0-0000-1000-8000-00805f9b34fb",
            "0000fff3-0000-1000-8000-00805f9b34fb",
        ),
    }
}

fn hex_str(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn send_packet(mac: &str, family: &str, packet: &[u8]) -> Result<(), String> {
    let (svc, chr) = target_uuids(family);
    let hex = hex_str(packet);
    let line = format!("write {mac} {svc} {chr} {hex}");
    let res = daemon_cmd(&line).or_else(|_| run_bridge(&["write", mac, svc, chr, &hex]))?;
    if res.contains("OK") {
        Ok(())
    } else {
        Err(res)
    }
}

pub fn set_power(mac: &str, family: &str, on: bool) -> Result<(), String> {
    if !on {
        let mut cfg = get_scene_cfg();
        cfg.mode = "manual".to_string();
        set_scene_cfg(cfg);
    }
    let pkt: [u8; 9] = match family {
        "leddmx" => {
            if on {
                [0x7B, 0xFF, 0x04, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xBF]
            } else {
                [0x7B, 0xFF, 0x04, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xBF]
            }
        }
        _ => {
            if on {
                [0x7E, 0x04, 0x04, 0xF0, 0x00, 0x01, 0xFF, 0x00, 0xEF]
            } else {
                [0x7E, 0x04, 0x04, 0x00, 0x00, 0x00, 0xFF, 0x00, 0xEF]
            }
        }
    };
    send_packet(mac, family, &pkt)
}

pub fn set_rgb(mac: &str, family: &str, r: u8, g: u8, b: u8) -> Result<(), String> {
    let pkt: [u8; 9] = match family {
        "leddmx" => [0x7B, 0xFF, 0x07, r, g, b, 0x00, 0xFF, 0xBF],
        _ => [0x7E, 0x07, 0x05, 0x03, r, g, b, 0x10, 0xEF],
    };
    send_packet(mac, family, &pkt)
}

pub fn set_brightness(mac: &str, family: &str, pct: u8) -> Result<(), String> {
    let p = pct.min(100);
    let pkt: [u8; 9] = match family {
        "leddmx" => {
            let scaled = ((p as u16 * 32) / 100) as u8;
            [0x7B, 0xFF, 0x01, scaled, 0x20, 0x00, 0xFF, 0xFF, 0xBF]
        }
        _ => [0x7E, 0x04, 0x01, p, 0xFF, 0xFF, 0xFF, 0x00, 0xEF],
    };
    send_packet(mac, family, &pkt)
}

pub fn set_effect(mac: &str, family: &str, effect: &str, speed: u8) -> Result<(), String> {
    let mut cfg = get_scene_cfg();
    cfg.mode = "manual".to_string();
    set_scene_cfg(cfg);
    let sp = speed.min(100);
    match family {
        "leddmx" => {
            let code: u8 = match effect {
                "rainbow" => 0x00,
                "jump7" => 0x08,
                "green_fade" => 0x02,
                "blue_fade" => 0x03,
                "cyan_fade" => 0x05,
                "strobe" => 0x10,
                _ => 0x00,
            };
            send_packet(mac, family, &[0x7B, 0xFF, 0x03, code, 0xFF, 0xFF, 0xFF, 0xFF, 0xBF])?;
            let _ = send_packet(mac, family, &[0x7B, 0xFF, 0x02, sp, 0xFF, 0xFF, 0xFF, 0xFF, 0xBF]);
            Ok(())
        }
        _ => {
            let code: u8 = match effect {
                "rainbow" => 0x89,
                "jump7" => 0x87,
                "green_fade" => 0x8B,
                "blue_fade" => 0x8C,
                "cyan_fade" => 0x8E,
                "strobe" => 0x95,
                _ => 0x89,
            };
            send_packet(mac, family, &[0x7E, 0x05, 0x03, code, 0x03, 0xFF, 0xFF, 0x00, 0xEF])?;
            let _ = send_packet(mac, family, &[0x7E, 0x04, 0x02, sp, 0xFF, 0xFF, 0xFF, 0x00, 0xEF]);
            Ok(())
        }
    }
}

fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let k = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * k).round() as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * k).round() as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * k).round() as u8,
    ]
}

fn scale_bright(c: [u8; 3], pct: f32) -> [u8; 3] {
    let s = (pct / 100.0).clamp(0.02, 1.0);
    [
        (c[0] as f32 * s).round() as u8,
        (c[1] as f32 * s).round() as u8,
        (c[2] as f32 * s).round() as u8,
    ]
}

fn sample_screen_zones() -> Option<([u8; 3], [u8; 3])> {
    let line = daemon_cmd("screen").ok()?;
    let nums: Vec<u8> = line
        .split(',')
        .filter_map(|s| s.trim().parse::<u8>().ok())
        .collect();
    if nums.len() >= 6 {
        Some(([nums[0], nums[1], nums[2]], [nums[3], nums[4], nums[5]]))
    } else {
        None
    }
}

// continuous low-latency RGB animation, low/high light wave & live screen ambilight loop
pub fn start_rgb_engine(eng: Arc<engine::Engine>) {
    ENGINE_STARTED.get_or_init(|| {
        std::thread::spawn(move || {
            let mut phase: f32 = 0.0;
            let mut smooth_l = [0u8, 200u8, 120u8];
            let mut smooth_r = [0u8, 180u8, 255u8];
            loop {
                let cfg = get_scene_cfg();
                if cfg.mode == "manual" || cfg.mode == "off" {
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                let lights: Vec<BleLight> = if cfg.sync_all {
                    list_lights()
                } else {
                    list_lights()
                        .into_iter()
                        .filter(|l| l.mac == cfg.target_mac)
                        .collect()
                };
                if lights.is_empty() {
                    std::thread::sleep(Duration::from_millis(400));
                    continue;
                }

                let step_rate = 0.04 + (cfg.speed as f32 / 100.0) * 0.24;
                phase = (phase + step_rate) % (std::f32::consts::PI * 2.0);
                let lo = cfg.min_bright.min(cfg.max_bright) as f32;
                let hi = cfg.max_bright.max(cfg.min_bright).max(5) as f32;

                let (c1, c2) = match cfg.mode.as_str() {
                    "ambilight" => {
                        if let Some((l, r)) = sample_screen_zones() {
                            smooth_l = lerp_rgb(smooth_l, l, 0.45);
                            smooth_r = lerp_rgb(smooth_r, r, 0.45);
                        }
                        (scale_bright(smooth_l, hi), scale_bright(smooth_r, hi))
                    }
                    "thermal" => {
                        let snap = eng.monitor_snapshot();
                        let t = snap.cpu_temp.unwrap_or(50.0);
                        let col = if t < 48.0 {
                            [0, 80, 255]
                        } else if t < 65.0 {
                            lerp_rgb([0, 80, 255], [0, 255, 4], (t - 48.0) / 17.0)
                        } else if t < 80.0 {
                            lerp_rgb([0, 255, 4], [255, 150, 0], (t - 65.0) / 15.0)
                        } else {
                            lerp_rgb([255, 150, 0], [255, 0, 0], ((t - 80.0) / 15.0).min(1.0))
                        };
                        let wave = lo + (hi - lo) * (0.5 + 0.5 * phase.sin());
                        (scale_bright(col, hi), scale_bright(col, wave))
                    }
                    "emerald_breathe" => {
                        let w1 = lo + (hi - lo) * (0.5 + 0.5 * phase.sin());
                        let w2 = lo + (hi - lo) * (0.5 + 0.5 * (phase + if cfg.dual_zone { 2.2 } else { 0.0 }).sin());
                        (scale_bright([0, 255, 4], w1), scale_bright([0, 230, 0], w2))
                    }
                    "blue_pulse" => {
                        let w1 = lo + (hi - lo) * (0.5 + 0.5 * phase.sin());
                        let w2 = lo + (hi - lo) * (0.5 + 0.5 * (phase + if cfg.dual_zone { 2.2 } else { 0.0 }).sin());
                        (scale_bright([0, 90, 255], w1), scale_bright([0, 30, 255], w2))
                    }
                    "cyber_wave" => {
                        let t1 = 0.5 + 0.5 * phase.sin();
                        let t2 = 0.5 + 0.5 * (phase + if cfg.dual_zone { std::f32::consts::PI } else { 0.0 }).sin();
                        (
                            scale_bright(lerp_rgb([0, 255, 4], [0, 70, 255], t1), hi),
                            scale_bright(lerp_rgb([0, 255, 4], [0, 70, 255], t2), hi),
                        )
                    }
                    "aurora" => {
                        let t1 = 0.5 + 0.5 * phase.sin();
                        let t2 = 0.5 + 0.5 * (phase + 1.8).cos();
                        let a = lerp_rgb([0, 255, 4], [0, 180, 255], t1);
                        let b = lerp_rgb([0, 70, 255], [0, 255, 8], t2);
                        (scale_bright(a, hi), scale_bright(b, lo + (hi - lo) * 0.7))
                    }
                    "sunset" => {
                        let t1 = 0.5 + 0.5 * phase.sin();
                        let a = lerp_rgb([255, 45, 0], [255, 160, 0], t1);
                        let b = lerp_rgb([255, 160, 0], [220, 15, 0], t1);
                        (scale_bright(a, hi), scale_bright(b, lo + (hi - lo) * 0.65))
                    }
                    "midnight" => {
                        let w = lo + (hi - lo) * (0.5 + 0.5 * phase.sin());
                        (scale_bright([0, 35, 220], w.min(45.0)), scale_bright([0, 180, 0], w.min(40.0)))
                    }
                    "gaming_neon" => {
                        let pulse = if phase.sin() >= 0.0 { 1.0 } else { 0.0 };
                        let a = lerp_rgb([0, 255, 4], [0, 80, 255], pulse);
                        let b = lerp_rgb([0, 80, 255], [0, 255, 4], pulse);
                        (scale_bright(a, hi), scale_bright(b, hi))
                    }
                    _ => {
                        // custom_wave: user-controlled Color A (low light) -> Color B (high light)
                        let w1 = 0.5 + 0.5 * phase.sin();
                        let w2 = 0.5 + 0.5 * (phase + if cfg.dual_zone { std::f32::consts::PI } else { 0.0 }).sin();
                        let b1 = lo + (hi - lo) * w1;
                        let b2 = lo + (hi - lo) * w2;
                        (
                            scale_bright(lerp_rgb(cfg.color_a, cfg.color_b, w1), b1),
                            scale_bright(lerp_rgb(cfg.color_a, cfg.color_b, w2), b2),
                        )
                    }
                };

                for (idx, light) in lights.iter().enumerate() {
                    let c = if idx % 2 == 0 { c1 } else { c2 };
                    let _ = set_rgb(&light.mac, &light.family, c[0], c[1], c[2]);
                }
                if cfg.sync_pc {
                    let _ = crate::pcrgb::set_all_rgb(c1[0], c1[1], c1[2]);
                }

                let sleep_ms = if cfg.mode == "ambilight" { 130 } else { 180 };
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
        });
    });
}

const BLE_BRIDGE_CS: &str = r#"using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Drawing;
using System.Globalization;
using System.Linq;
using System.Threading;
using System.Windows.Forms;
using Windows.Devices.Bluetooth;
using Windows.Devices.Bluetooth.Advertisement;
using Windows.Devices.Bluetooth.GenericAttributeProfile;
using Windows.Foundation;
using Windows.Storage.Streams;

class Program {
    static Dictionary<string, GattCharacteristic> charCache = new Dictionary<string, GattCharacteristic>();
    static Dictionary<string, BluetoothLEDevice> devCache = new Dictionary<string, BluetoothLEDevice>();

    static T Sync<T>(IAsyncOperation<T> op, int ms = 6000) {
        var ev = new ManualResetEventSlim(false);
        op.Completed = (info, status) => ev.Set();
        if (!ev.Wait(ms)) throw new TimeoutException("ble timeout");
        return op.GetResults();
    }

    static ulong ParseMac(string mac) {
        return ulong.Parse(mac.Replace(":", "").Replace("-", ""), NumberStyles.HexNumber);
    }

    static byte[] ParseHex(string hex) {
        int n = hex.Length / 2;
        byte[] b = new byte[n];
        for (int i = 0; i < n; i++) b[i] = Convert.ToByte(hex.Substring(i * 2, 2), 16);
        return b;
    }

    static GattCharacteristic GetChar(string mac, string svcStr, string chrStr) {
        string key = mac + "|" + svcStr + "|" + chrStr;
        if (charCache.ContainsKey(key)) return charCache[key];
        ulong addr = ParseMac(mac);
        Guid svcId = Guid.Parse(svcStr);
        Guid chrId = Guid.Parse(chrStr);
        BluetoothLEDevice dev;
        if (!devCache.TryGetValue(mac, out dev) || dev == null) {
            dev = Sync(BluetoothLEDevice.FromBluetoothAddressAsync(addr));
            if (dev == null) throw new Exception("device not found");
            devCache[mac] = dev;
        }
        var svcs = Sync(dev.GetGattServicesForUuidAsync(svcId, BluetoothCacheMode.Cached));
        if (svcs.Status != GattCommunicationStatus.Success || svcs.Services.Count == 0) {
            svcs = Sync(dev.GetGattServicesForUuidAsync(svcId, BluetoothCacheMode.Uncached));
        }
        if (svcs.Status != GattCommunicationStatus.Success || svcs.Services.Count == 0) {
            throw new Exception("service " + svcs.Status);
        }
        var svc = svcs.Services[0];
        try { Sync(svc.OpenAsync(GattSharingMode.SharedReadAndWrite)); } catch {}
        GattCharacteristic found = null;
        try {
            var chs = Sync(svc.GetCharacteristicsForUuidAsync(chrId, BluetoothCacheMode.Cached));
            if (chs.Status != GattCommunicationStatus.Success || chs.Characteristics.Count == 0) {
                chs = Sync(svc.GetCharacteristicsForUuidAsync(chrId, BluetoothCacheMode.Uncached));
            }
            if (chs.Status == GattCommunicationStatus.Success && chs.Characteristics.Count > 0) found = chs.Characteristics[0];
        } catch {}
        if (found == null) {
            var all = Sync(svc.GetCharacteristicsAsync(BluetoothCacheMode.Uncached));
            foreach (var c in all.Characteristics) {
                if (c.CharacteristicProperties.HasFlag(GattCharacteristicProperties.WriteWithoutResponse) ||
                    c.CharacteristicProperties.HasFlag(GattCharacteristicProperties.Write)) {
                    found = c; break;
                }
            }
        }
        if (found == null) throw new Exception("writable char not found");
        charCache[key] = found;
        return found;
    }

    static void DropCache(string mac, string key) {
        charCache.Remove(key);
        BluetoothLEDevice d;
        if (devCache.TryGetValue(mac, out d)) {
            try { d.Dispose(); } catch {}
            devCache.Remove(mac);
        }
    }

    static string DoWrite(string mac, string svcStr, string chrStr, string hex) {
        string key = mac + "|" + svcStr + "|" + chrStr;
        try {
            var chr = GetChar(mac, svcStr, chrStr);
            var dw = new DataWriter();
            dw.WriteBytes(ParseHex(hex));
            var buf = dw.DetachBuffer();
            var opt = chr.CharacteristicProperties.HasFlag(GattCharacteristicProperties.WriteWithoutResponse)
                ? GattWriteOption.WriteWithoutResponse : GattWriteOption.WriteWithResponse;
            var st = Sync(chr.WriteValueAsync(buf, opt), 4000);
            if (st == GattCommunicationStatus.Success) return "OK";
            DropCache(mac, key);
            return "ERR write " + st;
        } catch (Exception ex) {
            DropCache(mac, key);
            return "ERR " + ex.Message;
        }
    }

    static int[] BoostSat(double r, double g, double b) {
        double max = Math.Max(r, Math.Max(g, b));
        double min = Math.Min(r, Math.Min(g, b));
        double mid = (max + min) * 0.5;
        double sat = 1.65;
        int rr = Math.Max(0, Math.Min(255, (int)Math.Round(mid + (r - mid) * sat)));
        int gg = Math.Max(0, Math.Min(255, (int)Math.Round(mid + (g - mid) * sat)));
        int bb = Math.Max(0, Math.Min(255, (int)Math.Round(mid + (b - mid) * sat)));
        return new[] { rr, gg, bb };
    }

    static string SampleScreen() {
        try {
            var b = Screen.PrimaryScreen.Bounds;
            using (var full = new Bitmap(b.Width, b.Height))
            using (var g = Graphics.FromImage(full)) {
                g.CopyFromScreen(b.X, b.Y, 0, 0, b.Size);
                using (var small = new Bitmap(full, new Size(16, 9))) {
                    double lr = 0, lg = 0, lb = 0, rr = 0, rg = 0, rb = 0;
                    int lc = 0, rc = 0;
                    for (int y = 0; y < 9; y++) {
                        for (int x = 0; x < 16; x++) {
                            var px = small.GetPixel(x, y);
                            if (x < 8) { lr += px.R; lg += px.G; lb += px.B; lc++; }
                            else { rr += px.R; rg += px.G; rb += px.B; rc++; }
                        }
                    }
                    var L = BoostSat(lr / lc, lg / lc, lb / lc);
                    var R = BoostSat(rr / rc, rg / rc, rb / rc);
                    return string.Format("{0},{1},{2},{3},{4},{5}", L[0], L[1], L[2], R[0], R[1], R[2]);
                }
            }
        } catch {
            return "0,220,140,0,180,255";
        }
    }

    static int Main(string[] args) {
        if (args.Length == 0) { Console.WriteLine("ERR no args"); return 1; }
        try {
            if (args[0] == "daemon") {
                string line;
                while ((line = Console.ReadLine()) != null) {
                    var p = line.Trim().Split(' ');
                    if (p.Length == 0) continue;
                    if (p[0] == "screen") {
                        Console.WriteLine(SampleScreen());
                    } else if (p[0] == "write" && p.Length >= 5) {
                        Console.WriteLine(DoWrite(p[1], p[2], p[3], p[4]));
                    } else {
                        Console.WriteLine("ERR bad cmd");
                    }
                }
                return 0;
            }
            if (args[0] == "scan") {
                int secs = args.Length > 1 ? int.Parse(args[1]) : 5;
                var map = new ConcurrentDictionary<ulong, Tuple<string, short, string>>();
                var w = new BluetoothLEAdvertisementWatcher();
                w.ScanningMode = BluetoothLEScanningMode.Active;
                w.Received += (s, a) => {
                    string mac = string.Join(":", Enumerable.Range(0, 6).Select(i => ((a.BluetoothAddress >> (40 - i * 8)) & 0xFF).ToString("X2")));
                    string name = a.Advertisement.LocalName ?? "";
                    map.AddOrUpdate(a.BluetoothAddress,
                        _ => Tuple.Create(mac, a.RawSignalStrengthInDBm, name),
                        (_, old) => Tuple.Create(mac, a.RawSignalStrengthInDBm, string.IsNullOrEmpty(name) ? old.Item3 : name));
                };
                w.Start();
                Thread.Sleep(secs * 1000);
                w.Stop();
                foreach (var x in map.Values.OrderByDescending(v => v.Item2)) {
                    Console.WriteLine(x.Item1 + "|" + x.Item2 + "|" + x.Item3);
                }
                return 0;
            }
            if (args[0] == "write" && args.Length >= 5) {
                var r = DoWrite(args[1], args[2], args[3], args[4]);
                Console.WriteLine(r);
                return r == "OK" ? 0 : 1;
            }
            Console.WriteLine("ERR unknown cmd");
            return 1;
        } catch (Exception ex) {
            Console.WriteLine("ERR " + ex.Message);
            return 1;
        }
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_ble_rgb_families() {
        assert_eq!(detect_family("LEDDMX-03-B0A7"), "leddmx");
        assert_eq!(detect_family("MELK-OA21   7C"), "melk");
        assert_eq!(detect_family("iPhone"), "unknown");
    }
}
