// mobile web remote & room hub server on 0.0.0.0:18767
// control pc mouse trackpad, keyboard, media/volume, tv templates, and all room/pc rgb from any phone browser

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::{ble, engine, pcrgb, plugins, session, tv};

pub const HUB_PORT: u16 = 18767;

static HUB_STARTED: OnceLock<()> = OnceLock::new();
static INPUT_DAEMON: OnceLock<Mutex<Option<(Child, ChildStdin)>>> = OnceLock::new();

pub fn hub_url() -> String {
    let ip = local_lan_ip();
    format!("http://{ip}:{HUB_PORT}")
}

fn local_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("192.168.100.35:7676").is_ok() || sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

pub fn start_hub_server(eng: Arc<engine::Engine>) {
    HUB_STARTED.get_or_init(|| {
        std::thread::spawn(move || {
            let Ok(listener) = TcpListener::bind(("0.0.0.0", HUB_PORT)) else {
                return;
            };
            for stream in listener.incoming().flatten() {
                let e = eng.clone();
                std::thread::spawn(move || handle_req(stream, &e));
            }
        });
    });
}

fn send_http(s: &mut TcpStream, ctype: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

fn handle_req(mut s: TcpStream, eng: &engine::Engine) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 8192];
    let n = s.read(&mut buf).unwrap_or(0);
    if n == 0 {
        return;
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let line = req.lines().next().unwrap_or("");
    let raw_path = line.split_whitespace().nth(1).unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");
    let body = req.split("\r\n\r\n").nth(1).unwrap_or("").trim();

    match path {
        "/" => send_http(&mut s, "text/html; charset=utf-8", MOBILE_HUB_HTML.as_bytes()),
        "/api/status" => {
            let snap = eng.monitor_snapshot();
            let data = engine::data_map(&snap, session::latest());
            let mut map = serde_json::Map::new();
            for (k, v) in data {
                map.insert(k, serde_json::Value::String(v));
            }
            map.insert("plugins".to_string(), serde_json::to_value(plugins::list_plugins()).unwrap_or(serde_json::Value::Null));
            let json = serde_json::Value::Object(map).to_string();
            send_http(&mut s, "application/json", json.as_bytes());
        }
        "/api/mouse" => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
                let act = v.get("action").and_then(|x| x.as_str()).unwrap_or("move");
                let dx = v.get("dx").and_then(|x| x.as_i64()).unwrap_or(0);
                let dy = v.get("dy").and_then(|x| x.as_i64()).unwrap_or(0);
                let _ = send_input_cmd(&format!("mouse {act} {dx} {dy}"));
            }
            send_http(&mut s, "application/json", b"{\"ok\":true}");
        }
        "/api/key" => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
                if let Some(key) = v.get("key").and_then(|x| x.as_str()) {
                    let _ = send_input_cmd(&format!("key {key}"));
                } else if let Some(txt) = v.get("text").and_then(|x| x.as_str()) {
                    let clean = txt.replace('\r', " ").replace('\n', " ");
                    let _ = send_input_cmd(&format!("type {clean}"));
                }
            }
            send_http(&mut s, "application/json", b"{\"ok\":true}");
        }
        "/api/tv" => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
                let ip = crate::prefs::get().tv_ip;
                if let Some(m) = v.get("mode").and_then(|x| x.as_str()) {
                    tv::set_display_mode(m);
                } else if let Some(act) = v.get("action").and_then(|x| x.as_str()) {
                    match act {
                        "launch" => { let _ = tv::launch_dashboard(&ip); }
                        "mirror" => { let _ = tv::stream_screen(&ip); }
                        "stop" => { let _ = tv::cast_stop(&ip); }
                        "power" => { let _ = tv::send_key(&ip, "KEY_POWEROFF"); }
                        "mute" => { let _ = tv::send_key(&ip, "KEY_MUTE"); }
                        "volup" => { let _ = tv::send_key(&ip, "KEY_VOLUP"); }
                        "voldown" => { let _ = tv::send_key(&ip, "KEY_VOLDOWN"); }
                        _ => {}
                    }
                }
            }
            send_http(&mut s, "application/json", b"{\"ok\":true}");
        }
        "/api/rgb" => {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
                if let Some(act) = v.get("action").and_then(|x| x.as_str()) {
                    match act {
                        "on" => {
                            for l in ble::list_lights() { let _ = ble::set_power(&l.mac, &l.family, true); }
                        }
                        "off" => {
                            for l in ble::list_lights() { let _ = ble::set_power(&l.mac, &l.family, false); }
                            let _ = pcrgb::set_all_rgb(0, 0, 0);
                        }
                        _ => {}
                    }
                } else if let Some(scene) = v.get("scene").and_then(|x| x.as_str()) {
                    let mut cfg = ble::get_scene_cfg();
                    cfg.mode = scene.to_string();
                    ble::set_scene_cfg(cfg);
                } else if let (Some(r), Some(g), Some(b)) = (
                    v.get("r").and_then(|x| x.as_u64()),
                    v.get("g").and_then(|x| x.as_u64()),
                    v.get("b").and_then(|x| x.as_u64()),
                ) {
                    let (r, g, b) = (r as u8, g as u8, b as u8);
                    let mut cfg = ble::get_scene_cfg();
                    cfg.mode = "manual".to_string();
                    ble::set_scene_cfg(cfg);
                    for l in ble::list_lights() { let _ = ble::set_rgb(&l.mac, &l.family, r, g, b); }
                    let _ = pcrgb::set_all_rgb(r, g, b);
                }
            }
            send_http(&mut s, "application/json", b"{\"ok\":true}");
        }
        _ => {
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    }
}

