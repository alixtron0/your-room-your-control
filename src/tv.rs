// samsung smart tv (orsay f-series) control:
// upnp dlna (didl-lite) on :7676, tcp remote on :55000, wol, live pc screen stream via ffmpeg, 1080p html templates

use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;

use crate::{engine, session};

pub const DEFAULT_IP: &str = "192.168.100.35";
pub const DEFAULT_MAC: &str = "78:ab:bb:a2:d3:91";
const UPNP_PORT: u16 = 7676;
const REMOTE_PORT: u16 = 55000;
const CAST_PORT: u16 = 18765;
pub const DISPLAY_PORT: u16 = 18766;

struct DisplayState {
    rev: u64,
    mode: String,
    banner: String,
    custom_html: String,
    media_mime: String,
    media_bytes: Vec<u8>,
}

static DISPLAY: OnceLock<Mutex<DisplayState>> = OnceLock::new();
static DISPLAY_STARTED: OnceLock<()> = OnceLock::new();
static STREAM_QUALITY: OnceLock<Mutex<String>> = OnceLock::new();
static NOW_PLAYING: OnceLock<Mutex<(String, String, String)>> = OnceLock::new();

fn now_playing_state() -> &'static Mutex<(String, String, String)> {
    NOW_PLAYING.get_or_init(|| Mutex::new(("idle".to_string(), String::new(), String::new())))
}

fn poll_windows_now_playing() -> Option<(String, String, String)> {
    let script = "Add-Type -AssemblyName System.Runtime.WindowsRuntime; \
        $asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.IsGenericMethod -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -like 'IAsyncOperation*' })[0]; \
        function Await($op, $t) { $task = $asTask.MakeGenericMethod($t).Invoke($null, @($op)); $task.Wait(-1) | Out-Null; $task.Result }; \
        [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager,Windows.Media.Control,ContentType=WindowsRuntime] | Out-Null; \
        $mgr = Await ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager]::RequestAsync()) ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager]); \
        $s = $mgr.GetCurrentSession(); \
        if ($s) { $p = Await ($s.TryGetMediaPropertiesAsync()) ([Windows.Media.Control.GlobalSystemMediaTransportControlsSessionMediaProperties]); $i = $s.GetPlaybackInfo(); [Console]::Out.Write($i.PlaybackStatus.ToString() + '|' + $p.Title + '|' + $p.Artist) } else { [Console]::Out.Write('idle||') }";
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-Command", script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let mut parts = txt.splitn(3, '|');
    let st = parts.next().unwrap_or("idle").to_lowercase();
    let title = parts.next().unwrap_or("").trim().to_string();
    let artist = parts.next().unwrap_or("").trim().to_string();
    Some((st, title, artist))
}

fn display_state() -> &'static Mutex<DisplayState> {
    DISPLAY.get_or_init(|| {
        let saved = crate::prefs::get();
        let mode = if saved.tv_mode.is_empty() { "mission".to_string() } else { saved.tv_mode };
        Mutex::new(DisplayState {
            rev: 1,
            mode,
            banner: saved.tv_banner,
            custom_html: saved.tv_custom_html,
            media_mime: "image/jpeg".to_string(),
            media_bytes: Vec::new(),
        })
    })
}

pub fn set_stream_quality(q: &str) {
    let norm = match q {
        "720p60" | "1080p30" | "1080p60" => q,
        _ => "1080p30",
    };
    let lock = STREAM_QUALITY.get_or_init(|| Mutex::new(crate::prefs::get().tv_quality));
    match lock.lock() {
        Ok(mut g) => *g = norm.to_string(),
        Err(e) => *e.into_inner() = norm.to_string(),
    }
    let val = norm.to_string();
    crate::prefs::update(|p| p.tv_quality = val);
}

fn current_stream_quality() -> String {
    let lock = STREAM_QUALITY.get_or_init(|| Mutex::new(crate::prefs::get().tv_quality));
    match lock.lock() {
        Ok(g) => g.clone(),
        Err(e) => e.into_inner().clone(),
    }
}

pub fn set_display_banner(text: String) {
    let clean = text.trim().to_string();
    let mut g = match display_state().lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    g.banner = clean.clone();
    g.rev += 1;
    crate::prefs::update(|p| p.tv_banner = clean);
}

pub fn display_url(tv_ip: &str) -> String {
    let ip = if tv_ip.trim().is_empty() { DEFAULT_IP } else { tv_ip.trim() };
    format!("http://{}:{DISPLAY_PORT}", local_ip_for(ip))
}

pub fn set_display_mode(mode: &str) {
    let mut g = match display_state().lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    g.mode = mode.to_string();
    g.rev += 1;
    let m = mode.to_string();
    crate::prefs::update(|p| p.tv_mode = m);
}

pub fn set_display_html(html: String) {
    let mut g = match display_state().lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    g.custom_html = html.clone();
    g.mode = "custom".to_string();
    g.rev += 1;
    crate::prefs::update(|p| {
        p.tv_custom_html = html;
        p.tv_mode = "custom".to_string();
    });
}

pub fn set_display_media(filename: &str, bytes: Vec<u8>) {
    let ext = filename.rsplit('.').next().unwrap_or("jpg").to_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    let mut g = match display_state().lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    g.media_mime = mime.to_string();
    g.media_bytes = bytes;
    g.mode = "media".to_string();
    g.rev += 1;
}

pub fn start_display_server(eng: Arc<engine::Engine>) {
    DISPLAY_STARTED.get_or_init(|| {
        std::thread::spawn(|| loop {
            if let Some(np) = poll_windows_now_playing() {
                match now_playing_state().lock() {
                    Ok(mut g) => *g = np,
                    Err(e) => *e.into_inner() = np,
                }
            }
            std::thread::sleep(Duration::from_secs(3));
        });
        std::thread::spawn(move || {
            let Ok(listener) = TcpListener::bind(("0.0.0.0", DISPLAY_PORT)) else {
                return;
            };
            for stream in listener.incoming().flatten() {
                let e = eng.clone();
                std::thread::spawn(move || handle_display_req(stream, &e));
            }
        });
    });
}

fn handle_display_req(mut s: TcpStream, eng: &engine::Engine) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 2048];
    let n = s.read(&mut buf).unwrap_or(0);
    if n == 0 {
        return;
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let line = req.lines().next().unwrap_or("");
    let raw_path = line.split_whitespace().nth(1).unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    match path {
        "/" | "/tv" => {
            let (rev, init_mode) = match display_state().lock() {
                Ok(g) => (g.rev, g.mode.clone()),
                Err(e) => {
                    let g = e.into_inner();
                    (g.rev, g.mode.clone())
                }
            };
            let page = TV_PAGE
                .replace("var mode = 'mission', lastRev = 0", &format!("var mode = '{init_mode}', lastRev = {rev}"));
            send_http(&mut s, "text/html; charset=utf-8", page.as_bytes());
        }
        "/state" => {
            let snap = eng.poll(false);
            let data = engine::data_map(&snap, session::latest());
            let mut map = serde_json::Map::new();
            for (k, v) in data {
                map.insert(k, serde_json::Value::String(v));
            }
            enrich_state_from_monitor(&mut map, eng);
            let (rev, mode, banner) = match display_state().lock() {
                Ok(g) => (g.rev, g.mode.clone(), g.banner.clone()),
                Err(e) => {
                    let g = e.into_inner();
                    (g.rev, g.mode.clone(), g.banner.clone())
                }
            };
            map.insert("rev".to_string(), serde_json::Value::from(rev));
            map.insert("mode".to_string(), serde_json::Value::String(mode));
            map.insert("banner".to_string(), serde_json::Value::String(banner));
            let (ms, mt, ma) = match now_playing_state().lock() {
                Ok(g) => g.clone(),
                Err(e) => e.into_inner().clone(),
            };
            map.insert("music_status".to_string(), serde_json::Value::String(ms));
            map.insert("music_title".to_string(), serde_json::Value::String(mt));
            map.insert("music_artist".to_string(), serde_json::Value::String(ma));
            let body = serde_json::Value::Object(map).to_string();
            send_http(&mut s, "application/json", body.as_bytes());
        }
        "/media" => {
            let (mime, bytes) = match display_state().lock() {
                Ok(g) => (g.media_mime.clone(), g.media_bytes.clone()),
                Err(e) => {
                    let g = e.into_inner();
                    (g.media_mime.clone(), g.media_bytes.clone())
                }
            };
            send_http(&mut s, &mime, &bytes);
        }
        "/custom" => {
            let snap = eng.monitor_snapshot();
            let data = engine::data_map(&snap, session::latest());
            let mut html = match display_state().lock() {
                Ok(g) => g.custom_html.clone(),
                Err(e) => e.into_inner().custom_html.clone(),
            };
            for (k, v) in data {
                html = html.replace(&format!("{{{{{}}}}}", k), &v);
            }
            send_http(&mut s, "text/html; charset=utf-8", html.as_bytes());
        }
        "/screen.jpg" => {
            if let Ok(jpg) = capture_desktop_jpeg() {
                send_http(&mut s, "image/jpeg", &jpg);
            } else {
                send_http(&mut s, "text/plain", b"capture failed");
            }
        }
        _ => {
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    }
}

fn enrich_state_from_monitor(map: &mut serde_json::Map<String, serde_json::Value>, eng: &engine::Engine) {
    let mut cpu_clock = "-".to_string();
    let mut cpu_power = "-".to_string();
    let mut gpu_power = "-".to_string();
    let mut gpu_fan = "-".to_string();
    let mut gpu_vram = "-".to_string();
    let mut gpu_clock = "-".to_string();
    let mut procs = "-".to_string();
    let mut uptime = "-".to_string();
    let mut peak_temp = "-".to_string();
    let mut peak_val: f64 = -1.0;

    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&eng.monitor_json()) {
        if let Some(arr) = v.get("metrics").and_then(|m| m.as_array()) {
            let mut vram_used: Option<f64> = None;
            let mut vram_tot: Option<f64> = None;
            for item in arr {
                let id = item.get("id").and_then(|x| x.as_str()).unwrap_or("");
                let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("");
                let unit = item.get("unit").and_then(|x| x.as_str()).unwrap_or("");
                let Some(val) = item.get("value").and_then(|x| x.as_f64()) else { continue };
                let low = name.to_lowercase();

                if unit == "C" && val > peak_val && val < 150.0 {
                    peak_val = val;
                    peak_temp = format!("{:.0}°C ({})", val, name);
                }
                if id == "sys.procs" {
                    procs = format!("{:.0}", val);
                } else if id == "sys.uptime" {
                    let mins = val as u64;
                    uptime = format!("{}h {}m", mins / 60, mins % 60);
                } else if id == "gpu.power" || (low.contains("gpu") && unit == "W") {
                    gpu_power = format!("{:.0}W", val);
                } else if id == "gpu.fan" || (low.contains("gpu") && low.contains("fan")) {
                    gpu_fan = format!("{:.0}%", val);
                } else if id == "gpu.mem_used" {
                    vram_used = Some(val);
                } else if id == "gpu.mem_total" {
                    vram_tot = Some(val);
                } else if id == "gpu.clock" || (low.contains("gpu") && low.contains("clock")) {
                    gpu_clock = format!("{:.0} MHz", val);
                } else if low.contains("cpu") && low.contains("power") && unit == "W" {
                    cpu_power = format!("{:.0}W", val);
                } else if low.contains("cpu") && low.contains("clock") && val > 500.0 {
                    cpu_clock = format!("{:.2} GHz", val / 1000.0);
                }
            }
            if let (Some(u), Some(t)) = (vram_used, vram_tot) {
                if t > 0.0 {
                    gpu_vram = format!("{:.1} / {:.1} GB", u / 1024.0, t / 1024.0);
                }
            }
        }
    }

    let (pc_time, pc_date) = pc_local_clock();
    for (k, val) in [
        ("cpu_clock", cpu_clock),
        ("cpu_power", cpu_power),
        ("gpu_power", gpu_power),
        ("gpu_fan", gpu_fan),
        ("gpu_vram", gpu_vram),
        ("gpu_clock", gpu_clock),
        ("procs", procs),
        ("uptime", uptime),
        ("peak_temp", peak_temp),
        ("cooler_scene", eng.scene_name()),
        ("pc_time", pc_time),
        ("pc_date", pc_date),
    ] {
        map.insert(k.to_string(), serde_json::Value::String(val));
    }
}

#[cfg(windows)]
fn pc_local_clock() -> (String, String) {
    #[repr(C)]
    struct SystemTime {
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
        fn GetLocalTime(st: *mut SystemTime);
    }
    let mut st = SystemTime { year: 0, month: 0, dow: 0, day: 0, hour: 0, min: 0, sec: 0, ms: 0 };
    unsafe { GetLocalTime(&mut st) };
    let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let dn = days.get(st.dow as usize).copied().unwrap_or("");
    let mn = months.get(st.month.saturating_sub(1) as usize).copied().unwrap_or("");
    (
        format!("{:02}:{:02}", st.hour, st.min),
        format!("{dn}, {mn} {:02}, {}", st.day, st.year),
    )
}

#[cfg(not(windows))]
fn pc_local_clock() -> (String, String) {
    ("00:00".to_string(), String::new())
}

