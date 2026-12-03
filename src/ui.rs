// local dashboard over http, std only, one request at a time

use std::io::{Read, Write};
use std::net::TcpListener;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::OnceLock;
use std::thread;

use crate::config::Config;
use crate::device;
use crate::engine::Engine;

pub const PORT: u16 = 8321;

static DEVICE: OnceLock<String> = OnceLock::new();

pub fn serve(cfg: &Config) {
    let engine = Arc::new(Engine::new(cfg.clone()));
    let e = engine.clone();
    thread::spawn(move || e.run());
    engine.set_running(true);

    let listener = match TcpListener::bind(("127.0.0.1", PORT)) {
        Ok(l) => l,
        Err(e) => {
            println!("ui: {e}");
            return;
        }
    };
    println!("ui: http://127.0.0.1:{PORT}");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let (method, target, body) = match read_request(&mut stream) {
            Some(r) => r,
            None => continue,
        };
        let (code, ctype, res) = route(&engine, &method, &target, &body);
        let head = format!(
            "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            res.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&res);
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let mut buf = vec![0u8; 8192];
    let n = stream.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let data = &buf[..n];
    let head_end = data.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&data[..head_end]).to_string();
    let line = head.lines().next().unwrap_or("").to_string();
    let mut parts = line.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let cl = head
        .lines()
        .find(|l| l.to_lowercase().starts_with("content-length:"))
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < cl {
        let r = match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(r) => r,
        };
        body.extend_from_slice(&buf[..r]);
    }
    Some((method, path, body))
}

fn route(engine: &Engine, method: &str, target: &str, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
    let path = target.split('?').next().unwrap_or(target);
    let q = query(target);
    match (method, path) {
        ("GET", "/") => (200, "text/html", PAGE.as_bytes().to_vec()),
        ("GET", "/api/status") => ok(engine.status_json()),
        ("GET", "/api/monitor") => ok(engine.monitor_json()),
        ("GET", "/api/history") => {
            let ids: Vec<String> = param(&q, "ids")
                .map(|v| v.split(',').map(|x| x.to_string()).collect())
                .unwrap_or_default();
            ok(engine.history_json(&ids))
        }
        ("POST", "/api/layout") => {
            if !engine.set_layout(&String::from_utf8_lossy(body)) {
                return err(400, "bad layout json");
            }
            ok("{\"ok\":true}".to_string())
        }
        ("GET", "/api/device") => ok(device_json()),
        ("GET", "/api/frame") => {
            let frame = engine.preview();
            if frame.is_empty() {
                return err(404, "no frame yet");
            }
            (200, "image/jpeg", frame)
        }
        ("POST", "/api/engine") => {
            let on = match param(&q, "on") {
                Some(v) if v == "1" || v == "true" => true,
                Some(v) if v == "0" || v == "false" => false,
                _ => return err(400, "on must be 0 or 1"),
            };
            engine.set_running(on);
            ok(format!("{{\"ok\":true,\"running\":{on}}}"))
        }
        ("POST", "/api/scene") => {
            let name = match param(&q, "name") {
                Some(n) => n.clone(),
                None => return err(400, "name is required"),
            };
            if !engine.set_scene(&name) {
                return err(404, "scene not found");
            }
            ok(format!("{{\"ok\":true,\"scene\":\"{name}\"}}"))
        }
        ("POST", "/api/tick") => {
            let ms = match param(&q, "ms").and_then(|v| v.parse().ok()) {
                Some(v) => v,
                None => return err(400, "ms must be a number"),
            };
            engine.set_tick(ms);
            ok(format!("{{\"ok\":true,\"tick_ms\":{ms}}}"))
        }
        ("GET", "/api/scenes") => {
            engine.rescan();
            ok(engine.scenes_json())
        }
        _ => err(404, "not found"),
    }
}