fn input_helper_exe() -> Result<PathBuf, String> {
    let dir = crate::prefs::state_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    let exe = dir.join("roomctl_input_v1.exe");
    if exe.exists() {
        return Ok(exe);
    }
    let cs = dir.join("roomctl_input_v1.cs");
    std::fs::write(&cs, INPUT_HELPER_CS).map_err(|e| e.to_string())?;
    let csc = r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe";
    let mut cmd = Command::new(csc);
    cmd.args([
        "/nologo",
        &format!("/out:{}", exe.display()),
        r"/r:System.Windows.Forms.dll",
        &cs.display().to_string(),
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stdout).to_string());
    }
    Ok(exe)
}

fn send_input_cmd(line: &str) -> Result<(), String> {
    let lock = INPUT_DAEMON.get_or_init(|| Mutex::new(None));
    let mut g = match lock.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if g.is_none() {
        let exe = input_helper_exe()?;
        let mut cmd = Command::new(exe);
        cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        *g = Some((child, stdin));
    }
    if let Some((_, stdin)) = g.as_mut() {
        if writeln!(stdin, "{line}").is_ok() && stdin.flush().is_ok() {
            return Ok(());
        }
    }
    *g = None;
    Err("input daemon restarted".to_string())
}

const INPUT_HELPER_CS: &str = r#"using System;
using System.Runtime.InteropServices;
using System.Windows.Forms;