fn send_http(s: &mut TcpStream, ctype: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

fn capture_desktop_jpeg() -> Result<Vec<u8>, String> {
    let mut ff = Command::new("ffmpeg");
    ff.args([
        "-f", "gdigrab",
        "-i", "desktop",
        "-vframes", "1",
        "-vf", "scale=1280:720",
        "-q:v", "6",
        "-f", "image2pipe",
        "-vcodec", "mjpeg",
        "pipe:1",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        ff.creation_flags(0x0800_0000);
    }
    let out = ff.output().map_err(|e| e.to_string())?;
    if out.stdout.len() > 100 {
        Ok(out.stdout)
    } else {
        Err("empty capture".to_string())
    }
}

// 2013 samsung smart tv browser compatible (ES5 + no CSS grid) live 1080p room display
const TV_PAGE: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>roomctl TV</title>
<style>
  * { box-sizing: border-box; cursor: none !important; outline: none !important; }
  html, body { margin: 0; padding: 0; width: 100%; height: 100%; overflow: hidden; background: #05080f; color: #eef6ff; font-family: Arial, Helvetica, sans-serif; cursor: none !important; }
  #bg, #hud, .layer, img, iframe { cursor: none !important; }
  #bg { position: fixed; left: 0; top: 0; width: 100%; height: 100%; z-index: 0; }
  .layer { position: fixed; left: 0; top: 0; width: 100%; height: 100%; z-index: 2; padding: 40px 56px; }
  .hidden { display: none !important; }
  .top { width: 100%; overflow: hidden; margin-bottom: 24px; }
  .brand { font-size: 24px; font-weight: bold; color: #38e8ff; letter-spacing: 3px; }
  .sub { font-size: 18px; color: #8ea3b8; margin-top: 6px; font-family: monospace; }
  .clk { float: right; font-size: 88px; font-weight: bold; font-family: monospace; line-height: 0.95; color: #f8fbff; text-shadow: 0 6px 28px rgba(56,232,255,0.22); }
  .date-sm { font-size: 16px; color: #7dd3fc; text-align: right; font-family: monospace; letter-spacing: 2px; margin-top: 6px; }
  .cards { width: 100%; margin-top: 18px; font-size: 0; }
  .card { display: inline-block; vertical-align: top; width: 23.5%; margin-right: 2%; background: rgba(11,18,30,0.82); border: 1px solid rgba(125,211,252,0.22); border-radius: 20px; padding: 24px 26px; font-size: 16px; }
  .card.last { margin-right: 0; }
  .k { font-size: 14px; color: #8ea3b8; letter-spacing: 2px; font-weight: bold; }
  .v { font-size: 64px; font-weight: bold; font-family: monospace; margin: 12px 0 8px; line-height: 1; }
  .s { font-size: 17px; color: #9eb5ca; font-family: monospace; }
  .pbar { width: 100%; height: 7px; background: rgba(255,255,255,0.08); border-radius: 6px; margin-top: 12px; overflow: hidden; }
  .pfill { height: 100%; width: 0%; border-radius: 6px; }
  .row2 { width: 100%; margin-top: 22px; font-size: 0; }
  .agbox { display: inline-block; vertical-align: top; width: 58%; margin-right: 2%; background: rgba(8,18,24,0.84); border: 1px solid rgba(34,255,136,0.32); border-radius: 20px; padding: 22px 28px; font-size: 16px; height: 210px; overflow: hidden; }
  .graphbox { display: inline-block; vertical-align: top; width: 40%; background: rgba(8,18,24,0.84); border: 1px solid rgba(56,232,255,0.28); border-radius: 20px; padding: 18px 22px; font-size: 16px; height: 210px; }
  .agp { font-size: 19px; color: #e2f8f0; margin-top: 8px; line-height: 1.32; max-height: 54px; overflow: hidden; }
  .agr { font-size: 17px; color: #7dd3fc; margin-top: 8px; padding-top: 8px; border-top: 1px solid rgba(255,255,255,0.1); line-height: 1.35; max-height: 76px; overflow: hidden; }
  .strip { margin-top: 18px; background: rgba(7,16,22,0.82); border: 1px solid rgba(56,232,255,0.22); border-radius: 14px; padding: 12px 22px; font-size: 17px; font-family: monospace; color: #a7d8cf; }
  .music-pill { display: inline-block; margin-top: 8px; background: rgba(16,185,129,0.16); border: 1px solid rgba(34,255,136,0.45); border-radius: 999px; padding: 5px 16px; font-size: 16px; font-family: monospace; color: #6ee7b7; }
  .aghero { margin-top: 16px; background: rgba(8,18,26,0.88); border: 1px solid rgba(34,255,136,0.42); border-radius: 24px; padding: 28px 36px; }
  .aghero-meta { font-size: 20px; color: #22ff88; font-family: monospace; letter-spacing: 1px; }
  .aghero-title { font-size: 32px; font-weight: bold; color: #f4f8ff; margin: 14px 0 12px; line-height: 1.28; max-height: 92px; overflow: hidden; }
  .aghero-reply { font-size: 24px; color: #a5f3fc; margin: 0 0 18px; padding: 14px 18px; background: rgba(56,232,255,0.08); border-left: 4px solid #38e8ff; border-radius: 10px; line-height: 1.38; max-height: 155px; overflow: hidden; }
  .aghero-bar { padding-top: 20px; border-top: 1px solid rgba(255,255,255,0.1); font-size: 22px; font-family: monospace; color: #9eb5ca; }
  .music-stage { text-align: center; margin-top: 18px; }
  .music-badge { display: inline-block; background: rgba(34,255,136,0.14); border: 1px solid rgba(34,255,136,0.5); border-radius: 999px; padding: 6px 20px; font-size: 16px; font-family: monospace; color: #22ff88; letter-spacing: 3px; }
  .music-title { font-size: 54px; font-weight: bold; color: #f4fff9; margin: 18px 0 8px; line-height: 1.15; text-shadow: 0 6px 30px rgba(34,255,136,0.32); }
  .music-artist { font-size: 28px; color: #38e8ff; font-family: monospace; }
  .telgrid { width: 100%; margin-top: 14px; font-size: 0; }
  .telcard { display: inline-block; vertical-align: top; width: 32%; margin-right: 2%; margin-bottom: 18px; background: rgba(11,18,30,0.88); border: 1px solid rgba(125,211,252,0.22); border-radius: 20px; padding: 22px 26px; font-size: 16px; }
  .telcard.last { margin-right: 0; }
  .telv { font-size: 56px; font-weight: bold; font-family: monospace; margin: 10px 0 8px; line-height: 1; }
  .cockpit-wrap { text-align: center; margin-top: 12px; }
  .bigclk { text-align: center; margin-top: 120px; }
  .bigclk .t { font-size: 220px; font-weight: bold; font-family: monospace; color: #f8fbff; line-height: 0.95; letter-spacing: -6px; text-shadow: 0 12px 44px rgba(56,232,255,0.25); }
  .bigclk .d { font-size: 32px; color: #7dd3fc; margin-top: 18px; letter-spacing: 5px; text-transform: uppercase; }
  .bigclk .bar { margin-top: 64px; display: inline-block; background: rgba(12,20,34,0.78); border: 1px solid rgba(125,211,252,0.24); border-radius: 16px; padding: 14px 32px; font-size: 24px; font-family: monospace; color: #c7dcf0; }
  #media-img, #screen-img { position: fixed; left: 0; top: 0; width: 100%; height: 100%; object-fit: contain; background: #000; z-index: 3; }
  #custom-frame { position: fixed; left: 0; top: 0; width: 100%; height: 100%; border: 0; z-index: 4; background: #000; }
  #tv-banner { position: fixed; left: 50%; top: 24px; margin-left: -340px; width: 680px; z-index: 10; background: rgba(10,18,32,0.92); border: 2px solid #38e8ff; border-radius: 16px; padding: 14px 26px; text-align: center; font-size: 24px; font-weight: bold; color: #f4f8ff; box-shadow: 0 12px 40px rgba(0,0,0,0.6); }
</style>
</head>
<body>
<canvas id="bg"></canvas>
<div id="tv-banner" class="hidden"></div>

<div id="view-dash" class="layer">
  <div class="top">
    <div style="float:left">
      <div class="brand" id="v-brand">ROOMCTL · MISSION CONTROL</div>
      <div class="sub" id="v-sub">Connecting...</div>
      <div class="music-pill hidden" id="v-music">♪ Now Playing</div>
    </div>
    <div style="float:right">
      <div class="clk" id="v-clk">--:--</div>
      <div class="date-sm" id="v-date"></div>
    </div>
  </div>
  <div class="cards">
    <div class="card"><div class="k">CPU PACKAGE</div><div class="v" id="v-cput" style="color:#38e8ff">-</div><div class="s" id="v-cpul">Load -%</div><div class="pbar"><div class="pfill" id="b-cpu" style="background:#38e8ff"></div></div></div>
    <div class="card"><div class="k">GPU CORE</div><div class="v" id="v-gput" style="color:#34d399">-</div><div class="s" id="v-gpul">Load -%</div><div class="pbar"><div class="pfill" id="b-gpu" style="background:#34d399"></div></div></div>
    <div class="card"><div class="k">MEMORY</div><div class="v" id="v-ramp" style="color:#f5b45a">-</div><div class="s" id="v-ramg">- / - GB</div><div class="pbar"><div class="pfill" id="b-ram" style="background:#f5b45a"></div></div></div>
    <div class="card last"><div class="k">ANTIGRAVITY</div><div class="v" id="v-turns" style="color:#22ff88">-</div><div class="s" id="v-tok">- tokens</div><div class="pbar"><div class="pfill" style="width:100%;background:#22ff88"></div></div></div>
  </div>
  <div class="row2">
    <div class="agbox">
      <div class="k" id="v-agm" style="color:#22ff88">ANTIGRAVITY LIVE SESSION</div>
      <div class="agp" id="v-agl" dir="auto">Waiting for telemetry...</div>
      <div class="agr hidden" id="v-agr" dir="auto"></div>
    </div>
    <div class="graphbox">
      <div class="k" style="margin-bottom:8px">LIVE CPU / GPU LOAD HISTORY</div>
      <canvas id="spark" width="460" height="145" style="width:100%;height:145px"></canvas>
    </div>
  </div>
  <div class="strip" id="v-strip">VRAM - · GPU Power - · Fan - · Uptime - · Procs -</div>
</div>

<div id="view-cockpit" class="layer hidden">
  <div class="top">
    <div style="float:left">
      <div class="brand" style="color:#38e8ff">CYBER COCKPIT HUD</div>
      <div class="sub" id="k-sub">LIVE HARDWARE GAUGES</div>
    </div>
    <div class="clk" id="k-clk">--:--</div>
  </div>
  <div class="cockpit-wrap">
    <canvas id="gauges" width="1160" height="390" style="width:100%;max-width:1160px;height:390px"></canvas>
  </div>
  <div class="strip" id="k-strip" style="text-align:center;font-size:20px;margin-top:20px">Connecting...</div>
</div>

<div id="view-ag" class="layer hidden">
  <div class="top">
    <div style="float:left">
      <div class="brand" style="color:#22ff88">ANTIGRAVITY COMMAND CENTER</div>
      <div class="sub" id="a-sub">Connecting...</div>
    </div>
    <div class="clk" id="a-clk">--:--</div>
  </div>
  <div class="aghero">
    <div class="aghero-meta" id="a-meta">MODEL · WORKSPACE</div>
    <div class="aghero-title" id="a-last" dir="auto">Waiting for active session...</div>
    <div class="aghero-reply hidden" id="a-reply" dir="auto"></div>
    <div class="aghero-bar" id="a-stats">CPU -°C · GPU -°C · RAM -%</div>
  </div>
  <div class="strip" id="a-strip" style="margin-top:22px">Cooler LCD: - · Uptime: - · Procs: -</div>
</div>

<div id="view-audio" class="layer hidden">
  <div class="top">
    <div style="float:left">
      <div class="brand" style="color:#22ff88">NEON AUDIO REACTOR</div>
      <div class="sub" id="m-sub">LIVE MUSIC &amp; SPECTRUM VISUALIZER</div>
    </div>
    <div class="clk" id="m-clk">--:--</div>
  </div>
  <div class="music-stage">
    <div class="music-badge" id="m-badge">NOW PLAYING</div>
    <div class="music-title" id="m-title">Play music on your PC...</div>
    <div class="music-artist" id="m-artist">Spotify · YouTube · Chrome · VLC</div>
    <canvas id="eq" width="1160" height="250" style="width:100%;max-width:1160px;height:250px;margin-top:22px"></canvas>
  </div>
  <div class="strip" id="m-strip" style="text-align:center;font-size:19px">CPU -°C · GPU -°C · RAM -%</div>
</div>

<div id="view-tel" class="layer hidden">
  <div class="top">
    <div style="float:left">
      <div class="brand" style="color:#38e8ff">SYSTEM TELEMETRY PRO</div>
      <div class="sub" id="t-sub">LIVE SENSORS · 1S REFRESH</div>
    </div>
    <div class="clk" id="t-clk">--:--</div>
  </div>
  <div class="telgrid">
    <div class="telcard"><div class="k">CPU TEMP &amp; LOAD</div><div class="telv" id="t-cput" style="color:#38e8ff">-</div><div class="s" id="t-cpul">Load -% · Clock -</div><div class="pbar"><div class="pfill" id="tb-cpu" style="background:#38e8ff"></div></div></div>
    <div class="telcard"><div class="k">GPU CORE &amp; POWER</div><div class="telv" id="t-gput" style="color:#34d399">-</div><div class="s" id="t-gpul">Load -% · Power -</div><div class="pbar"><div class="pfill" id="tb-gpu" style="background:#34d399"></div></div></div>
    <div class="telcard last"><div class="k">SYSTEM MEMORY</div><div class="telv" id="t-ramp" style="color:#f5b45a">-</div><div class="s" id="t-ramg">- / - GB</div><div class="pbar"><div class="pfill" id="tb-ram" style="background:#f5b45a"></div></div></div>
    <div class="telcard"><div class="k">GPU VRAM &amp; FAN</div><div class="telv" id="t-vram" style="font-size:36px;color:#38bdf8">-</div><div class="s" id="t-fan">Fan - · Clock -</div></div>
    <div class="telcard"><div class="k">PEAK THERMAL</div><div class="telv" id="t-peak" style="font-size:34px;color:#fb7185">-</div><div class="s" id="t-power">CPU Power -</div></div>
    <div class="telcard last"><div class="k">UPTIME &amp; TASKS</div><div class="telv" id="t-up" style="font-size:40px;color:#a78bfa">-</div><div class="s" id="t-procs">Processes -</div></div>
  </div>
</div>

<div id="view-clock" class="layer hidden">
  <div class="bigclk">
    <div class="t" id="c-time">--:--</div>
    <div class="d" id="c-date"></div>
    <div class="bar" id="c-bar">CPU -°C · GPU -°C · RAM -%</div>
  </div>
</div>

<img id="media-img" class="hidden" alt="">
<img id="screen-img" class="hidden" alt="">
<iframe id="custom-frame" class="hidden"></iframe>

<script>
var mode = 'mission', lastRev = 0, animTick = 0, screenBusy = false;
var cpuHist = [], gpuHist = [], lastState = null;
var stars = [], nodes = [];
for (var si = 0; si < 42; si++) stars.push([Math.random(), Math.random(), 1 + Math.random() * 1.4, Math.random() * 6.28]);
for (var ni = 0; ni < 22; ni++) nodes.push([Math.random(), Math.random(), (Math.random() - 0.5) * 0.0028, (Math.random() - 0.5) * 0.0028]);
var cv = document.getElementById('bg'), ctx = cv.getContext('2d');
// render background canvas at 640x360 so the 2013 TV hardware scaler upscales it smoothly at high FPS while HTML HUD stays native 1080p
function resize() { cv.width = 640; cv.height = 360; }
resize(); window.onresize = resize;

function tryFullscreen() {
  try {
    var el = document.documentElement;
    if (el.webkitRequestFullScreen) el.webkitRequestFullScreen();
    else if (el.requestFullscreen) el.requestFullscreen();
  } catch (e) {}
  try { window.scrollTo(0, 1); } catch (e) {}
}
tryFullscreen();
setTimeout(tryFullscreen, 1200);
document.onclick = tryFullscreen;
document.onkeydown = tryFullscreen;

function pad(n) { return n < 10 ? '0' + n : '' + n; }
var pcTime = '', pcDate = '';
function updateClock() {
  var d = new Date();
  var t = pcTime || (pad(d.getHours()) + ':' + pad(d.getMinutes()));
  var ds = pcDate || d.toDateString();
  document.getElementById('v-clk').innerHTML = t;
  document.getElementById('v-date').innerHTML = ds;
  document.getElementById('k-clk').innerHTML = t;
  document.getElementById('a-clk').innerHTML = t;
  document.getElementById('m-clk').innerHTML = t;
  document.getElementById('t-clk').innerHTML = t;
  document.getElementById('c-time').innerHTML = t;
  document.getElementById('c-date').innerHTML = ds;
}
updateClock();
setInterval(updateClock, 1000);

function drawBg() {
  var w = cv.width, h = cv.height;
  if (mode === 'aurora') {
    ctx.fillStyle = '#050914';
    ctx.fillRect(0, 0, w, h);
    var blobs = [
      [w*0.5 + Math.cos(animTick)*w*0.3, h*0.32 + Math.sin(animTick)*h*0.18, 'rgba(34,255,136,0.68)'],
      [w*0.5 + Math.cos(animTick+2.1)*w*0.32, h*0.58 + Math.sin(animTick+2.1)*h*0.2, 'rgba(0,229,255,0.68)'],
      [w*0.5 + Math.cos(animTick+4.2)*w*0.28, h*0.72 + Math.sin(animTick+4.2)*h*0.16, 'rgba(14,165,233,0.60)']
    ];
    for (var i = 0; i < blobs.length; i++) {
      var g = ctx.createRadialGradient(blobs[i][0], blobs[i][1], 10, blobs[i][0], blobs[i][1], w*0.4);
      g.addColorStop(0, blobs[i][2]);
      g.addColorStop(1, 'rgba(5,9,20,0)');
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, w, h);
    }
  } else if (mode === 'matrix') {
    ctx.fillStyle = 'rgba(3, 8, 6, 0.24)';
    ctx.fillRect(0, 0, w, h);
    ctx.font = 'bold 11px monospace';
    var ch = '01ABCDEF9753';
    for (var c = 0; c < 36; c++) {
      var x = (c / 36) * w;
      var y = (((c * 37) % 100 / 100 + animTick * 0.24) % 1) * h;
      ctx.fillStyle = '#a7f3d0';
      ctx.fillText(ch[(c * 7 + Math.floor(animTick * 12)) % ch.length], x, y);
      ctx.fillStyle = '#10b981';
      ctx.fillText(ch[(c * 5 + Math.floor(animTick * 8)) % ch.length], x, y - 12);
    }
  } else if (mode === 'synthwave') {
    var sg = ctx.createLinearGradient(0, 0, 0, h);
    sg.addColorStop(0, '#090418');
    sg.addColorStop(0.55, '#1d0b3a');
    sg.addColorStop(1, '#090414');
    ctx.fillStyle = sg;
    ctx.fillRect(0, 0, w, h);
    var hy = h * 0.56;
    var sun = ctx.createRadialGradient(w*0.5, hy - 30, 10, w*0.5, hy - 30, w*0.16);
    sun.addColorStop(0, 'rgba(255,214,102,0.92)');
    sun.addColorStop(0.55, 'rgba(244,63,94,0.75)');
    sun.addColorStop(1, 'rgba(244,63,94,0)');
    ctx.fillStyle = sun;
    ctx.fillRect(0, 0, w, hy);
    ctx.strokeStyle = 'rgba(236,72,153,0.42)';
    ctx.lineWidth = 1.5;
    for (var k = -10; k <= 10; k++) {
      ctx.beginPath();
      ctx.moveTo(w*0.5 + k * 28, hy);
      ctx.lineTo(w*0.5 + k * 170, h);
      ctx.stroke();
    }
    var off = (animTick * 24) % 36;
    for (var r = 0; r < 12; r++) {
      var yy = hy + Math.pow((r * 36 + off) / 432, 1.7) * (h - hy);
      ctx.beginPath();
      ctx.moveTo(0, yy);
      ctx.lineTo(w, yy);
      ctx.stroke();
    }
    for (var si2 = 0; si2 < stars.length; si2++) {
      var st = stars[si2];
      var tw = 0.35 + 0.65 * Math.abs(Math.sin(animTick * 1.8 + st[3]));
      ctx.fillStyle = 'rgba(255,230,250,' + tw.toFixed(2) + ')';
      ctx.fillRect(st[0] * w, st[1] * hy, st[2], st[2]);
    }
  } else if (mode === 'neongreen') {
    var ng = ctx.createLinearGradient(0, 0, 0, h);
    ng.addColorStop(0, '#02120a');
    ng.addColorStop(0.55, '#05351e');
    ng.addColorStop(1, '#020c07');
    ctx.fillStyle = ng;
    ctx.fillRect(0, 0, w, h);
    var nhy = h * 0.56;
    var nsun = ctx.createRadialGradient(w*0.5, nhy - 26, 10, w*0.5, nhy - 26, w*0.18);
    nsun.addColorStop(0, 'rgba(167,255,195,0.95)');
    nsun.addColorStop(0.5, 'rgba(16,255,128,0.72)');
    nsun.addColorStop(1, 'rgba(16,255,128,0)');
    ctx.fillStyle = nsun;
    ctx.fillRect(0, 0, w, nhy);
    ctx.strokeStyle = 'rgba(34,255,136,0.52)';
    ctx.lineWidth = 1.6;
    for (var nk = -10; nk <= 10; nk++) {
      ctx.beginPath();
      ctx.moveTo(w*0.5 + nk * 28, nhy);
      ctx.lineTo(w*0.5 + nk * 180, h);
      ctx.stroke();
    }
    var noff = (animTick * 28) % 36;
    for (var nr = 0; nr < 12; nr++) {
      var nyy = nhy + Math.pow((nr * 36 + noff) / 432, 1.7) * (h - nhy);
      ctx.beginPath(); ctx.moveTo(0, nyy); ctx.lineTo(w, nyy); ctx.stroke();
    }
    for (var ns = 0; ns < stars.length; ns++) {
      var stg = stars[ns];
      var twg = 0.35 + 0.65 * Math.abs(Math.sin(animTick * 2.0 + stg[3]));
      ctx.fillStyle = 'rgba(110,255,175,' + twg.toFixed(2) + ')';
      ctx.fillRect(stg[0] * w, stg[1] * nhy, stg[2], stg[2]);
    }
  } else if (mode === 'neoncyber') {
    var cg = ctx.createLinearGradient(0, 0, 0, h);
    cg.addColorStop(0, '#070414');
    cg.addColorStop(0.6, '#140c2e');
    cg.addColorStop(1, '#050712');
    ctx.fillStyle = cg;
    ctx.fillRect(0, 0, w, h);
    var beamX = w * (0.5 + Math.sin(animTick * 0.7) * 0.35);
    var bg2 = ctx.createRadialGradient(beamX, h * 0.35, 10, beamX, h * 0.35, w * 0.34);
    bg2.addColorStop(0, 'rgba(0,229,255,0.45)');
    bg2.addColorStop(0.5, 'rgba(236,72,153,0.28)');
    bg2.addColorStop(1, 'rgba(7,4,20,0)');
    ctx.fillStyle = bg2;
    ctx.fillRect(0, 0, w, h);
    var bcount = 22, bw = w / bcount;
    for (var bi = 0; bi < bcount; bi++) {
      var bh = 110 + ((bi * 67) % 210);
      var bx = bi * bw, by = h - bh;
      ctx.fillStyle = '#090b18';
      ctx.fillRect(bx + 2, by, bw - 4, bh);
      ctx.strokeStyle = bi % 2 === 0 ? 'rgba(0,229,255,0.45)' : 'rgba(236,72,153,0.45)';
      ctx.lineWidth = 1.5;
      ctx.strokeRect(bx + 2, by, bw - 4, bh);
      for (var wy = by + 16; wy < h - 18; wy += 24) {
        var lit = Math.sin(animTick * 1.4 + bi * 3.1 + wy) > 0.25;
        if (lit) {
          ctx.fillStyle = (bi + wy) % 3 === 0 ? 'rgba(56,232,255,0.6)' : 'rgba(236,72,153,0.55)';
          ctx.fillRect(bx + 10, wy, bw - 20, 8);
        }
      }
    }
  } else if (mode === 'neonrings') {
    ctx.fillStyle = '#04060f';
    ctx.fillRect(0, 0, w, h);
    var rcx = w * 0.5, rcy = h * 0.5, maxR = Math.max(w, h) * 0.72;
    var cols = ['#22ff88', '#38e8ff', '#0ea5e9', '#10b981'];
    for (var ri = 0; ri < 14; ri++) {
      var prog = ((ri / 14) + (animTick * 0.14)) % 1;
      var rr = Math.pow(prog, 2.0) * maxR;
      if (rr < 8) continue;
      ctx.strokeStyle = cols[ri % cols.length];
      ctx.globalAlpha = Math.min(1, prog * 1.3) * (1 - prog * 0.35);
      ctx.lineWidth = 1.5 + prog * 4;
      ctx.beginPath();
      ctx.arc(rcx, rcy, rr, 0, Math.PI * 2);
      ctx.stroke();
    }
    ctx.globalAlpha = 1;
  } else if (mode === 'neonpulse') {
    ctx.fillStyle = '#040812';
    ctx.fillRect(0, 0, w, h);
    var waves = [
      ['#22ff88', 0.45, 70, 0.008, 1.3],
      ['#38e8ff', 0.52, 85, 0.006, 1.0],
      ['#10b981', 0.60, 65, 0.010, 1.6],
      ['#0ea5e9', 0.68, 55, 0.007, 0.8]
    ];
    for (var wi = 0; wi < waves.length; wi++) {
      var wv = waves[wi];
      ctx.strokeStyle = wv[0];
      ctx.lineWidth = 4;
      ctx.beginPath();
      for (var wx = 0; wx <= w; wx += 18) {
        var wy2 = h * wv[1] + Math.sin(wx * wv[3] + animTick * wv[4] + wi) * wv[2] + Math.cos(wx * 0.003 - animTick) * 28;
        if (wx === 0) ctx.moveTo(wx, wy2); else ctx.lineTo(wx, wy2);
      }
      ctx.stroke();
    }
  } else if (mode === 'cyberblue') {
    var cb = ctx.createLinearGradient(0, 0, 0, h);
    cb.addColorStop(0, '#020b18');
    cb.addColorStop(0.55, '#062b4d');
    cb.addColorStop(1, '#020812');
    ctx.fillStyle = cb;
    ctx.fillRect(0, 0, w, h);
    var chy = h * 0.56;
    var csun = ctx.createRadialGradient(w*0.5, chy - 26, 10, w*0.5, chy - 26, w*0.18);
    csun.addColorStop(0, 'rgba(186,245,255,0.95)');
    csun.addColorStop(0.5, 'rgba(0,212,255,0.72)');
    csun.addColorStop(1, 'rgba(0,212,255,0)');
    ctx.fillStyle = csun;
    ctx.fillRect(0, 0, w, chy);
    ctx.strokeStyle = 'rgba(56,232,255,0.52)';
    ctx.lineWidth = 1.6;
    for (var ck = -10; ck <= 10; ck++) {
      ctx.beginPath(); ctx.moveTo(w*0.5 + ck * 28, chy); ctx.lineTo(w*0.5 + ck * 180, h); ctx.stroke();
    }
    var coff = (animTick * 28) % 36;
    for (var cr = 0; cr < 12; cr++) {
      var cyy = chy + Math.pow((cr * 36 + coff) / 432, 1.7) * (h - chy);
      ctx.beginPath(); ctx.moveTo(0, cyy); ctx.lineTo(w, cyy); ctx.stroke();
    }
    for (var cs = 0; cs < stars.length; cs++) {
      var stb = stars[cs];
      var twb = 0.35 + 0.65 * Math.abs(Math.sin(animTick * 2.0 + stb[3]));
      ctx.fillStyle = 'rgba(125,225,255,' + twb.toFixed(2) + ')';
      ctx.fillRect(stb[0] * w, stb[1] * chy, stb[2], stb[2]);
    }
  } else if (mode === 'emeraldpulse') {
    ctx.fillStyle = '#020c08';
    ctx.fillRect(0, 0, w, h);
    var ecx = w * 0.5, ecy = h * 0.5, emax = Math.max(w, h) * 0.65;
    for (var ei = 0; ei < 8; ei++) {
      var ep = ((ei / 8) + (animTick * 0.12)) % 1;
      var er = ep * emax;
      ctx.strokeStyle = ei % 2 === 0 ? 'rgba(34,255,136,' + (1 - ep).toFixed(2) + ')' : 'rgba(56,232,255,' + ((1 - ep) * 0.75).toFixed(2) + ')';
      ctx.lineWidth = 2.5;
      ctx.beginPath(); ctx.arc(ecx, ecy, er, 0, Math.PI * 2); ctx.stroke();
    }
    for (var es = 0; es < stars.length; es++) {
      var se = stars[es];
      ctx.fillStyle = 'rgba(34,255,136,' + (0.25 + 0.6 * Math.abs(Math.sin(animTick * 1.5 + se[3]))).toFixed(2) + ')';
      ctx.fillRect(((se[0] + animTick * 0.004) % 1) * w, se[1] * h, se[2] + 1, se[2] + 1);
    }
  } else if (mode === 'emeraldcircuit') {
    ctx.fillStyle = '#020d09';
    ctx.fillRect(0, 0, w, h);
    ctx.strokeStyle = 'rgba(16,185,129,0.20)';
    ctx.lineWidth = 2;
    for (var row = 1; row < 10; row++) {
      var ry = (row / 10) * h;
      ctx.beginPath(); ctx.moveTo(0, ry); ctx.lineTo(w, ry); ctx.stroke();
      var px = (((animTick * 110 * (1 + (row % 3) * 0.35)) + row * 190) % (w + 140)) - 70;
      var gr = ctx.createLinearGradient(px - 80, ry, px + 20, ry);
      gr.addColorStop(0, 'rgba(34,255,136,0)');
      gr.addColorStop(0.7, 'rgba(34,255,136,0.9)');
      gr.addColorStop(1, 'rgba(56,232,255,1)');
      ctx.strokeStyle = gr;
      ctx.lineWidth = 4;
      ctx.beginPath(); ctx.moveTo(px - 80, ry); ctx.lineTo(px + 20, ry); ctx.stroke();
      ctx.strokeStyle = 'rgba(16,185,129,0.20)';
      ctx.lineWidth = 2;
    }
  } else if (mode === 'audioreactor') {
    ctx.fillStyle = '#030a0e';
    ctx.fillRect(0, 0, w, h);
    var playing = lastState && lastState.music_status === 'playing';
    var amp = playing ? 1.0 : 0.35;
    var pulse = 180 + Math.sin(animTick * (playing ? 4.2 : 1.6)) * 45 * amp;
    var rg = ctx.createRadialGradient(w*0.5, h*0.48, 20, w*0.5, h*0.48, pulse * 2.2);
    rg.addColorStop(0, 'rgba(34,255,136,' + (0.28 * amp).toFixed(2) + ')');
    rg.addColorStop(0.55, 'rgba(56,232,255,' + (0.18 * amp).toFixed(2) + ')');
    rg.addColorStop(1, 'rgba(3,10,14,0)');
    ctx.fillStyle = rg;
    ctx.fillRect(0, 0, w, h);
    drawAudioEq(playing);
  } else if (mode === 'plasma') {
    ctx.fillStyle = '#060714';
    ctx.fillRect(0, 0, w, h);
    var pblobs = [
      [w*0.5 + Math.sin(animTick*1.1)*w*0.36, h*0.5 + Math.cos(animTick*0.8)*h*0.32, 'rgba(56,232,255,0.62)'],
      [w*0.5 + Math.cos(animTick*0.9)*w*0.34, h*0.5 + Math.sin(animTick*1.3)*h*0.3, 'rgba(236,72,153,0.58)'],
      [w*0.5 + Math.sin(animTick*0.7+2.2)*w*0.32, h*0.5 + Math.cos(animTick*1.1+1.5)*h*0.28, 'rgba(52,211,153,0.52)'],
      [w*0.5 + Math.cos(animTick*1.2+4.1)*w*0.28, h*0.5 + Math.sin(animTick*0.6+3.1)*h*0.26, 'rgba(167,139,250,0.56)']
    ];
    for (var pi = 0; pi < pblobs.length; pi++) {
      var pg = ctx.createRadialGradient(pblobs[pi][0], pblobs[pi][1], 10, pblobs[pi][0], pblobs[pi][1], w*0.36);
      pg.addColorStop(0, pblobs[pi][2]);
      pg.addColorStop(1, 'rgba(6,7,20,0)');
      ctx.fillStyle = pg;
      ctx.fillRect(0, 0, w, h);
    }
  } else if (mode === 'network') {
    ctx.fillStyle = '#050912';
    ctx.fillRect(0, 0, w, h);
    for (var a = 0; a < nodes.length; a++) {
      var nd = nodes[a];
      nd[0] += nd[2]; nd[1] += nd[3];
      if (nd[0] < 0 || nd[0] > 1) nd[2] = -nd[2];
      if (nd[1] < 0 || nd[1] > 1) nd[3] = -nd[3];
    }
    for (var a2 = 0; a2 < nodes.length; a2++) {
      var x1 = nodes[a2][0] * w, y1 = nodes[a2][1] * h;
      for (var b2 = a2 + 1; b2 < nodes.length; b2++) {
        var x2 = nodes[b2][0] * w, y2 = nodes[b2][1] * h;
        var dx = x1 - x2, dy = y1 - y2, dist2 = dx*dx + dy*dy;
        if (dist2 < 14400) {
          ctx.strokeStyle = 'rgba(56,232,255,' + ((1 - Math.sqrt(dist2)/120) * 0.45).toFixed(2) + ')';
          ctx.lineWidth = 1.1;
          ctx.beginPath(); ctx.moveTo(x1, y1); ctx.lineTo(x2, y2); ctx.stroke();
        }
      }
      ctx.fillStyle = a2 % 3 === 0 ? '#22ff88' : '#38e8ff';
      ctx.beginPath(); ctx.arc(x1, y1, 3.2, 0, Math.PI * 2); ctx.fill();
    }
  } else if (mode === 'starfield') {
    ctx.fillStyle = 'rgba(2, 5, 14, 0.36)';
    ctx.fillRect(0, 0, w, h);
    var scx = w * 0.5, scy = h * 0.5;
    for (var sf = 0; sf < 70; sf++) {
      var ang = (sf * 2.39996) + Math.sin(animTick * 0.08) * 0.4;
      var z = ((sf / 70 + animTick * 0.22) % 1);
      var z0 = Math.max(0.01, z - 0.06);
      var r1 = Math.pow(z, 2.2) * w * 0.72;
      var r0 = Math.pow(z0, 2.2) * w * 0.72;
      ctx.strokeStyle = sf % 3 === 0 ? 'rgba(56,232,255,' + z.toFixed(2) + ')' : 'rgba(220,240,255,' + z.toFixed(2) + ')';
      ctx.lineWidth = 0.8 + z * 2.4;
      ctx.beginPath();
      ctx.moveTo(scx + Math.cos(ang) * r0, scy + Math.sin(ang) * r0 * 0.65);
      ctx.lineTo(scx + Math.cos(ang) * r1, scy + Math.sin(ang) * r1 * 0.65);
      ctx.stroke();
    }
  } else if (mode === 'sunset3d') {
    var sg2 = ctx.createLinearGradient(0, 0, 0, h);
    sg2.addColorStop(0, '#140618');
    sg2.addColorStop(0.54, '#3d102b');
    sg2.addColorStop(1, '#120612');
    ctx.fillStyle = sg2;
    ctx.fillRect(0, 0, w, h);
    var shy = h * 0.56;
    var ssun = ctx.createRadialGradient(w*0.5, shy - 28, 12, w*0.5, shy - 28, w*0.2);
    ssun.addColorStop(0, 'rgba(255,236,153,0.96)');
    ssun.addColorStop(0.45, 'rgba(251,146,60,0.82)');
    ssun.addColorStop(0.75, 'rgba(244,63,94,0.45)');
    ssun.addColorStop(1, 'rgba(244,63,94,0)');
    ctx.fillStyle = ssun;
    ctx.fillRect(0, 0, w, shy);
    ctx.strokeStyle = 'rgba(251,146,60,0.48)';
    ctx.lineWidth = 1.6;
    for (var sk = -10; sk <= 10; sk++) {
      ctx.beginPath(); ctx.moveTo(w*0.5 + sk * 28, shy); ctx.lineTo(w*0.5 + sk * 180, h); ctx.stroke();
    }
    var soff = (animTick * 26) % 36;
    for (var sr = 0; sr < 12; sr++) {
      var syy = shy + Math.pow((sr * 36 + soff) / 432, 1.7) * (h - shy);
      ctx.beginPath(); ctx.moveTo(0, syy); ctx.lineTo(w, syy); ctx.stroke();
    }
  } else if (mode === 'cyberrain') {
    ctx.fillStyle = 'rgba(4, 7, 18, 0.28)';
    ctx.fillRect(0, 0, w, h);
    for (var cr2 = 0; cr2 < 52; cr2++) {
      var rx = ((cr2 * 29 + animTick * 42) % (w + 80)) - 40;
      var ry2 = ((cr2 * 53 + animTick * (170 + (cr2 % 4) * 45)) % (h + 60)) - 30;
      ctx.strokeStyle = cr2 % 2 === 0 ? 'rgba(56,232,255,0.65)' : 'rgba(167,139,250,0.58)';
      ctx.lineWidth = 1.4;
      ctx.beginPath();
      ctx.moveTo(rx, ry2);
      ctx.lineTo(rx - 8, ry2 + 22);
      ctx.stroke();
    }
  } else if (mode === 'firestorm') {
    var fg = ctx.createLinearGradient(0, 0, 0, h);
    fg.addColorStop(0, '#0c0404');
    fg.addColorStop(0.65, '#260a06');
    fg.addColorStop(1, '#4a1208');
    ctx.fillStyle = fg;
    ctx.fillRect(0, 0, w, h);
    var fglow = ctx.createRadialGradient(w*0.5 + Math.sin(animTick*0.8)*w*0.2, h*0.95, 20, w*0.5, h*0.95, w*0.55);
    fglow.addColorStop(0, 'rgba(255,140,36,0.55)');
    fglow.addColorStop(0.55, 'rgba(239,68,68,0.28)');
    fglow.addColorStop(1, 'rgba(12,4,4,0)');
    ctx.fillStyle = fglow;
    ctx.fillRect(0, 0, w, h);
    for (var fe = 0; fe < 56; fe++) {
      var ep2 = ((fe / 56 + animTick * (0.12 + (fe % 5) * 0.03)) % 1);
      var ex = ((fe * 41) % w) + Math.sin(animTick * 2.1 + fe) * 26;
      var ey = h - ep2 * (h + 30);
      var er2 = 1.5 + (1 - ep2) * 3.2;
      ctx.fillStyle = fe % 3 === 0 ? 'rgba(253,224,71,' + (1 - ep2).toFixed(2) + ')' : 'rgba(251,146,60,' + (1 - ep2).toFixed(2) + ')';
      ctx.beginPath(); ctx.arc(ex, ey, er2, 0, Math.PI * 2); ctx.fill();
    }
  } else {
    var bg = ctx.createRadialGradient(w*0.82, h*0.14, 20, w*0.5, h*0.5, w*0.85);
    bg.addColorStop(0, '#0d1a2d');
    bg.addColorStop(1, '#05080f');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);
    for (var si3 = 0; si3 < stars.length; si3++) {
      var s3 = stars[si3];
      var tw3 = 0.14 + 0.34 * Math.abs(Math.sin(animTick * 1.1 + s3[3]));
      ctx.fillStyle = 'rgba(125,211,252,' + tw3.toFixed(2) + ')';
      var sx = ((s3[0] + animTick * 0.002) % 1) * w;
      ctx.fillRect(sx, s3[1] * h, s3[2], s3[2]);
    }
  }
  if (mode === 'cockpit' && lastState) drawGauges(lastState);
}
var raf = window.requestAnimationFrame || window.webkitRequestAnimationFrame || function(fn) { return setTimeout(fn, 25); };
var lastFrameMs = (new Date()).getTime();
function loopBg() {
  var now = (new Date()).getTime();
  var dt = Math.min(0.1, Math.max(0.01, (now - lastFrameMs) / 1000));
  lastFrameMs = now;
  animTick += dt * 1.1;
  drawBg();
  raf(loopBg);
}
raf(loopBg);

function drawSpark() {
  var sc = document.getElementById('spark');
  if (!sc) return;
  var c = sc.getContext('2d'), w = sc.width, h = sc.height;
  c.clearRect(0, 0, w, h);
  c.strokeStyle = 'rgba(148,179,214,0.14)';
  c.lineWidth = 1;
  for (var g = 1; g <= 3; g++) {
    c.beginPath(); c.moveTo(0, (h/4)*g); c.lineTo(w, (h/4)*g); c.stroke();
  }
  function plot(arr, col, fill) {
    if (arr.length < 2) return;
    c.beginPath();
    for (var i = 0; i < arr.length; i++) {
      var x = (i / 39) * w;
      var y = h - 8 - (clampPct(arr[i]) / 100) * (h - 16);
      if (i === 0) c.moveTo(x, y); else c.lineTo(x, y);
    }
    c.strokeStyle = col;
    c.lineWidth = 3;
    c.stroke();
    c.lineTo(((arr.length - 1) / 39) * w, h);
    c.lineTo(0, h);
    c.closePath();
    c.fillStyle = fill;
    c.fill();
  }
  plot(cpuHist, '#38e8ff', 'rgba(56,232,255,0.12)');
  plot(gpuHist, '#34d399', 'rgba(52,211,153,0.10)');
}

function drawAudioEq(playing) {
  var ec = document.getElementById('eq');
  if (!ec) return;
  var c = ec.getContext('2d'), w = ec.width, h = ec.height;
  c.clearRect(0, 0, w, h);
  var bars = 36, bw = w / bars, speed = playing ? 3.2 : 1.1;
  var loadBoost = lastState ? (parseFloat(lastState.cpu_load) || 20) / 100 : 0.25;
  for (var i = 0; i < bars; i++) {
    var center = 1 - Math.abs((i - bars / 2) / (bars / 2)) * 0.55;
    var wave = 0.5 + 0.5 * Math.sin(animTick * speed + i * 0.48) * Math.cos(animTick * (speed * 0.65) - i * 0.23);
    var bh = Math.max(12, (playing ? 0.28 + wave * 0.72 : 0.14 + wave * 0.32 + loadBoost * 0.15) * h * center);
    var x = i * bw + 5, y = h - bh;
    var g = c.createLinearGradient(x, h, x, y);
    g.addColorStop(0, '#0ea5e9');
    g.addColorStop(0.55, '#38e8ff');
    g.addColorStop(1, '#22ff88');
    c.fillStyle = g;
    c.fillRect(x, y, bw - 10, bh);
  }
}

function drawGauges(s) {
  var gc = document.getElementById('gauges');
  if (!gc || !s) return;
  var c = gc.getContext('2d'), w = gc.width, h = gc.height;
  c.clearRect(0, 0, w, h);
  var items = [
    { label: 'CPU TEMP', val: parseFloat(s.cpu_temp)||0, max: 100, txt: s.cpu_temp + '°', sub: 'Load ' + s.cpu_load + '%', col: '#38e8ff' },
    { label: 'GPU TEMP', val: parseFloat(s.gpu_temp)||0, max: 100, txt: s.gpu_temp + '°', sub: 'Load ' + s.gpu_load + '%', col: '#34d399' },
    { label: 'RAM USED', val: parseFloat(s.ram_pct)||0, max: 100, txt: s.ram_pct + '%', sub: s.ram_gb + '/' + s.ram_total_gb + 'G', col: '#f5b45a' },
    { label: 'CPU LOAD', val: parseFloat(s.cpu_load)||0, max: 100, txt: s.cpu_load + '%', sub: s.cpu_clock || '-', col: '#22ff88' }
  ];
  for (var i = 0; i < items.length; i++) {
    var it = items[i];
    var cx = 145 + i * 290, cy = 195, r = 112;
    var start = Math.PI * 0.75, sweep = Math.PI * 1.5;
    c.lineWidth = 2;
    c.strokeStyle = 'rgba(125,211,252,0.16)';
    c.beginPath(); c.arc(cx, cy, r + 18, animTick + i, animTick + i + 1.4); c.stroke();
    c.lineWidth = 18;
    c.lineCap = 'round';
    c.strokeStyle = 'rgba(255,255,255,0.09)';
    c.beginPath(); c.arc(cx, cy, r, start, start + sweep); c.stroke();
    var pct = Math.max(0, Math.min(1, it.val / it.max));
    c.strokeStyle = it.col;
    c.beginPath(); c.arc(cx, cy, r, start, start + sweep * pct); c.stroke();
    c.fillStyle = '#f4f8ff';
    c.font = 'bold 48px monospace';
    c.textAlign = 'center';
    c.fillText(it.txt, cx, cy + 12);
    c.fillStyle = '#9eb5ca';
    c.font = '18px monospace';
    c.fillText(it.sub, cx, cy + 48);
    c.fillStyle = it.col;
    c.font = 'bold 16px Arial';
    c.fillText(it.label, cx, cy + 128);
  }
}

function applyMode(m, rev) {
  mode = m;
  var dash = document.getElementById('view-dash');
  var cp = document.getElementById('view-cockpit');
  var ag = document.getElementById('view-ag');
  var au = document.getElementById('view-audio');
  var tel = document.getElementById('view-tel');
  var clk = document.getElementById('view-clock');
  var img = document.getElementById('media-img');
  var scr = document.getElementById('screen-img');
  var frm = document.getElementById('custom-frame');
  dash.className = 'layer' + (m === 'mission' || m === 'aurora' || m === 'matrix' || m === 'synthwave' || m === 'neongreen' || m === 'cyberblue' || m === 'emeraldpulse' || m === 'emeraldcircuit' || m === 'neoncyber' || m === 'neonrings' || m === 'neonpulse' || m === 'plasma' || m === 'network' || m === 'starfield' || m === 'sunset3d' || m === 'cyberrain' || m === 'firestorm' ? '' : ' hidden');
  cp.className = 'layer' + (m === 'cockpit' ? '' : ' hidden');
  ag.className = 'layer' + (m === 'antigravity' ? '' : ' hidden');
  au.className = 'layer' + (m === 'audioreactor' ? '' : ' hidden');
  tel.className = 'layer' + (m === 'telemetry' ? '' : ' hidden');
  clk.className = 'layer' + (m === 'clock' ? '' : ' hidden');
  img.className = m === 'media' ? '' : 'hidden';
  scr.className = m === 'screen' ? '' : 'hidden';
  frm.className = m === 'custom' ? '' : 'hidden';
  if (m === 'aurora') document.getElementById('v-brand').innerHTML = 'ROOMCTL · EMERALD AURORA';
  else if (m === 'matrix') document.getElementById('v-brand').innerHTML = 'ROOMCTL · MATRIX TELEMETRY';
  else if (m === 'synthwave') document.getElementById('v-brand').innerHTML = 'ROOMCTL · NEON SYNTHWAVE';
  else if (m === 'neongreen') document.getElementById('v-brand').innerHTML = 'ROOMCTL · NEON GREEN 3D';
  else if (m === 'cyberblue') document.getElementById('v-brand').innerHTML = 'ROOMCTL · ELECTRIC BLUE 3D';
  else if (m === 'emeraldpulse') document.getElementById('v-brand').innerHTML = 'ROOMCTL · EMERALD PULSE';
  else if (m === 'emeraldcircuit') document.getElementById('v-brand').innerHTML = 'ROOMCTL · EMERALD CIRCUIT';
  else if (m === 'neoncyber') document.getElementById('v-brand').innerHTML = 'ROOMCTL · NEON CYBER CITY';
  else if (m === 'neonrings') document.getElementById('v-brand').innerHTML = 'ROOMCTL · NEON LASER TUNNEL';
  else if (m === 'neonpulse') document.getElementById('v-brand').innerHTML = 'ROOMCTL · NEON PULSE WAVES';
  else if (m === 'plasma') document.getElementById('v-brand').innerHTML = 'ROOMCTL · CYBER PLASMA';
  else if (m === 'network') document.getElementById('v-brand').innerHTML = 'ROOMCTL · NEURAL NETWORK';
  else if (m === 'starfield') document.getElementById('v-brand').innerHTML = 'ROOMCTL · WARP STARFIELD';
  else if (m === 'sunset3d') document.getElementById('v-brand').innerHTML = 'ROOMCTL · SOLAR HORIZON 3D';
  else if (m === 'cyberrain') document.getElementById('v-brand').innerHTML = 'ROOMCTL · CYBER NEON RAIN';
  else if (m === 'firestorm') document.getElementById('v-brand').innerHTML = 'ROOMCTL · EMBER FIRESTORM';
  else document.getElementById('v-brand').innerHTML = 'ROOMCTL · MISSION CONTROL';
  if (m === 'cockpit' && lastState) drawGauges(lastState);
  if (m === 'media') img.src = '/media?r=' + rev;
  if (m === 'custom') frm.src = '/custom?r=' + rev;
}

function clampPct(x) { var n = parseFloat(x) || 0; return n < 0 ? 0 : (n > 100 ? 100 : n); }

function pollState() {
  var xhr = new XMLHttpRequest();
  xhr.open('GET', '/state?t=' + (new Date().getTime()), true);
  xhr.onreadystatechange = function() {
    if (xhr.readyState === 4 && xhr.status === 200) {
      try {
        var s = JSON.parse(xhr.responseText);
        lastState = s;
        if (s.rev !== lastRev || (s.mode && s.mode !== mode)) {
          lastRev = s.rev;
          applyMode(s.mode, s.rev);
        }
        if (s.pc_time) pcTime = s.pc_time;
        if (s.pc_date) pcDate = s.pc_date;
        updateClock();
        cpuHist.push(parseFloat(s.cpu_load) || 0);
        gpuHist.push(parseFloat(s.gpu_load) || 0);
        if (cpuHist.length > 40) cpuHist.shift();
        if (gpuHist.length > 40) gpuHist.shift();
        drawSpark();
        if (mode === 'cockpit') drawGauges(s);

        document.getElementById('v-cput').innerHTML = s.cpu_temp + '&deg;';
        document.getElementById('v-cpul').innerHTML = 'Load ' + s.cpu_load + '% · ' + (s.cpu_clock || '-');
        document.getElementById('v-gput').innerHTML = s.gpu_temp + '&deg;';
        document.getElementById('v-gpul').innerHTML = 'Load ' + s.gpu_load + '% · ' + (s.gpu_power || '-');
        document.getElementById('v-ramp').innerHTML = s.ram_pct + '%';
        document.getElementById('v-ramg').innerHTML = s.ram_gb + ' / ' + s.ram_total_gb + ' GB';
        document.getElementById('b-cpu').style.width = clampPct(s.cpu_load) + '%';
        document.getElementById('b-gpu').style.width = clampPct(s.gpu_load) + '%';
        document.getElementById('b-ram').style.width = clampPct(s.ram_pct) + '%';
        document.getElementById('v-turns').innerHTML = s.ag_turns || '0';
        document.getElementById('v-tok').innerHTML = (s.ag_tokens || '0') + ' tokens';
        document.getElementById('v-sub').innerHTML = s.ag_model + ' · ' + s.ag_dir + ' · ' + s.ag_age;
        document.getElementById('v-agm').innerHTML = s.ag_model + ' · ' + s.ag_dir;
        document.getElementById('v-agl').innerHTML = s.ag_last ? ('You: ' + s.ag_last) : '';
        var vAgr = document.getElementById('v-agr');
        if (s.ag_reply && s.ag_reply.length > 0) {
          vAgr.innerHTML = 'AI: ' + s.ag_reply;
          vAgr.className = 'agr';
        } else {
          vAgr.className = 'agr hidden';
        }
        document.getElementById('v-strip').innerHTML = 'VRAM ' + (s.gpu_vram || '-') + ' · GPU ' + (s.gpu_power || '-') + ' · Fan ' + (s.gpu_fan || '-') + ' · Peak ' + (s.peak_temp || '-') + ' · Up ' + (s.uptime || '-') + ' · Procs ' + (s.procs || '-');

        document.getElementById('k-sub').innerHTML = s.ag_model + ' · ' + s.ag_dir + ' · VRAM ' + (s.gpu_vram || '-');
        document.getElementById('k-strip').innerHTML = 'GPU ' + (s.gpu_power || '-') + ' · Fan ' + (s.gpu_fan || '-') + ' · Peak ' + (s.peak_temp || '-') + ' · Antigravity: ' + (s.ag_turns || '0') + ' turns (' + (s.ag_tokens || '0') + ') · Up ' + (s.uptime || '-');

        document.getElementById('a-sub').innerHTML = s.ag_dir + ' · ' + s.ag_age + ' · ' + (s.ag_status || 'active');
        document.getElementById('a-meta').innerHTML = s.ag_model + ' · ' + (s.ag_turns || '0') + ' turns · ' + (s.ag_tokens || '0') + ' tokens';
        document.getElementById('a-last').innerHTML = s.ag_last ? ('You: ' + s.ag_last) : 'Idle';
        var aRep = document.getElementById('a-reply');
        if (s.ag_reply && s.ag_reply.length > 0) {
          aRep.innerHTML = 'AI: ' + s.ag_reply;
          aRep.className = 'aghero-reply';
        } else {
          aRep.className = 'aghero-reply hidden';
        }
        document.getElementById('a-stats').innerHTML = 'CPU ' + s.cpu_temp + '&deg;C (' + s.cpu_load + '%) · GPU ' + s.gpu_temp + '&deg;C (' + s.gpu_load + '%) · RAM ' + s.ram_gb + '/' + s.ram_total_gb + ' GB';
        document.getElementById('a-strip').innerHTML = 'Cooler LCD: ' + (s.cooler_scene || '-') + ' · VRAM: ' + (s.gpu_vram || '-') + ' · Uptime: ' + (s.uptime || '-') + ' · Procs: ' + (s.procs || '-');

        document.getElementById('t-cput').innerHTML = s.cpu_temp + '&deg;';
        document.getElementById('t-cpul').innerHTML = 'Load ' + s.cpu_load + '% · ' + (s.cpu_clock || '-');
        document.getElementById('t-gput').innerHTML = s.gpu_temp + '&deg;';
        document.getElementById('t-gpul').innerHTML = 'Load ' + s.gpu_load + '% · ' + (s.gpu_power || '-');
        document.getElementById('t-ramp').innerHTML = s.ram_pct + '%';
        document.getElementById('t-ramg').innerHTML = s.ram_gb + ' / ' + s.ram_total_gb + ' GB';
        document.getElementById('tb-cpu').style.width = clampPct(s.cpu_load) + '%';
        document.getElementById('tb-gpu').style.width = clampPct(s.gpu_load) + '%';
        document.getElementById('tb-ram').style.width = clampPct(s.ram_pct) + '%';
        document.getElementById('t-vram').innerHTML = s.gpu_vram || '-';
        document.getElementById('t-fan').innerHTML = 'Fan ' + (s.gpu_fan || '-') + ' · ' + (s.gpu_clock || '-');
        document.getElementById('t-peak').innerHTML = s.peak_temp || '-';
        document.getElementById('t-power').innerHTML = 'CPU Power ' + (s.cpu_power || '-');
        document.getElementById('t-up').innerHTML = s.uptime || '-';
        document.getElementById('t-procs').innerHTML = 'Processes: ' + (s.procs || '-') + ' · LCD: ' + (s.cooler_scene || '-');

        document.getElementById('c-bar').innerHTML = 'CPU ' + s.cpu_temp + '&deg;C (' + s.cpu_load + '%) · GPU ' + s.gpu_temp + '&deg;C · RAM ' + s.ram_pct + '% · ' + (s.ag_dir || 'room');
        var mp = document.getElementById('v-music');
        if (s.music_title && s.music_title.length > 0) {
          var mt = (s.music_status === 'playing' ? '♪ ' : '❚❚ ') + s.music_title + (s.music_artist ? ' — ' + s.music_artist : '');
          mp.innerHTML = mt;
          mp.className = 'music-pill';
          document.getElementById('m-badge').innerHTML = s.music_status === 'playing' ? '● NOW PLAYING' : '❚❚ PAUSED';
          document.getElementById('m-title').innerHTML = s.music_title;
          document.getElementById('m-artist').innerHTML = s.music_artist || 'Live PC Audio';
        } else {
          mp.className = 'music-pill hidden';
          document.getElementById('m-badge').innerHTML = 'AUDIO REACTOR';
          document.getElementById('m-title').innerHTML = 'Waiting for Music...';
          document.getElementById('m-artist').innerHTML = 'Play Spotify, YouTube, Chrome or VLC on PC';
        }
        document.getElementById('m-strip').innerHTML = 'CPU ' + s.cpu_temp + '&deg;C (' + s.cpu_load + '%) · GPU ' + s.gpu_temp + '&deg;C · RAM ' + s.ram_pct + '% · ' + (s.ag_dir || 'room');
        var bn = document.getElementById('tv-banner');
        if (s.banner && s.banner.length > 0) { bn.innerHTML = s.banner; bn.className = ''; }
        else { bn.className = 'hidden'; }
      } catch (e) {}
    }
  };
  xhr.send();
}
applyMode(mode, lastRev);
pollState();
setInterval(pollState, 1000);

setInterval(function() {
  if (mode !== 'screen' || screenBusy) return;
  screenBusy = true;
  var next = new Image();
  next.onload = function() { document.getElementById('screen-img').src = next.src; screenBusy = false; };
  next.onerror = function() { screenBusy = false; };
  next.src = '/screen.jpg?t=' + (new Date().getTime());
}, 350);
</script>
</body>
</html>
"#;

#[derive(Clone, Serialize)]
pub struct TvStatus {
    pub ip: String,
    pub mac: String,
    pub online: bool,
    pub name: String,
    pub model: String,
    pub volume: Option<u8>,
    pub muted: Option<bool>,
    pub streaming: bool,
    pub activity: String,
    pub source: String,
    pub rc_url: String,
    pub av_url: String,
}

enum CastSource {
    Bytes { mime: String, bytes: Vec<u8> },
    File { path: PathBuf, mime: String },
    LiveScreen,
}

static CAST_SLOT: OnceLock<Mutex<Option<CastSource>>> = OnceLock::new();
static CAST_STARTED: OnceLock<()> = OnceLock::new();
static LIVE_FFMPEG: OnceLock<Mutex<Option<Child>>> = OnceLock::new();
static UPNP_CACHE: OnceLock<Mutex<(String, String, String, String, String)>> = OnceLock::new();

// dynamically discovers samsung upnp controlURLs (samsung f-series shifts /smp_N_ after every reboot)
fn resolve_upnp(ip: &str, force: bool) -> (String, String, String, String) {
    let lock = UPNP_CACHE.get_or_init(|| Mutex::new((String::new(), "/smp_14_".to_string(), "/smp_16_".to_string(), "/smp_22_".to_string(), "/smp_4_".to_string())));
    if !force {
        let cur = match lock.lock() {
            Ok(g) => g.clone(),
            Err(e) => e.into_inner().clone(),
        };
        if cur.0 == ip {
            return (cur.1, cur.2, cur.3, cur.4);
        }
    }
    let mut dmr = "/smp_14_".to_string();
    let mut rc = "/smp_16_".to_string();
    let mut av = "/smp_22_".to_string();
    let mut main = "/smp_4_".to_string();

    if let Ok(xml) = http_get(ip, UPNP_PORT, "/smp_2_") {
        if let Some(u) = service_control_url(&xml, "MainTVAgent2") {
            main = u;
        }
    }
    for cand in ["/smp_14_", "/smp_18_", "/smp_15_", "/smp_16_", "/smp_17_", "/smp_12_", "/smp_20_"] {
        if let Ok(xml) = http_get(ip, UPNP_PORT, cand) {
            if xml.contains("AVTransport") && xml.contains("RenderingControl") {
                dmr = cand.to_string();
                if let Some(u) = service_control_url(&xml, "RenderingControl") {
                    rc = u;
                }
                if let Some(u) = service_control_url(&xml, "AVTransport") {
                    av = u;
                }
                break;
            }
        }
    }
    match lock.lock() {
        Ok(mut g) => *g = (ip.to_string(), dmr.clone(), rc.clone(), av.clone(), main.clone()),
        Err(e) => *e.into_inner() = (ip.to_string(), dmr.clone(), rc.clone(), av.clone(), main.clone()),
    }
    (dmr, rc, av, main)
}

pub fn find() {
    let st = probe(DEFAULT_IP, DEFAULT_MAC);
    println!(
        "tv: {} ({}) online={} vol={:?} muted={:?}",
        st.name, st.model, st.online, st.volume, st.muted
    );
}

pub fn probe(ip: &str, mac: &str) -> TvStatus {
    let streaming = matches!(
        CAST_SLOT.get().and_then(|m| m.lock().ok()).as_deref(),
        Some(Some(CastSource::LiveScreen))
    );
    let (dmr_url, rc_url, av_url, _) = resolve_upnp(ip, false);
    let mut st = TvStatus {
        ip: ip.to_string(),
        mac: mac.to_string(),
        online: false,
        name: "Samsung TV".to_string(),
        model: "Smart TV".to_string(),
        volume: None,
        muted: None,
        streaming,
        activity: "standby".to_string(),
        source: String::new(),
        rc_url: rc_url.clone(),
        av_url: av_url.clone(),
    };

    let xml = match http_get(ip, UPNP_PORT, &dmr_url) {
        Ok(x) if x.contains("AVTransport") => x,
        _ => {
            let (dmr2, rc2, av2, _) = resolve_upnp(ip, true);
            st.rc_url = rc2;
            st.av_url = av2;
            match http_get(ip, UPNP_PORT, &dmr2) {
                Ok(x) => x,
                Err(_) => return st,
            }
        }
    };
    st.online = true;
    if let Some(v) = xml_tag(&xml, "friendlyName") {
        st.name = v;
    }
    if let Some(v) = xml_tag(&xml, "modelName") {
        st.model = v;
    }
    if let Some(u) = service_control_url(&xml, "RenderingControl") {
        st.rc_url = u;
    }
    if let Some(u) = service_control_url(&xml, "AVTransport") {
        st.av_url = u;
    }
    st.volume = get_volume(ip, &st.rc_url).ok();
    st.muted = get_mute(ip, &st.rc_url).ok();
    let (act, src) = get_tv_activity(ip, &st.av_url);
    st.activity = act;
    st.source = src;
    st
}

// queries MainTVAgent2 + AVTransport to detect whether TV is in Browser, DLNA Playing, HDMI, or TV
pub fn get_tv_activity(ip: &str, av_url: &str) -> (String, String) {
    let bm_body = "<u:GetCurrentBrowserMode xmlns:u=\"urn:samsung.com:service:MainTVAgent2:1\"></u:GetCurrentBrowserMode>";
    if let Ok(res) = soap(ip, "/smp_4_", "urn:samsung.com:service:MainTVAgent2:1#GetCurrentBrowserMode", bm_body) {
        if xml_tag(&res, "Result").as_deref() == Some("OK") {
            return ("browser".to_string(), "Web Browser".to_string());
        }
    }
    let ti_body = "<u:GetTransportInfo xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID></u:GetTransportInfo>";
    if let Ok(res) = soap(ip, av_url, "urn:schemas-upnp-org:service:AVTransport:1#GetTransportInfo", ti_body) {
        if let Some(state) = xml_tag(&res, "CurrentTransportState") {
            if state == "PLAYING" || state == "TRANSITIONING" {
                return ("streaming".to_string(), "DLNA Media".to_string());
            }
        }
    }
    let src_body = "<u:GetCurrentExternalSource xmlns:u=\"urn:samsung.com:service:MainTVAgent2:1\"></u:GetCurrentExternalSource>";
    if let Ok(res) = soap(ip, "/smp_4_", "urn:samsung.com:service:MainTVAgent2:1#GetCurrentExternalSource", src_body) {
        if let Some(src) = xml_tag(&res, "CurrentExternalSource") {
            let clean = src.trim().to_string();
            if !clean.is_empty() {
                let low = clean.to_lowercase();
                if low.contains("hdmi") {
                    return ("hdmi".to_string(), clean);
                }
                if low == "tv" || low.contains("dtv") || low.contains("atv") {
                    return ("tv".to_string(), clean);
                }
                return ("other".to_string(), clean);
            }
        }
    }
    ("idle".to_string(), "Idle".to_string())
}

// keeps TV in 'display' (Live Browser Dashboard) or 'stream' (NVENC PC Mirror) when watchdog is enabled
pub fn watchdog_tick(ip: &str, target_mode: &str, skip_if_tv_or_hdmi: bool) -> String {
    let st = probe(ip, DEFAULT_MAC);
    if !st.online {
        return "tv offline".to_string();
    }
    if skip_if_tv_or_hdmi && (st.activity == "tv" || st.activity == "hdmi") {
        return format!("watchdog skipped ({})", st.source);
    }
    match target_mode {
        "stream" => {
            if st.activity == "streaming" && st.streaming {
                return "already streaming".to_string();
            }
            match stream_screen(ip) {
                Ok(()) => "watchdog started pc screen mirror".to_string(),
                Err(e) => format!("watchdog stream failed: {e}"),
            }
        }
        _ => {
            if st.activity == "browser" {
                return "already in live display".to_string();
            }
            match launch_dashboard(ip) {
                Ok(_) => "watchdog launched live display".to_string(),
                Err(e) => format!("watchdog display failed: {e}"),
            }
        }
    }
}

pub fn status_json(ip: &str, mac: &str) -> String {
    serde_json::to_string(&probe(ip, mac)).unwrap_or_else(|_| "{}".to_string())
}

pub fn get_volume(ip: &str, rc_url: &str) -> Result<u8, String> {
    let body = "<u:GetVolume xmlns:u=\"urn:schemas-upnp-org:service:RenderingControl:1\">\
        <InstanceID>0</InstanceID><Channel>Master</Channel></u:GetVolume>";
    let res = soap(ip, rc_url, "urn:schemas-upnp-org:service:RenderingControl:1#GetVolume", body)?;
    let val = xml_tag(&res, "CurrentVolume").ok_or("no CurrentVolume")?;
    val.trim().parse::<u8>().map_err(|e| e.to_string())
}

// tries UPnP SetVolume first (re-discovering UPnP path if stale); falls back to legacy TCP remote keys
pub fn set_volume(ip: &str, vol: u8) -> Result<(), String> {
    let v = vol.min(100);
    let body = format!(
        "<u:SetVolume xmlns:u=\"urn:schemas-upnp-org:service:RenderingControl:1\">\
         <InstanceID>0</InstanceID><Channel>Master</Channel><DesiredVolume>{v}</DesiredVolume></u:SetVolume>"
    );
    let (_, rc_url, _, _) = resolve_upnp(ip, false);
    if soap(ip, &rc_url, "urn:schemas-upnp-org:service:RenderingControl:1#SetVolume", &body).is_ok() {
        return Ok(());
    }
    let (_, rc_url2, _, _) = resolve_upnp(ip, true);
    if soap(ip, &rc_url2, "urn:schemas-upnp-org:service:RenderingControl:1#SetVolume", &body).is_ok() {
        return Ok(());
    }
    let cur = get_volume(ip, &rc_url2).unwrap_or(v);
    let key = if v >= cur { "KEY_VOLUP" } else { "KEY_VOLDOWN" };
    let steps = cur.abs_diff(v).min(5).max(1);
    for _ in 0..steps {
        send_key(ip, key)?;
        std::thread::sleep(Duration::from_millis(80));
    }
    Ok(())
}

pub fn get_mute(ip: &str, rc_url: &str) -> Result<bool, String> {
    let body = "<u:GetMute xmlns:u=\"urn:schemas-upnp-org:service:RenderingControl:1\">\
        <InstanceID>0</InstanceID><Channel>Master</Channel></u:GetMute>";
    let res = soap(ip, rc_url, "urn:schemas-upnp-org:service:RenderingControl:1#GetMute", body)?;
    let val = xml_tag(&res, "CurrentMute").ok_or("no CurrentMute")?;
    Ok(val.trim() == "1" || val.trim().eq_ignore_ascii_case("true"))
}

pub fn set_mute(ip: &str, muted: bool) -> Result<(), String> {
    let m = if muted { 1 } else { 0 };
    let body = format!(
        "<u:SetMute xmlns:u=\"urn:schemas-upnp-org:service:RenderingControl:1\">\
         <InstanceID>0</InstanceID><Channel>Master</Channel><DesiredMute>{m}</DesiredMute></u:SetMute>"
    );
    let (_, rc_url, _, _) = resolve_upnp(ip, false);
    if soap(ip, &rc_url, "urn:schemas-upnp-org:service:RenderingControl:1#SetMute", &body).is_ok() {
        return Ok(());
    }
    let (_, rc_url2, _, _) = resolve_upnp(ip, true);
    if soap(ip, &rc_url2, "urn:schemas-upnp-org:service:RenderingControl:1#SetMute", &body).is_ok() {
        return Ok(());
    }
    send_key(ip, "KEY_MUTE")
}

// legacy samsung tcp remote control protocol on port 55000
pub fn send_key(ip: &str, key: &str) -> Result<(), String> {
    let addr: SocketAddr = format!("{ip}:{REMOTE_PORT}")
        .parse()
        .map_err(|e| format!("bad ip: {e}"))?;
    let mut sock = TcpStream::connect_timeout(&addr, Duration::from_millis(1200))
        .map_err(|e| format!("tv remote connect: {e}"))?;
    let _ = sock.set_read_timeout(Some(Duration::from_millis(700)));
    let _ = sock.set_write_timeout(Some(Duration::from_millis(1000)));

    let local_ip = sock
        .local_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "192.168.100.4".to_string());
    let app = "iphone.iapp.samsung";

    let mut auth = vec![0x64u8, 0x00];
    push_b64_field(&mut auth, &local_ip);
    push_b64_field(&mut auth, "roomctl-pc");
    push_b64_field(&mut auth, "roomctl");
    let pkt1 = remote_packet(app, &auth);
    sock.write_all(&pkt1).map_err(|e| e.to_string())?;
    let mut tmp = [0u8; 256];
    let _ = sock.read(&mut tmp);

    let mut cmd = vec![0x00u8, 0x00, 0x00];
    push_b64_field(&mut cmd, key);
    let pkt2 = remote_packet(app, &cmd);
    sock.write_all(&pkt2).map_err(|e| e.to_string())?;
    let _ = sock.read(&mut tmp);
    Ok(())
}

fn push_b64_field(out: &mut Vec<u8>, s: &str) {
    let enc = b64(s.as_bytes());
    out.extend_from_slice(&(enc.len() as u16).to_le_bytes());
    out.extend_from_slice(enc.as_bytes());
}

fn remote_packet(app: &str, payload: &[u8]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(1 + 2 + app.len() + 2 + payload.len());
    pkt.push(0x00);
    pkt.extend_from_slice(&(app.len() as u16).to_le_bytes());
    pkt.extend_from_slice(app.as_bytes());
    pkt.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    pkt.extend_from_slice(payload);
    pkt
}

pub fn wake(mac: &str) -> Result<(), String> {
    let bytes: Vec<u8> = mac
        .split(|c| c == ':' || c == '-')
        .filter(|s| !s.is_empty())
        .map(|h| u8::from_str_radix(h, 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "invalid mac address".to_string())?;
    if bytes.len() != 6 {
        return Err("mac address must have 6 bytes".to_string());
    }
    let mut magic = vec![0xFFu8; 6];
    for _ in 0..16 {
        magic.extend_from_slice(&bytes);
    }
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    let _ = sock.send_to(&magic, "255.255.255.255:9");
    let _ = sock.send_to(&magic, "192.168.100.255:9");
    Ok(())
}

fn kill_live_ffmpeg() {
    if let Some(m) = LIVE_FFMPEG.get() {
        let mut g = match m.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        if let Some(mut child) = g.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn didl_metadata(url: &str, mime: &str, title: &str) -> String {
    let is_img = mime.starts_with("image/");
    let class = if is_img {
        "object.item.imageItem.photo"
    } else if mime.starts_with("audio/") {
        "object.item.audioItem.musicTrack"
    } else {
        "object.item.videoItem"
    };
    let proto = if mime == "image/png" {
        "http-get:*:image/png:DLNA.ORG_PN=PNG_LRG;DLNA.ORG_OP=01;DLNA.ORG_FLAGS=00f00000000000000000000000000000"
    } else if is_img {
        "http-get:*:image/jpeg:DLNA.ORG_PN=JPEG_LRG;DLNA.ORG_OP=01;DLNA.ORG_FLAGS=00f00000000000000000000000000000"
    } else if mime == "video/mp2t" || mime == "video/mpeg" {
        "http-get:*:video/mpeg:DLNA.ORG_PN=MPEG_TS_HD_NA;DLNA.ORG_OP=00;DLNA.ORG_CI=1;DLNA.ORG_FLAGS=01700000000000000000000000000000"
    } else {
        "http-get:*:video/mp4:DLNA.ORG_OP=01;DLNA.ORG_FLAGS=01700000000000000000000000000000"
    };
    let raw = format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
         <item id=\"0\" parentID=\"-1\" restricted=\"1\">\
         <dc:title>{title}</dc:title>\
         <upnp:class>{class}</upnp:class>\
         <res protocolInfo=\"{proto}\">{url}</res>\
         </item></DIDL-Lite>"
    );
    xml_escape(&raw)
}

pub fn cast_url_with_mime(ip: &str, url: &str, mime: &str, title: &str) -> Result<(), String> {
    let (_, _, mut av_url, _) = resolve_upnp(ip, false);
    let esc_url = xml_escape(url);
    let meta = didl_metadata(url, mime, title);
    let set_body = format!(
        "<u:SetAVTransportURI xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
         <InstanceID>0</InstanceID><CurrentURI>{esc_url}</CurrentURI>\
         <CurrentURIMetaData>{meta}</CurrentURIMetaData></u:SetAVTransportURI>"
    );
    let play_body = "<u:Play xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\">\
        <InstanceID>0</InstanceID><Speed>1</Speed></u:Play>";
    let stop_body = "<u:Stop xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID></u:Stop>";
    let _ = soap(ip, &av_url, "urn:schemas-upnp-org:service:AVTransport:1#Stop", stop_body);
    if soap(ip, &av_url, "urn:schemas-upnp-org:service:AVTransport:1#SetAVTransportURI", &set_body).is_err() {
        let (_, _, av2, _) = resolve_upnp(ip, true);
        av_url = av2;
        std::thread::sleep(Duration::from_millis(1200));
        soap(ip, &av_url, "urn:schemas-upnp-org:service:AVTransport:1#SetAVTransportURI", &set_body)?;
    }
    if soap(ip, &av_url, "urn:schemas-upnp-org:service:AVTransport:1#Play", play_body).is_err() {
        std::thread::sleep(Duration::from_millis(700));
        soap(ip, &av_url, "urn:schemas-upnp-org:service:AVTransport:1#Play", play_body)?;
    }
    Ok(())
}

pub fn cast_url(ip: &str, url: &str) -> Result<(), String> {
    kill_live_ffmpeg();
    let low = url.to_lowercase();
    let mime = if low.ends_with(".png") {
        "image/png"
    } else if low.ends_with(".jpg") || low.ends_with(".jpeg") {
        "image/jpeg"
    } else if low.ends_with(".ts") {
        "video/mpeg"
    } else {
        "video/mp4"
    };
    cast_url_with_mime(ip, url, mime, "roomctl")
}

pub fn cast_stop(ip: &str) -> Result<(), String> {
    kill_live_ffmpeg();
    if let Some(m) = CAST_SLOT.get() {
        match m.lock() {
            Ok(mut g) => *g = None,
            Err(e) => *e.into_inner() = None,
        }
    }
    let (_, _, av_url, _) = resolve_upnp(ip, false);
    let body = "<u:Stop xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID></u:Stop>";
    soap(ip, &av_url, "urn:schemas-upnp-org:service:AVTransport:1#Stop", body)?;
    Ok(())
}

pub fn cast_bytes(ip: &str, filename: &str, bytes: Vec<u8>) -> Result<(), String> {
    kill_live_ffmpeg();
    let ext = filename.rsplit('.').next().unwrap_or("jpg").to_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "ts" | "mpg" | "mpeg" => "video/mpeg",
        "mp3" => "audio/mpeg",
        _ => "image/jpeg",
    };
    ensure_cast_server();
    let slot = CAST_SLOT.get_or_init(|| Mutex::new(None));
    match slot.lock() {
        Ok(mut g) => *g = Some(CastSource::Bytes { mime: mime.to_string(), bytes }),
        Err(e) => *e.into_inner() = Some(CastSource::Bytes { mime: mime.to_string(), bytes }),
    }
    let local_ip = local_ip_for(ip);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let url = format!("http://{local_ip}:{CAST_PORT}/media_{stamp}.{ext}");
    cast_url_with_mime(ip, &url, mime, filename)
}

// official samsung MainTVAgent2 UPnP controls on /smp_4_
pub fn run_browser(ip: &str, url: &str) -> Result<(), String> {
    let esc = xml_escape(url);
    let body = format!(
        "<u:RunBrowser xmlns:u=\"urn:samsung.com:service:MainTVAgent2:1\">\
         <BrowserURL>{esc}</BrowserURL></u:RunBrowser>"
    );
    soap(ip, "/smp_4_", "urn:samsung.com:service:MainTVAgent2:1#RunBrowser", &body)?;
    Ok(())
}

pub fn stop_browser(ip: &str) -> Result<(), String> {
    let body = "<u:StopBrowser xmlns:u=\"urn:samsung.com:service:MainTVAgent2:1\"></u:StopBrowser>";
    soap(ip, "/smp_4_", "urn:samsung.com:service:MainTVAgent2:1#StopBrowser", body)?;
    Ok(())
}

pub fn set_av_off(ip: &str, off: bool) -> Result<(), String> {
    let val = if off { 1 } else { 0 };
    let body = format!(
        "<u:SetAVOff xmlns:u=\"urn:samsung.com:service:MainTVAgent2:1\">\
         <AVOff>{val}</AVOff></u:SetAVOff>"
    );
    soap(ip, "/smp_4_", "urn:samsung.com:service:MainTVAgent2:1#SetAVOff", &body)?;
    Ok(())
}

pub fn launch_dashboard(ip: &str) -> Result<String, String> {
    let url = display_url(ip);
    run_browser(ip, &url)?;
    // nudge focus off the top toolbar after load so samsung's auto-hide menu collapses cleanly
    let ip_owned = ip.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        let _ = send_key(&ip_owned, "KEY_DOWN");
    });
    Ok(url)
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "gif" => "image/gif",
        "jpg" | "jpeg" => "image/jpeg",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "ts" | "mpg" | "mpeg" => "video/mpeg",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        _ => "video/mp4",
    }
}

fn close_browser_if_open(ip: &str) {
    let bm = "<u:GetCurrentBrowserMode xmlns:u=\"urn:samsung.com:service:MainTVAgent2:1\"></u:GetCurrentBrowserMode>";
    if let Ok(res) = soap(ip, "/smp_4_", "urn:samsung.com:service:MainTVAgent2:1#GetCurrentBrowserMode", bm) {
        if xml_tag(&res, "Result").as_deref() == Some("OK") {
            let _ = stop_browser(ip);
            // samsung f5500 needs ~2s after StopBrowser before AVTransport accepts SetAVTransportURI
            std::thread::sleep(Duration::from_millis(2000));
        }
    }
}

// streams any local movie, video, audio or image straight from disk with HTTP Range seeking
pub fn cast_file_path(ip: &str, path_str: &str) -> Result<String, String> {
    let path = PathBuf::from(path_str.trim().trim_matches('"'));
    if !path.is_file() {
        return Err(format!("file not found: {}", path.display()));
    }
    kill_live_ffmpeg();
    close_browser_if_open(ip);
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("media.mp4")
        .to_string();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("mp4")
        .to_lowercase();
    let mime = mime_for_ext(&ext);
    ensure_cast_server();
    let slot = CAST_SLOT.get_or_init(|| Mutex::new(None));
    match slot.lock() {
        Ok(mut g) => *g = Some(CastSource::File { path, mime: mime.to_string() }),
        Err(e) => *e.into_inner() = Some(CastSource::File { path, mime: mime.to_string() }),
    }
    let local_ip = local_ip_for(ip);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let url = format!("http://{local_ip}:{CAST_PORT}/movie_{stamp}.{ext}");
    cast_url_with_mime(ip, &url, mime, &name)?;
    Ok(name)
}

pub fn pick_and_cast_file(ip: &str) -> Result<String, String> {
    let script = "Add-Type -AssemblyName System.Windows.Forms; \
        $d = New-Object System.Windows.Forms.OpenFileDialog; \
        $d.Title = 'Select Movie, Video, Audio or Photo for Samsung TV'; \
        $d.Filter = 'Media Files|*.mp4;*.mkv;*.avi;*.mov;*.webm;*.ts;*.mpg;*.mp3;*.flac;*.jpg;*.jpeg;*.png;*.gif|All Files|*.*'; \
        if ($d.ShowDialog() -eq 'OK') { [Console]::Out.Write($d.FileName) }";
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-STA", "-Command", script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if chosen.is_empty() {
        return Err("cancelled".to_string());
    }
    cast_file_path(ip, &chosen)
}

// streams live windows desktop (1280x720 30fps NVENC H.264 MPEG-TS) straight to TV
pub fn stream_screen(ip: &str) -> Result<(), String> {
    kill_live_ffmpeg();
    close_browser_if_open(ip);
    ensure_cast_server();
    let slot = CAST_SLOT.get_or_init(|| Mutex::new(None));
    match slot.lock() {
        Ok(mut g) => *g = Some(CastSource::LiveScreen),
        Err(e) => *e.into_inner() = Some(CastSource::LiveScreen),
    }
    let local_ip = local_ip_for(ip);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let url = format!("http://{local_ip}:{CAST_PORT}/live_{stamp}.ts");
    cast_url_with_mime(ip, &url, "video/mpeg", "PC Screen Mirror (NVENC)")
}

// renders a widescreen 1920x1080 (or animated 1280x720 mp4) HTML/CSS/JS template and casts it to TV
pub fn cast_html_template(
    ip: &str,
    html: &str,
    data: &[(String, String)],
    animated: bool,
) -> Result<(), String> {
    let mut filled = html.to_string();
    for (k, v) in data {
        filled = filled.replace(&format!("{{{{{}}}}}", k), v);
    }
    let browser = resolve_browser();
    if !animated {
        let html_path = std::env::temp_dir().join("roomctl_tv_tpl.html");
        let png_path = std::env::temp_dir().join("roomctl_tv_tpl.png");
        let _ = std::fs::remove_file(&png_path);
        std::fs::write(&html_path, filled).map_err(|e| e.to_string())?;
        render_shot(&browser, &html_path, &png_path, 1920, 1080, None, "tv")?;
        let png = std::fs::read(&png_path).map_err(|e| e.to_string())?;
        let img = image::load_from_memory(&png).map_err(|e| e.to_string())?;
        let rgb = img.to_rgb8();
        let jpg = crate::jpeg420::encode_rgb(rgb.as_raw(), rgb.width(), rgb.height(), 88);
        return cast_bytes(ip, "tv_template.jpg", jpg);
    }

    // animated 1280x720 looping mp4 (16 frames, 12fps, looped 10 times so TV plays smoothly)
    let dir = std::env::temp_dir().join("roomctl_tv_anim");
    let _ = std::fs::create_dir_all(&dir);
    let n = 16usize;
    let workers = 4usize;
    std::thread::scope(|s| {
        for w in 0..workers {
            let filled = &filled;
            let browser = &browser;
            let dir = &dir;
            s.spawn(move || {
                for i in (w..n).step_by(workers) {
                    let fhtml = filled
                        .replace("{{anim_t}}", &format!("{:.4}", i as f64 / n as f64))
                        .replace("{{anim_i}}", &i.to_string())
                        .replace("{{anim_n}}", &n.to_string());
                    let hp = dir.join(format!("f_{w}.html"));
                    let pp = dir.join(format!("frame_{i:02}.png"));
                    let _ = std::fs::remove_file(&pp);
                    let _ = std::fs::write(&hp, fhtml);
                    let _ = render_shot(browser, &hp, &pp, 1280, 720, Some(80 + i * 90), &format!("tv{w}"));
                }
            });
        }
    });

    let mp4_path = dir.join("tv_anim.mp4");
    let _ = std::fs::remove_file(&mp4_path);
    let mut ff = Command::new("ffmpeg");
    ff.args([
        "-y",
        "-stream_loop", "15",
        "-framerate", "12",
        "-i", &dir.join("frame_%02d.png").display().to_string(),
        "-c:v", "libx264",
        "-preset", "veryfast",
        "-pix_fmt", "yuv420p",
        "-movflags", "+faststart",
        &mp4_path.display().to_string(),
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        ff.creation_flags(0x0800_0000);
    }
    let out = ff.output().map_err(|e| format!("ffmpeg: {e}"))?;
    if !out.status.success() {
        return Err(format!("ffmpeg failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let mp4 = std::fs::read(&mp4_path).map_err(|e| e.to_string())?;
    cast_bytes(ip, "tv_anim.mp4", mp4)
}

fn render_shot(
    browser: &str,
    html_path: &Path,
    png_path: &Path,
    w: u32,
    h: u32,
    virtual_ms: Option<usize>,
    tag: &str,
) -> Result<(), String> {
    let abs = std::fs::canonicalize(html_path).unwrap_or_else(|_| html_path.to_path_buf());
    let s = abs.display().to_string();
    let clean = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let url = format!("file:///{}", clean.replace('\\', "/"));
    let prof = std::env::temp_dir().join(format!("roomctl_prof_{tag}"));
    let mut cmd = Command::new(browser);
    cmd.args([
        "--headless=new",
        "--no-sandbox",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        "--hide-scrollbars",
        &format!("--user-data-dir={}", prof.display()),
        &format!("--window-size={w},{h}"),
        &format!("--screenshot={}", png_path.display()),
    ]);
    if let Some(ms) = virtual_ms {
        cmd.arg(format!("--virtual-time-budget={ms}"));
    }
    cmd.arg(&url);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let _ = cmd.output().map_err(|e| e.to_string())?;
    if png_path.exists() {
        Ok(())
    } else {
        Err("tv template render failed".to_string())
    }
}

fn resolve_browser() -> String {
    for c in [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    ] {
        if Path::new(c).exists() {
            return c.to_string();
        }
    }
    "msedge.exe".to_string()
}

fn ensure_cast_server() {
    CAST_STARTED.get_or_init(|| {
        std::thread::spawn(|| {
            let Ok(listener) = TcpListener::bind(("0.0.0.0", CAST_PORT)) else {
                return;
            };
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || handle_cast_client(stream));
            }
        });
    });
}

fn parse_range(req: &str, total: u64) -> Option<(u64, u64)> {
    for line in req.lines() {
        if line.len() > 6 && line[..6].eq_ignore_ascii_case("range:") {
            let val = line[6..].trim();
            let spec = val.strip_prefix("bytes=")?;
            let (a, b) = spec.split_once('-')?;
            let start = a.trim().parse::<u64>().ok()?;
            if start >= total {
                return None;
            }
            let end = if b.trim().is_empty() {
                total.saturating_sub(1)
            } else {
                b.trim().parse::<u64>().ok()?.min(total.saturating_sub(1))
            };
            if end >= start {
                return Some((start, end));
            }
        }
    }
    None
}

// finds a windows loopback audio capture device (Stereo Mix / VB-Cable / virtual-audio-capturer) if enabled
fn find_loopback_audio_device() -> Option<String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stderr);
    for line in text.lines() {
        if !line.contains("(audio)") {
            continue;
        }
        let low = line.to_lowercase();
        if low.contains("stereo mix")
            || low.contains("cable output")
            || low.contains("virtual-audio-capturer")
            || low.contains("what u hear")
            || low.contains("wave out")
        {
            if let Some(a) = line.find('"') {
                if let Some(b) = line[a + 1..].find('"') {
                    return Some(line[a + 1..a + 1 + b].to_string());
                }
            }
        }
    }
    None
}

static STREAM_AUDIO_TV: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_stream_audio(target: &str) {
    let to_tv = !target.eq_ignore_ascii_case("pc");
    STREAM_AUDIO_TV.store(to_tv, std::sync::atomic::Ordering::Relaxed);
}

fn spawn_screen_ffmpeg(use_nvenc: bool) -> std::io::Result<Child> {
    let q = current_stream_quality();
    let (scale, fps, bitrate, maxrate, gop) = match q.as_str() {
        "1080p60" => ("scale=1920:1080:flags=lanczos", "60", "16000k", "22000k", "60"),
        "720p60" => ("scale=1280:720:flags=lanczos", "60", "8500k", "12000k", "60"),
        _ => ("scale=1920:1080:flags=lanczos", "30", "12000k", "18000k", "30"),
    };
    let mut ff = Command::new("ffmpeg");
    ff.args(["-f", "gdigrab", "-framerate", fps, "-draw_mouse", "1", "-i", "desktop"]);
    let audio_to_tv = STREAM_AUDIO_TV.load(std::sync::atomic::Ordering::Relaxed);
    if audio_to_tv {
        if let Some(dev) = find_loopback_audio_device() {
            ff.args(["-f", "dshow", "-i", &format!("audio={dev}")]);
        } else {
            ff.args(["-f", "lavfi", "-i", "anullsrc=channel_layout=stereo:sample_rate=48000"]);
        }
    } else {
        // PC audio mode: send silent AAC track to TV so speakers/headset on PC play with zero echo
        ff.args(["-f", "lavfi", "-i", "anullsrc=channel_layout=stereo:sample_rate=48000"]);
    }
    ff.args(["-vf", scale]);
    if use_nvenc {
        ff.args([
            "-c:v", "h264_nvenc",
            "-preset", "p4",
            "-tune", "ull",
            "-profile:v", "high",
            "-level", "4.1",
            "-rc", "vbr",
            "-cq", "19",
            "-b:v", bitrate,
            "-maxrate", maxrate,
            "-bufsize", "6000k",
            "-spatial-aq", "1",
            "-pix_fmt", "yuv420p",
            "-g", gop,
            "-bf", "0",
        ]);
    } else {
        ff.args([
            "-c:v", "libx264",
            "-preset", "veryfast",
            "-tune", "zerolatency",
            "-profile:v", "high",
            "-level", "4.1",
            "-b:v", bitrate,
            "-maxrate", maxrate,
            "-bufsize", "6000k",
            "-pix_fmt", "yuv420p",
            "-g", gop,
        ]);
    }
    ff.args([
        "-c:a", "aac",
        "-ar", "48000",
        "-ac", "2",
        "-b:a", "192k",
        "-f", "mpegts",
        "pipe:1",
    ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        ff.creation_flags(0x0800_0000);
    }
    ff.spawn()
}

fn handle_cast_client(mut s: TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut req_buf = [0u8; 2048];
    let n = s.read(&mut req_buf).unwrap_or(0);
    let req_str = String::from_utf8_lossy(&req_buf[..n]);
    let is_head = req_str.starts_with("HEAD ");

    enum Kind {
        Bytes(String, Vec<u8>),
        File(PathBuf, String),
        Live,
    }

    let slot = CAST_SLOT.get_or_init(|| Mutex::new(None));
    let kind = match slot.lock() {
        Ok(g) => match g.as_ref() {
            Some(CastSource::Bytes { mime, bytes }) => Some(Kind::Bytes(mime.clone(), bytes.clone())),
            Some(CastSource::File { path, mime }) => Some(Kind::File(path.clone(), mime.clone())),
            Some(CastSource::LiveScreen) => Some(Kind::Live),
            None => None,
        },
        Err(_) => None,
    };

    let Some(kind) = kind else {
        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };

    match kind {
        Kind::Bytes(mime, body) => {
            let mode = if mime.starts_with("image/") { "Interactive" } else { "Streaming" };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\ntransferMode.dlna.org: {mode}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(head.as_bytes());
            if !is_head {
                let _ = s.write_all(&body);
            }
            return;
        }
        Kind::File(path, mime) => {
            let Ok(mut file) = std::fs::File::open(&path) else {
                let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return;
            };
            let total = file.metadata().map(|m| m.len()).unwrap_or(0);
            let mode = if mime.starts_with("image/") { "Interactive" } else { "Streaming" };
            let (status, start, end) = match parse_range(&req_str, total) {
                Some((a, b)) => ("206 Partial Content", a, b),
                None => ("200 OK", 0, total.saturating_sub(1)),
            };
            let len = if total == 0 { 0 } else { end - start + 1 };
            let mut head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\ntransferMode.dlna.org: {mode}\r\n"
            );
            if status.starts_with("206") {
                head.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
            }
            head.push_str("Connection: close\r\n\r\n");
            if s.write_all(head.as_bytes()).is_err() || is_head || len == 0 {
                return;
            }
            if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
                return;
            }
            let mut left = len;
            let mut buf = vec![0u8; 256 * 1024];
            while left > 0 {
                let want = (left as usize).min(buf.len());
                let Ok(read_n) = file.read(&mut buf[..want]) else { break };
                if read_n == 0 {
                    break;
                }
                if s.write_all(&buf[..read_n]).is_err() {
                    break;
                }
                left -= read_n as u64;
            }
            return;
        }
        Kind::Live => {}
    }

    // live desktop stream over HTTP MPEG-TS (30fps NVIDIA NVENC with libx264 fallback)
    let head = "HTTP/1.1 200 OK\r\nContent-Type: video/mpeg\r\ntransferMode.dlna.org: Streaming\r\ncontentFeatures.dlna.org: DLNA.ORG_PN=MPEG_TS_HD_NA;DLNA.ORG_OP=00;DLNA.ORG_CI=1;DLNA.ORG_FLAGS=01700000000000000000000000000000\r\nConnection: close\r\n\r\n";
    if s.write_all(head.as_bytes()).is_err() || is_head {
        return;
    }

    kill_live_ffmpeg();
    let mut child = match spawn_screen_ffmpeg(true).or_else(|_| spawn_screen_ffmpeg(false)) {
        Ok(c) => c,
        Err(_) => return,
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        return;
    };
    let mut chunk = [0u8; 32768];
    let first = stdout.read(&mut chunk).unwrap_or(0);
    if first == 0 {
        let _ = child.kill();
        if let Ok(mut fallback) = spawn_screen_ffmpeg(false) {
            if let Some(mut fb_out) = fallback.stdout.take() {
                let lock = LIVE_FFMPEG.get_or_init(|| Mutex::new(None));
                match lock.lock() {
                    Ok(mut g) => *g = Some(fallback),
                    Err(e) => *e.into_inner() = Some(fallback),
                }
                loop {
                    match fb_out.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => {
                            if s.write_all(&chunk[..k]).is_err() {
                                break;
                            }
                        }
                    }
                }
                kill_live_ffmpeg();
            }
        }
        return;
    }
    let lock = LIVE_FFMPEG.get_or_init(|| Mutex::new(None));
    match lock.lock() {
        Ok(mut g) => *g = Some(child),
        Err(e) => *e.into_inner() = Some(child),
    }
    if s.write_all(&chunk[..first]).is_err() {
        kill_live_ffmpeg();
        return;
    }
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(k) => {
                if s.write_all(&chunk[..k]).is_err() {
                    break;
                }
            }
        }
    }
    kill_live_ffmpeg();
}

fn local_ip_for(target_ip: &str) -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect(format!("{target_ip}:{UPNP_PORT}")).is_ok() {
            if let Ok(addr) = sock.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "192.168.100.4".to_string()
}

fn http_get(ip: &str, port: u16, path: &str) -> Result<String, String> {
    let addr: SocketAddr = format!("{ip}:{port}").parse().map_err(|e| format!("addr: {e}"))?;
    let mut sock = TcpStream::connect_timeout(&addr, Duration::from_millis(600))
        .map_err(|e| e.to_string())?;
    let _ = sock.set_read_timeout(Some(Duration::from_millis(900)));
    let req = format!("GET {path} HTTP/1.0\r\nHost: {ip}:{port}\r\nConnection: close\r\n\r\n");
    sock.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let _ = sock.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).to_string();
    match text.find("\r\n\r\n") {
        Some(i) => Ok(text[i + 4..].to_string()),
        None => Ok(text),
    }
}

fn soap(ip: &str, path: &str, action: &str, inner: &str) -> Result<String, String> {
    let envelope = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body>{inner}</s:Body></s:Envelope>"
    );
    let addr: SocketAddr = format!("{ip}:{UPNP_PORT}").parse().map_err(|e| format!("addr: {e}"))?;
    let mut sock = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
        .map_err(|e| e.to_string())?;
    let _ = sock.set_read_timeout(Some(Duration::from_millis(1200)));
    let req = format!(
        "POST {path} HTTP/1.0\r\nHost: {ip}:{UPNP_PORT}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\nSOAPACTION: \"{action}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{envelope}",
        envelope.len()
    );
    sock.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let _ = sock.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).to_string();
    if text.contains("200 OK") {
        Ok(text)
    } else {
        Err(text.lines().next().unwrap_or("soap error").to_string())
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = xml.find(&open)? + open.len();
    let e = xml[s..].find(&close)?;
    Some(xml[s..s + e].trim().to_string())
}

fn service_control_url(xml: &str, service_name: &str) -> Option<String> {
    let idx = xml.find(service_name)?;
    xml_tag(&xml[idx..], "controlURL")
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let a = c[0] as u32;
        let b = *c.get(1).unwrap_or(&0) as u32;
        let d = *c.get(2).unwrap_or(&0) as u32;
        let n = (a << 16) | (b << 8) | d;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if c.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_local_tv_when_online() {
        let st = probe(DEFAULT_IP, DEFAULT_MAC);
        println!("TV probe: online={} name={} model={} vol={:?} muted={:?}", st.online, st.name, st.model, st.volume, st.muted);
        if st.online {
            assert!(!st.name.is_empty());
        }
    }

    #[test]
    fn live_display_server_serves_page_and_state() {
        let eng = Arc::new(engine::Engine::new(crate::config::Config::load()));
        start_display_server(eng);
        std::thread::sleep(Duration::from_millis(120));
        set_display_mode("aurora");

        let mut s = TcpStream::connect(("127.0.0.1", DISPLAY_PORT)).expect("connect display server");
        s.set_read_timeout(Some(Duration::from_secs(3))).ok();
        s.write_all(b"GET /state HTTP/1.0\r\nHost: localhost\r\n\r\n").unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(resp.contains("200 OK"), "unexpected /state response: {resp}");
        assert!(resp.contains("\"mode\":") && resp.contains("\"cpu_temp\":"), "missing fields in /state: {resp}");

        let mut s2 = TcpStream::connect(("127.0.0.1", DISPLAY_PORT)).expect("connect display server /");
        s2.set_read_timeout(Some(Duration::from_secs(3))).ok();
        s2.write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n").unwrap();
        let mut html = String::new();
        let _ = s2.read_to_string(&mut html);
        assert!(html.contains("200 OK") && html.contains("ROOMCTL"));
    }
}