// cached so opening the detail page does not touch the bus again
fn device_json() -> String {
    if let Some(s) = DEVICE.get() {
        return s.clone();
    }
    let (uuid, firmware, error) = match device::Mystique::open() {
        Ok(mut dev) => {
            let u = dev.uuid().ok();
            let v = dev.draw_version().unwrap_or(0);
            dev.close();
            (u, v, String::new())
        }
        Err(e) => (None, 0, e.to_string()),
    };
    let info = format!(
        "{{\"uuid\":{},\"firmware\":{},\"usb\":\"{:04x}:{:04x}\",\"error\":\"{}\"}}",
        match &uuid {
            Some(u) => format!("\"{u}\""),
            None => "null".to_string(),
        },
        firmware,
        device::VID,
        device::PID,
        error
    );
    if !error.is_empty() {
        return info;
    }
    let _ = DEVICE.set(info.clone());
    info
}

fn query(target: &str) -> Vec<(String, String)> {
    match target.split_once('?') {
        Some((_, q)) => q
            .split('&')
            .filter_map(|p| {
                let (k, v) = p.split_once('=')?;
                Some((k.to_string(), v.to_string()))
            })
            .collect(),
        None => Vec::new(),
    }
}

fn param<'a>(q: &'a [(String, String)], key: &str) -> Option<&'a String> {
    q.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn ok(body: String) -> (u16, &'static str, Vec<u8>) {
    (200, "application/json", body.into_bytes())
}

fn err(code: u16, msg: &str) -> (u16, &'static str, Vec<u8>) {
    (code, "application/json", format!("{{\"error\":\"{msg}\"}}").into_bytes())
}