class Program {
    [DllImport("user32.dll")] static extern void mouse_event(uint flags, int dx, int dy, int data, UIntPtr extra);
    [DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern bool LockWorkStation();

    [StructLayout(LayoutKind.Sequential)] struct POINT { public int X; public int Y; }

    static void TapVk(byte vk) { keybd_event(vk, 0, 0, UIntPtr.Zero); keybd_event(vk, 0, 2, UIntPtr.Zero); }

    static void Main() {
        string line;
        while ((line = Console.ReadLine()) != null) {
            try {
                if (line.StartsWith("mouse ")) {
                    var p = line.Split(' ');
                    string act = p[1];
                    int dx = p.Length > 2 ? int.Parse(p[2]) : 0;
                    int dy = p.Length > 3 ? int.Parse(p[3]) : 0;
                    if (act == "move") {
                        POINT pt; GetCursorPos(out pt); SetCursorPos(pt.X + dx, pt.Y + dy);
                    } else if (act == "left") {
                        mouse_event(0x02, 0, 0, 0, UIntPtr.Zero); mouse_event(0x04, 0, 0, 0, UIntPtr.Zero);
                    } else if (act == "right") {
                        mouse_event(0x08, 0, 0, 0, UIntPtr.Zero); mouse_event(0x10, 0, 0, 0, UIntPtr.Zero);
                    } else if (act == "scroll") {
                        mouse_event(0x0800, 0, 0, dy, UIntPtr.Zero);
                    }
                } else if (line.StartsWith("key ")) {
                    string k = line.Substring(4).Trim();
                    if (k == "play") TapVk(0xB3);
                    else if (k == "next") TapVk(0xB0);
                    else if (k == "prev") TapVk(0xB1);
                    else if (k == "volup") TapVk(0xAF);
                    else if (k == "voldown") TapVk(0xAE);
                    else if (k == "mute") TapVk(0xAD);
                    else if (k == "enter") TapVk(0x0D);
                    else if (k == "back") TapVk(0x08);
                    else if (k == "space") TapVk(0x20);
                    else if (k == "esc") TapVk(0x1B);
                    else if (k == "left") TapVk(0x25);
                    else if (k == "up") TapVk(0x26);
                    else if (k == "right") TapVk(0x27);
                    else if (k == "down") TapVk(0x28);
                    else if (k == "alttab") { keybd_event(0x12, 0, 0, UIntPtr.Zero); TapVk(0x09); keybd_event(0x12, 0, 2, UIntPtr.Zero); }
                    else if (k == "desktop") { keybd_event(0x5B, 0, 0, UIntPtr.Zero); TapVk(0x44); keybd_event(0x5B, 0, 2, UIntPtr.Zero); }
                    else if (k == "lock") LockWorkStation();
                } else if (line.StartsWith("type ")) {
                    string t = line.Substring(5);
                    SendKeys.SendWait(t.Replace("{", "{{").Replace("}", "}}").Replace("+", "{+}").Replace("^", "{^}").Replace("%", "{%}").Replace("~", "{~}"));
                }
            } catch {}
        }
    }
}
"#;

const MOBILE_HUB_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<title>Your Room Your Control</title>
<style>
  :root { --bg:#0b0d11; --surf:#13161d; --surf2:#1a1e28; --line:rgba(255,255,255,.08); --ink:#f3f5f8; --muted:#8c95a6; --acc:#22c55e; --blue:#38bdf8; }
  * { box-sizing:border-box; -webkit-tap-highlight-color:transparent; }
  body { margin:0; background:var(--bg); color:var(--ink); font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif; padding:16px 16px 84px; }
  header { display:flex; align-items:center; justify-content:space-between; margin-bottom:14px; }
  h1 { margin:0; font-size:17px; font-weight:600; letter-spacing:-.01em; }
  .vitals { font:500 12px ui-monospace,Consolas,monospace; color:var(--muted); background:var(--surf); border:1px solid var(--line); padding:6px 10px; border-radius:999px; }
  .tabs { position:fixed; left:12px; right:12px; bottom:12px; background:rgba(19,22,29,.92); backdrop-filter:blur(16px); border:1px solid var(--line); border-radius:16px; display:flex; padding:4px; gap:4px; z-index:20; }
  .tab { flex:1; border:0; background:none; color:var(--muted); padding:10px 6px; border-radius:12px; font-size:13px; font-weight:500; }
  .tab.on { background:var(--surf2); color:var(--ink); }
  .card { background:var(--surf); border:1px solid var(--line); border-radius:16px; padding:14px; margin-bottom:12px; }
  .title { font-size:12px; color:var(--muted); margin-bottom:10px; font-weight:500; }
  .pad { width:100%; height:240px; background:var(--surf2); border:1px solid var(--line); border-radius:14px; touch-action:none; display:flex; align-items:center; justify-content:center; color:var(--muted); font-size:13px; user-select:none; }
  .row { display:flex; gap:8px; margin-top:10px; }
  .grid2 { display:grid; grid-template-columns:1fr 1fr; gap:8px; }
  .grid3 { display:grid; grid-template-columns:1fr 1fr 1fr; gap:8px; }
  button.btn { min-height:44px; border:1px solid var(--line); background:var(--surf2); color:var(--ink); border-radius:12px; font-size:14px; font-weight:500; padding:0 12px; }
  button.btn.primary { background:var(--ink); color:#0b0d11; border-color:transparent; }
  button.btn:active { transform:scale(.97); opacity:.85; }
  input.field { flex:1; min-height:44px; background:var(--surf2); border:1px solid var(--line); color:var(--ink); border-radius:12px; padding:0 12px; font-size:14px; }
  .sec[hidden] { display:none; }
</style>
</head>
<body>
<header>
  <h1>Your Room Your Control</h1>
  <div class="vitals" id="vit">CPU -° · GPU -°</div>
</header>

<section class="sec" id="s-pc">
  <div class="card">
    <div class="title">Touchpad · Drag to move, tap to click</div>
    <div class="pad" id="pad">Touch &amp; drag here</div>
    <div class="row">
      <button class="btn" style="flex:1" onclick="mAct('left')">Left Click</button>
      <button class="btn" style="flex:1" onclick="mAct('right')">Right Click</button>
      <button class="btn" onclick="mScroll(180)">▲</button>
      <button class="btn" onclick="mScroll(-180)">▼</button>
    </div>
  </div>
  <div class="card">
    <div class="title">Keyboard &amp; Shortcuts</div>
    <div class="row" style="margin-top:0">
      <input class="field" id="kb" placeholder="Type text to PC...">
      <button class="btn primary" onclick="sendText()">Send</button>
    </div>
    <div class="grid3" style="margin-top:10px">
      <button class="btn" onclick="k('enter')">Enter</button>
      <button class="btn" onclick="k('back')">Backspace</button>
      <button class="btn" onclick="k('space')">Space</button>
      <button class="btn" onclick="k('esc')">Esc</button>
      <button class="btn" onclick="k('alttab')">Alt+Tab</button>
      <button class="btn" onclick="k('desktop')">Desktop</button>
    </div>
  </div>
</section>

<section class="sec" id="s-media" hidden>
  <div class="card">
    <div class="title">PC Media &amp; Volume</div>
    <div class="grid3">
      <button class="btn" onclick="k('prev')">Prev</button>
      <button class="btn primary" onclick="k('play')">Play / Pause</button>
      <button class="btn" onclick="k('next')">Next</button>
    </div>
    <div class="grid3" style="margin-top:10px">
      <button class="btn" onclick="k('voldown')">Vol -</button>
      <button class="btn" onclick="k('mute')">Mute</button>
      <button class="btn" onclick="k('volup')">Vol +</button>
    </div>
  </div>
  <div class="card">
    <div class="title">PC Quick Actions</div>
    <div class="grid2">
      <button class="btn" onclick="k('left')">◀ Back 5s</button>
      <button class="btn" onclick="k('right')">Fwd 5s ▶</button>
      <button class="btn" onclick="k('desktop')">Show Desktop</button>
      <button class="btn" onclick="k('lock')">Lock PC</button>
    </div>
  </div>
</section>

<section class="sec" id="s-room" hidden>
  <div class="card">
    <div class="title">All Room &amp; PC RGB Lights</div>
    <div class="grid2">
      <button class="btn primary" onclick="rgb({action:'on'})">Lights On</button>
      <button class="btn" onclick="rgb({action:'off'})">Lights Off</button>
      <button class="btn" onclick="rgb({scene:'ambilight'})">Screen Sync</button>
      <button class="btn" onclick="rgb({scene:'emerald_breathe'})">Emerald Breathe</button>
      <button class="btn" onclick="rgb({scene:'cyber_wave'})">Cyber Wave</button>
      <button class="btn" onclick="rgb({scene:'thermal'})">CPU Thermal</button>
    </div>
    <div class="row">
      <input type="color" id="col" value="#00ff04" style="width:52px;height:44px;border:0;background:none">
      <button class="btn primary" style="flex:1" onclick="sendCol()">Apply Color to Room &amp; PC</button>
    </div>
  </div>
  <div class="card">
    <div class="title">Samsung TV Control</div>
    <div class="grid2">
      <button class="btn primary" onclick="tv({action:'launch'})">Open Dashboard</button>
      <button class="btn" onclick="tv({action:'mirror'})">Mirror PC</button>
      <button class="btn" onclick="tv({mode:'neongreen'})">Neon Green 3D</button>
      <button class="btn" onclick="tv({mode:'audioreactor'})">Audio Reactor</button>
      <button class="btn" onclick="tv({mode:'mission'})">Mission Control</button>
      <button class="btn" onclick="tv({action:'power'})">TV Power Off</button>
    </div>
  </div>
</section>

<nav class="tabs">
  <button class="tab on" data-t="pc">Trackpad</button>
  <button class="tab" data-t="media">Media</button>
  <button class="tab" data-t="room">Room</button>
</nav>

<script>
const post = (u, d) => fetch(u, { method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify(d) }).catch(()=>{});
const k = (key) => post('/api/key', { key });
const mAct = (action) => post('/api/mouse', { action, dx:0, dy:0 });
const mScroll = (dy) => post('/api/mouse', { action:'scroll', dx:0, dy });
const tv = (d) => post('/api/tv', d);
const rgb = (d) => post('/api/rgb', d);
function sendText() { const el = document.getElementById('kb'); if (el.value) { post('/api/key', { text: el.value }); el.value = ''; } }
function sendCol() {
  const h = document.getElementById('col').value.replace('#','');
  rgb({ r:parseInt(h.slice(0,2),16), g:parseInt(h.slice(2,4),16), b:parseInt(h.slice(4,6),16) });
}
document.querySelectorAll('.tab').forEach(b => b.onclick = () => {
  document.querySelectorAll('.tab').forEach(x => x.classList.toggle('on', x === b));
  document.querySelectorAll('.sec').forEach(s => s.hidden = s.id !== 's-' + b.dataset.t);
});
let lx = 0, ly = 0, moved = false;
const pad = document.getElementById('pad');
pad.addEventListener('touchstart', e => { const t = e.touches[0]; lx = t.clientX; ly = t.clientY; moved = false; }, {passive:true});
pad.addEventListener('touchmove', e => {
  const t = e.touches[0];
  const dx = Math.round((t.clientX - lx) * 1.9), dy = Math.round((t.clientY - ly) * 1.9);
  lx = t.clientX; ly = t.clientY;
  if (Math.abs(dx) + Math.abs(dy) > 1) { moved = true; post('/api/mouse', { action:'move', dx, dy }); }
}, {passive:true});
pad.addEventListener('touchend', () => { if (!moved) mAct('left'); });
async function poll() {
  try {
    const r = await (await fetch('/api/status')).json();
    document.getElementById('vit').textContent = 'CPU ' + r.cpu_temp + '° · GPU ' + r.gpu_temp + '° · RAM ' + r.ram_pct + '%';
  } catch {}
}
poll(); setInterval(poll, 2500);
</script>
</body>
</html>
"##;