const PAGE: &str = r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>roomctl</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link href="https://fonts.googleapis.com/css2?family=Space+Grotesk:wght@400;500&family=IBM+Plex+Mono&display=swap" rel="stylesheet">
<style>
  :root {
    --bg: #101418; --surface: #181d24; --raised: #1d232c; --text: #e6ebf3;
    --text2: #b3bdca; --muted: #8491a0; --accent: #e9a23b; --cold: #5b8cff;
    --hot: #d0544e; --line: rgba(230, 235, 243, 0.08);
    --sans: 'Space Grotesk', 'Segoe UI', sans-serif;
    --mono: 'IBM Plex Mono', Consolas, monospace;
  }
  * { box-sizing: border-box; }
  html, body { margin: 0; height: 100%; background: var(--bg); color: var(--text); font-family: var(--sans); }
  body { font-variant-numeric: tabular-nums; }
  .shell { display: flex; min-height: 100vh; }
  .nav { width: 240px; flex-shrink: 0; padding: 24px 16px; border-right: 1px solid var(--line); }
  .brand { display: flex; align-items: center; gap: 8px; font-size: 15px; font-weight: 500; margin-bottom: 24px; }
  .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--muted); flex-shrink: 0; }
  .dot.live { background: var(--accent); animation: pulse 2s infinite; }
  @keyframes pulse { 50% { opacity: 0.4; } }
  @media (prefers-reduced-motion: reduce) { .dot.live { animation: none; } }
  .tab { display: flex; align-items: center; gap: 8px; padding: 8px 12px; border-radius: 8px;
    color: var(--text2); text-decoration: none; font-size: 14px; transition: background 0.15s, color 0.15s; }
  .tab + .tab { margin-top: 4px; }
  .tab:hover { background: var(--surface); color: var(--text); }
  .tab:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .tab[aria-current="page"] { background: var(--raised); color: var(--text); }
  .tab .mark { width: 4px; height: 14px; border-radius: 2px; background: var(--line); flex-shrink: 0; }
  .tab[aria-current="page"] .mark { background: var(--accent); }
  .foot { margin-top: 24px; color: var(--muted); font-size: 12px; font-family: var(--mono); }
  main { flex: 1; padding: 24px; max-width: 1440px; }
  .phead { display: flex; align-items: baseline; justify-content: space-between; gap: 16px; margin-bottom: 20px; }
  h1 { margin: 0; font-size: 18px; font-weight: 500; }
  .src { color: var(--muted); font-size: 12px; font-family: var(--mono); display: flex; gap: 16px; flex-wrap: wrap; }
  .src i { font-style: normal; }
  .src .ok { color: var(--text2); }
  .src .bad { color: var(--hot); }

  .mon { display: grid; grid-template-columns: 320px 1fr; gap: 24px; align-items: start; }
  .palette { background: var(--surface); border: 1px solid var(--line); border-radius: 16px; padding: 16px; }
  .group h2 { margin: 0 0 8px 0; font-size: 13px; font-weight: 500; color: var(--text2); }
  .group + .group { margin-top: 16px; }
  .mrow { display: flex; align-items: center; gap: 8px; min-height: 32px; }
  .mrow .name { flex: 1; font-size: 13px; color: var(--text2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .mrow .val { font-family: var(--mono); font-size: 12px; color: var(--muted); }
  .mrow button { background: none; border: 1px solid var(--line); border-radius: 8px; color: var(--text2);
    font: inherit; font-size: 12px; padding: 4px 10px; cursor: pointer; transition: color 0.15s, border-color 0.15s; }
  .mrow button:hover { color: var(--accent); border-color: var(--accent); }
  .mrow button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }

  .board { display: grid; grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); gap: 16px; }
  .empty { grid-column: 1 / -1; color: var(--muted); font-size: 13px; padding: 24px;
    background: var(--surface); border: 1px dashed var(--line); border-radius: 12px; }
  .w { background: var(--surface); border: 1px solid var(--line); border-radius: 12px; padding: 20px;
    cursor: grab; transition: border-color 0.15s; }
  .w.dragging { border-color: var(--accent); }
  .w.lg { grid-column: span 2; }
  .whead { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
  .wtitle { font-size: 13px; color: var(--text2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .gear { background: none; border: 0; color: var(--muted); font: inherit; font-size: 12px; cursor: pointer; padding: 2px 6px; }
  .gear:hover { color: var(--text); }
  .gear:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .wval { margin-top: 8px; font-family: var(--mono); font-size: 22px; color: var(--text); }
  .w.md .wval { font-size: 24px; }
  .w.lg .wval { font-size: 28px; }
  .wunit { color: var(--muted); font-size: 12px; margin-left: 4px; }
  .spark { margin-top: 12px; width: 100%; height: 26px; }
  .w.sm .spark { height: 18px; }
  .w.lg .spark { height: 36px; }
  .spark polyline { fill: none; stroke: var(--accent); stroke-width: 2; }
  .spark line { stroke: var(--line); stroke-width: 1; }
  .wedit { margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--line); display: flex;
    flex-wrap: wrap; gap: 8px; align-items: center; }
  .wedit input { background: var(--raised); border: 1px solid var(--line); border-radius: 8px; color: var(--text);
    font: inherit; font-size: 13px; padding: 6px 8px; min-width: 120px; }
  .wedit input:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .seg { display: flex; gap: 4px; }
  .seg button { background: var(--raised); border: 1px solid var(--line); border-radius: 8px; color: var(--text2);
    font: inherit; font-size: 12px; padding: 4px 8px; cursor: pointer; }
  .seg button.on { background: var(--accent); border-color: var(--accent); color: #141414; }
  .seg button:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }

  .panel { background: var(--surface); border: 1px solid var(--line); border-radius: 16px; padding: 20px; max-width: 640px; }
  .panel h2 { margin: 0 0 12px 0; font-size: 14px; font-weight: 500; }
  .rows { display: flex; flex-direction: column; }
  .row { display: flex; align-items: baseline; justify-content: space-between; gap: 12px; min-height: 32px; }
  .row dt, .row .k { color: var(--muted); font-size: 13px; }
  .row dd, .row .v { margin: 0; font-family: var(--mono); font-size: 13px; color: var(--text); word-break: break-all; }
  .grid { display: grid; grid-template-columns: repeat(9, 1fr); gap: 8px; margin-top: 16px; }
  .cell { background: var(--surface); border: 1px solid var(--line); border-radius: 8px; padding: 8px 4px;
    text-align: center; font-family: var(--mono); font-size: 11px; color: var(--muted); min-height: 32px; }
  .cell.full { color: var(--text); border-color: var(--line); }
  .mirror { background: var(--surface); border: 1px solid var(--line); border-radius: 16px; padding: 20px; margin-top: 20px; }
  .mirror img { width: 100%; max-width: 360px; aspect-ratio: 480/640; border-radius: 8px; background: #0a0d11; object-fit: contain; }
  button.act { background: var(--raised); color: var(--text); border: 1px solid var(--line); border-radius: 8px;
    padding: 8px 12px; font: inherit; font-size: 13px; cursor: pointer; transition: background 0.15s; }
  button.act:hover { background: var(--line); }
  button.act:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  button.act.on { background: var(--accent); border-color: var(--accent); color: #141414; }
  .scenes { display: flex; flex-wrap: wrap; gap: 8px; }
  .field { display: flex; align-items: center; gap: 12px; min-height: 40px; }
  .field label { color: var(--muted); font-size: 13px; min-width: 120px; }
  .field input[type="number"], .field input[type="text"] { flex: 1; background: var(--raised); border: 1px solid var(--line);
    border-radius: 8px; color: var(--text); font: inherit; font-size: 13px; padding: 8px 10px; }
  .field input:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .status { margin-top: 20px; color: var(--muted); font-size: 13px; font-family: var(--mono); }

  @media (max-width: 900px) {
    .shell { flex-direction: column; }
    .nav { width: 100%; border-right: 0; border-bottom: 1px solid var(--line); }
    .nav nav { display: flex; gap: 4px; flex-wrap: wrap; }
    .tab + .tab { margin-top: 0; }
    .mon { grid-template-columns: 1fr; }
    .board { grid-template-columns: repeat(auto-fill, minmax(160px, 1fr)); }
    .w.lg { grid-column: span 2; }
    main { padding: 16px; }
  }
</style>
</head>
<body>
<div class="shell">
  <aside class="nav">
    <div class="brand"><span class="dot" id="dot" aria-hidden="true"></span>roomctl</div>
    <nav aria-label="pages">
      <a class="tab" href="#device" data-page="device"><span class="mark"></span>Device</a>
      <a class="tab" href="#detail" data-page="detail"><span class="mark"></span>Detail</a>
      <a class="tab" href="#settings" data-page="settings"><span class="mark"></span>Settings</a>
      <a class="tab" href="#monitor" data-page="monitor"><span class="mark"></span>Monitoring</a>
    </nav>
    <div class="foot" id="foot"></div>
  </aside>
  <main>
    <section class="page" id="page-monitor" hidden>
      <div class="phead"><h1>Monitoring</h1><div class="src" id="src"></div></div>
      <div class="mon">
        <aside class="palette" id="palette" aria-label="metrics"></aside>
        <section class="board" id="board" aria-label="pinned widgets"></section>
      </div>
    </section>
    <section class="page" id="page-device" hidden>
      <div class="phead"><h1>Device</h1><div class="src" id="devsrc"></div></div>
      <div class="scenes" id="scenes"></div>
      <div class="grid" id="slots"></div>
      <div class="mirror"><img id="frame" alt="what the panel shows right now"></div>
      <div class="status" id="status">device idle</div>
    </section>
    <section class="page" id="page-detail" hidden>
      <div class="phead"><h1>Device detail</h1></div>
      <dl class="panel rows" id="detail"></dl>
    </section>
    <section class="page" id="page-settings" hidden>
      <div class="phead"><h1>Settings</h1></div>
      <div class="panel">
        <h2>Monitoring</h2>
        <div class="field"><label for="poll">Poll seconds</label><input type="number" id="poll" min="2" max="300"></div>
        <div class="field"><label for="lhmurl">LHM url</label><input type="text" id="lhmurl"></div>
        <div class="field"><label for="lhmon">LHM enabled</label><input type="checkbox" id="lhmon"></div>
        <div class="field"><button class="act" id="save">Save settings</button></div>
        <p class="status" id="setsave"></p>
      </div>
      <p class="status">the lhm source is the only one that sees motherboard voltages and fans. it needs LibreHardwareMonitor running with its remote web server enabled</p>
    </section>
  </main>
</div>
<script>
const GROUPS = ['system', 'thermal', 'voltage', 'fan', 'load', 'clock', 'storage', 'network', 'power', 'gpu', 'other'];
const state = { tab: 'monitor', metrics: {}, widgets: [], pollMs: 5000, timer: null };
let dragEl = null;

const $ = (id) => document.getElementById(id);
const fmt = (v) => {
  if (v === null || v === undefined) return '-';
  if (Math.abs(v) >= 100) return Math.round(v);
  const r = Math.round(v * 100) / 100;
  return r % 1 ? r.toFixed(2) : r;
};
const titleOf = (m) => m.title || m.name || m.id.split('.').pop();

function tabFromHash() {
  const h = location.hash.replace('#', '');
  if (['device', 'detail', 'settings', 'monitor'].includes(h)) state.tab = h;
}

function showTab() {
  document.querySelectorAll('.tab').forEach(t => {
    t.setAttribute('aria-current', t.dataset.page === state.tab ? 'page' : 'false');
  });
  document.querySelectorAll('.page').forEach(p => p.hidden = true);
  $('page-' + state.tab).hidden = false;
  if (state.tab === 'detail') loadDetail();
  if (state.tab === 'settings') loadSettings();
  if (state.tab === 'monitor') refresh();
  if (state.tab === 'device') refresh();
}
window.addEventListener('hashchange', () => { tabFromHash(); showTab(); });

async function api(path, opts) {
  const r = await fetch(path, opts);
  return r.json();
}

async function refresh() {
  if (state.tab !== 'monitor' && state.tab !== 'device') return;
  try {
    const j = await api('/api/monitor');
    state.metrics = {};
    for (const m of j.metrics) state.metrics[m.id] = m;
    state.widgets = j.widgets;
    $('dot').classList.toggle('live', j.running);
    $('foot').textContent = 'poll ' + j.poll_seconds + 's · to ' + j.sink;
    if (state.tab === 'monitor') {
      renderSrc(j);
      renderPalette();
      renderBoard();
    } else {
      $('devsrc').textContent = 'to ' + j.sink;
    }
  } catch (e) {
    if (state.tab === 'monitor') $('src').textContent = 'connection lost';
    else $('status').textContent = 'connection lost';
  }
  if (state.tab === 'device') status();
  if (state.tab === 'monitor') history();
}

async function status() {
  try {
    const j = await api('/api/status');
    $('dot').classList.toggle('live', j.running);
    $('status').textContent = j.status;
    const scenes = $('scenes');
    scenes.innerHTML = '';
    for (const s of j.scenes) {
      const b = document.createElement('button');
      b.className = 'act' + (s.active ? ' on' : '');
      b.textContent = s.name;
      b.onclick = () => post('/api/scene?name=' + encodeURIComponent(s.name));
      scenes.appendChild(b);
    }
    const cells = $('slots').querySelectorAll('.cell');
    for (let i = 0; i < cells.length; i++) {
      cells[i].textContent = j.slots[i] || i;
      cells[i].classList.toggle('full', !!j.slots[i]);
    }
    $('frame').src = '/api/frame?t=' + Date.now();
  } catch (e) {}
}

function renderSrc(j) {
  const src = $('src');
  src.innerHTML = '';
  for (const s of j.sources) {
    const i = document.createElement('i');
    i.className = s.error ? 'bad' : 'ok';
    i.textContent = s.name;
    src.appendChild(i);
  }
}

function renderPalette() {
  const p = $('palette');
  p.innerHTML = '';
  for (const g of GROUPS) {
    const list = Object.values(state.metrics).filter(m => m.group === g);
    if (!list.length) continue;
    const sec = document.createElement('div');
    sec.className = 'group';
    const h = document.createElement('h2');
    h.textContent = g;
    sec.appendChild(h);
    for (const m of list) {
      const row = document.createElement('div');
      row.className = 'mrow';
      const name = document.createElement('span');
      name.className = 'name';
      name.textContent = m.name || m.id;
      const val = document.createElement('span');
      val.className = 'val';
      val.textContent = fmt(m.value);
      const b = document.createElement('button');
      b.textContent = 'pin';
      b.onclick = () => pin(m.id);
      row.append(name, val, b);
      sec.appendChild(row);
    }
    p.appendChild(sec);
  }
}

function renderBoard() {
  const board = $('board');
  board.innerHTML = '';
  if (!state.widgets.length) {
    const e = document.createElement('div');
    e.className = 'empty';
    e.textContent = 'nothing pinned. pick a metric on the left';
    board.appendChild(e);
    return;
  }
  for (const w of state.widgets) {
    const m = state.metrics[w.id];
    if (!m) continue;
    const card = document.createElement('article');
    card.className = 'w ' + w.size;
    card.draggable = true;
    card.dataset.id = w.id;
    const head = document.createElement('div');
    head.className = 'whead';
    const title = document.createElement('span');
    title.className = 'wtitle';
    title.textContent = w.title || titleOf(m);
    const gear = document.createElement('button');
    gear.className = 'gear';
    gear.textContent = 'edit';
    head.append(title, gear);
    const val = document.createElement('div');
    val.className = 'wval';
    val.textContent = fmt(m.value);
    if (m.unit) {
      const u = document.createElement('span');
      u.className = 'wunit';
      u.textContent = m.unit;
      val.appendChild(u);
    }
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('class', 'spark');
    svg.setAttribute('viewBox', '0 0 120 26');
    svg.setAttribute('preserveAspectRatio', 'none');
    svg.setAttribute('aria-hidden', 'true');
    card.append(head, val);
    if (w.spark) card.appendChild(svg);
    const edit = document.createElement('div');
    edit.className = 'wedit';
    edit.hidden = true;
    const name = document.createElement('input');
    name.value = w.title || titleOf(m);
    name.setAttribute('aria-label', 'widget name');
    name.onchange = () => { w.title = name.value; save(); };
    const seg = document.createElement('div');
    seg.className = 'seg';
    for (const s of ['sm', 'md', 'lg']) {
      const b = document.createElement('button');
      b.textContent = s;
      b.className = w.size === s ? 'on' : '';
      b.onclick = () => { w.size = s; renderBoard(); save(); };
      seg.appendChild(b);
    }
    const sp = document.createElement('button');
    sp.textContent = 'spark';
    sp.className = w.spark ? 'on' : '';
    sp.onclick = () => { w.spark = !w.spark; renderBoard(); save(); };
    const un = document.createElement('button');
    un.textContent = 'unpin';
    un.onclick = () => { state.widgets = state.widgets.filter(x => x.id !== w.id); renderBoard(); save(); };
    edit.append(name, seg, sp, un);
    card.appendChild(edit);
    gear.onclick = () => { edit.hidden = !edit.hidden; };
    card.addEventListener('dragstart', () => {
      dragEl = card;
      card.classList.add('dragging');
    });
    card.addEventListener('dragend', () => {
      card.classList.remove('dragging');
      dragEl = null;
      state.widgets = [...board.querySelectorAll('.w')].map(c => state.widgets.find(w => w.id === c.dataset.id)).filter(Boolean);
      save();
    });
    board.appendChild(card);
  }
  for (const c of historyData.entries()) {
    drawSpark(c[0], c[1]);
  }
}

let historyData = new Map();

async function history() {
  const ids = state.widgets.map(w => w.id);
  if (!ids.length) return;
  try {
    const h = await api('/api/history?ids=' + encodeURIComponent(ids.join(',')));
    historyData = new Map(Object.entries(h));
    for (const w of state.widgets) drawSpark(w.id, historyData.get(w.id));
  } catch (e) {}
}

function drawSpark(id, pts) {
  const card = document.querySelector('.w[data-id="' + id + '"] .spark');
  if (!card || !pts || pts.length < 2) return;
  const min = Math.min(...pts), max = Math.max(...pts), range = (max - min) || 1;
  const points = pts.slice(-60).map((v, i) => {
    const x = (i / Math.min(60, pts.length) - 1) * 120;
    const y = 26 - ((v - min) / range) * 24 - 1;
    return (x + 120).toFixed(1) + ',' + y.toFixed(1);
  }).join(' ');
  card.innerHTML = '';
  const base = document.createElementNS('http://www.w3.org/2000/svg', 'line');
  base.setAttribute('x1', 0); base.setAttribute('x2', 120); base.setAttribute('y1', 25); base.setAttribute('y2', 25);
  const pl = document.createElementNS('http://www.w3.org/2000/svg', 'polyline');
  pl.setAttribute('points', points);
  pl.setAttribute('vector-effect', 'non-scaling-stroke');
  card.append(base, pl);
}

function pin(id) {
  const m = state.metrics[id];
  if (!m) return;
  state.widgets.push({ id, title: m.name || id, size: 'md', spark: true });
  renderBoard();
  save();
}

async function save() {
  try {
    await fetch('/api/layout', { method: 'POST', body: JSON.stringify({ widgets: state.widgets }) });
  } catch (e) {}
}

const board = $('board');
board.addEventListener('dragover', e => {
  if (!dragEl) return;
  e.preventDefault();
  const t = e.target.closest('.w');
  if (t && t !== dragEl) board.insertBefore(dragEl, t);
});
board.addEventListener('drop', e => { e.preventDefault(); });

const slots = $('slots');
for (let i = 0; i < 9; i++) {
  const c = document.createElement('div');
  c.className = 'cell';
  c.textContent = i;
  slots.appendChild(c);
}

function loadDetail() {
  api('/api/device').then(j => {
    const rows = [
      ['uuid', j.uuid || 'not found'],
      ['firmware', j.firmware ? 'patched, draw ' + j.firmware : 'stock'],
      ['usb', j.usb],
      ['error', j.error || 'none'],
    ];
    const d = $('detail');
    d.innerHTML = '';
    for (const [k, v] of rows) {
      const r = document.createElement('div');
      r.className = 'row';
      const dt = document.createElement('dt');
      dt.textContent = k;
      const dd = document.createElement('dd');
      dd.textContent = v;
      r.append(dt, dd);
      d.appendChild(r);
    }
  }).catch(() => {});
}

function loadSettings() {
  api('/api/monitor').then(j => {
    $('poll').value = j.poll_seconds;
    $('lhmurl').value = j.lhm.url;
    $('lhmon').checked = j.lhm.enabled;
  }).catch(() => {});
}

$('save').onclick = async () => {
  const body = {
    poll_seconds: Math.max(2, Number($('poll').value) || 5),
    lhm_url: $('lhmurl').value,
    lhm_enabled: $('lhmon').checked,
  };
  const j = await api('/api/layout', { method: 'POST', body: JSON.stringify(body) });
  $('setsave').textContent = j.ok ? 'settings saved' : 'save failed';
  state.pollMs = body.poll_seconds * 1000;
  startTimer();
};

function startTimer() {
  if (state.timer) clearInterval(state.timer);
  state.timer = setInterval(refresh, state.pollMs);
}

async function boot() {
  tabFromHash();
  try {
    const j = await api('/api/monitor');
    state.pollMs = Math.max(2000, j.poll_seconds * 1000);
  } catch (e) {}
  showTab();
  startTimer();
}

async function post(url) {
  try {
    const j = await api(url, { method: 'POST' });
    if (j.error) $('status').textContent = j.error;
  } catch (e) {}
  status();
}

boot();
</script>
</body>
</html>
"##;
