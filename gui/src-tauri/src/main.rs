// desktop console over the same engine (all I/O commands run async off the UI thread so the GUI stays 60fps smooth)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tauri::Manager;

use roomctl::{ble, config, conflict, device, engine, hub, pcrgb, plugins, prefs, session, tv};

async fn bg<F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .expect("background task panicked")
}

#[tauri::command]
fn startup_note(note: tauri::State<String>) -> String {
    note.as_str().to_string()
}

#[tauri::command]
async fn probe() -> String {
    bg(|| match device::with(|dev| {
        let uuid = match dev.uuid() {
            Ok(u) => u,
            Err(e) => return e.to_string(),
        };
        match dev.draw_version() {
            Ok(0) => format!("uuid {uuid}, stock firmware, frames go through slots"),
            Ok(v) => format!("uuid {uuid}, patched firmware, draw version {v}"),
            Err(e) => format!("uuid {uuid}, version: {e}"),
        }
    }) {
        Ok(s) => s,
        Err(e) => e.to_string(),
    })
    .await
}

#[tauri::command]
fn engine_status(engine: tauri::State<Arc<engine::Engine>>) -> String {
    engine.status_json()
}

#[tauri::command]
async fn engine_scenes(engine: tauri::State<'_, Arc<engine::Engine>>) -> Result<String, String> {
    let e = engine.inner().clone();
    Ok(bg(move || {
        e.rescan();
        e.scenes_json()
    })
    .await)
}

#[tauri::command]
fn engine_set_scene(name: String, engine: tauri::State<Arc<engine::Engine>>) -> String {
    if engine.set_scene(&name) {
        format!("scene {name} set")
    } else {
        format!("scene {name} not found")
    }
}

#[tauri::command]
fn engine_set_running(on: bool, engine: tauri::State<Arc<engine::Engine>>) -> String {
    engine.set_running(on);
    if on { "stream started".to_string() } else { "stream stopped".to_string() }
}

#[tauri::command]
fn engine_set_tick(ms: u64, engine: tauri::State<Arc<engine::Engine>>) -> String {
    engine.set_tick(ms);
    format!("tick {ms} ms")
}

#[tauri::command]
fn engine_set_dashboard(layout: Option<u8>, engine: tauri::State<Arc<engine::Engine>>) -> String {
    engine.set_dashboard(layout);
    match layout {
        Some(99) => "live recorder graph active".to_string(),
        Some(l) => format!("live dashboard {l} active"),
        None => "custom media mode".to_string(),
    }
}

#[tauri::command]
fn engine_frame(engine: tauri::State<Arc<engine::Engine>>) -> String {
    engine.preview_uri()
}

#[tauri::command]
fn monitor_json(engine: tauri::State<Arc<engine::Engine>>) -> String {
    engine.monitor_json()
}

#[tauri::command]
fn monitor_history(ids: Vec<String>, engine: tauri::State<Arc<engine::Engine>>) -> String {
    engine.history_json(&ids)
}

#[tauri::command]
fn monitor_set_layout(body: String, engine: tauri::State<Arc<engine::Engine>>) -> String {
    if engine.set_layout(&body) {
        "layout saved".to_string()
    } else {
        "bad layout".to_string()
    }
}

#[tauri::command]
fn monitor_set_active(on: bool, engine: tauri::State<Arc<engine::Engine>>) -> String {
    engine.set_monitoring(on);
    if on { "monitoring active".to_string() } else { "monitoring idle".to_string() }
}

#[tauri::command]
async fn set_mode(mode: u8) -> String {
    bg(move || match device::with(|dev| dev.set_mode(mode)) {
        Ok(Ok(())) => format!("mode {mode} ok"),
        Ok(Err(e)) => e.to_string(),
        Err(e) => e.to_string(),
    })
    .await
}

#[tauri::command]
async fn set_options(brightness: u8, source: u8) -> String {
    bg(move || {
        prefs::update(|p| {
            p.brightness = brightness;
            p.rgb_source = source;
        });
        match device::with(|dev| dev.set_options(brightness, source)) {
            Ok(Ok(())) => format!("options ok, brightness {brightness}%, source {source}"),
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        }
    })
    .await
}

#[tauri::command]
fn app_prefs() -> String {
    prefs::json()
}

#[tauri::command]
fn ble_list() -> String {
    ble::list_json()
}

#[tauri::command]
async fn ble_scan(secs: Option<u8>) -> String {
    bg(move || ble::scan_json(secs.unwrap_or(5))).await
}

#[tauri::command]
async fn ble_power(mac: String, family: String, on: bool) -> String {
    bg(move || match ble::set_power(&mac, &family, on) {
        Ok(()) => if on { format!("{mac} turned on") } else { format!("{mac} turned off") },
        Err(e) => format!("ble power failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn ble_rgb(mac: String, family: String, r: u8, g: u8, b: u8) -> String {
    bg(move || match ble::set_rgb(&mac, &family, r, g, b) {
        Ok(()) => format!("{mac} color #{r:02X}{g:02X}{b:02X}"),
        Err(e) => format!("ble color failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn ble_brightness(mac: String, family: String, pct: u8) -> String {
    bg(move || match ble::set_brightness(&mac, &family, pct) {
        Ok(()) => format!("{mac} brightness {pct}%"),
        Err(e) => format!("ble brightness failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn ble_effect(mac: String, family: String, effect: String, speed: u8) -> String {
    bg(move || match ble::set_effect(&mac, &family, &effect, speed) {
        Ok(()) => format!("{mac} effect {effect}"),
        Err(e) => format!("ble effect failed: {e}"),
    })
    .await
}

#[tauri::command]
fn ble_set_scene(
    mode: String,
    r1: u8,
    g1: u8,
    b1: u8,
    r2: u8,
    g2: u8,
    b2: u8,
    min_bright: u8,
    max_bright: u8,
    speed: u8,
    dual_zone: bool,
    sync_all: bool,
    target_mac: String,
) -> String {
    let m = mode.clone();
    ble::set_scene_cfg(ble::RgbSceneCfg {
        mode,
        color_a: [r1, g1, b1],
        color_b: [r2, g2, b2],
        min_bright,
        max_bright,
        speed,
        dual_zone,
        sync_all,
        sync_pc: true,
        target_mac,
    });
    if m == "manual" { "rgb scene stopped".to_string() } else { format!("rgb live mode: {m}") }
}

#[tauri::command]
async fn pcrgb_status() -> String {
    bg(pcrgb::status_json).await
}

#[tauri::command]
async fn pcrgb_set_all(r: u8, g: u8, b: u8) -> String {
    bg(move || match pcrgb::set_all_rgb(r, g, b) {
        Ok(m) => m,
        Err(e) => format!("pc rgb failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn pcrgb_take_priority() -> String {
    bg(|| match pcrgb::take_priority_control() {
        Ok(m) => m,
        Err(e) => e,
    })
    .await
}

#[tauri::command]
fn hub_url() -> String {
    hub::hub_url()
}

#[tauri::command]
fn plugins_list() -> String {
    plugins::list_json()
}

#[tauri::command]
async fn plugin_run(plugin_id: String, action_id: String) -> String {
    bg(move || match plugins::run_action(&plugin_id, &action_id) {
        Ok(m) => m,
        Err(e) => format!("plugin failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn set_startup_prefs(
    autostart: bool,
    start_minimized: bool,
    close_to_tray: bool,
    run_as_admin: Option<bool>,
) -> String {
    let as_admin = run_as_admin.unwrap_or_else(|| prefs::get().run_as_admin);
    bg(move || {
        if let Err(e) = prefs::set_windows_autostart_mode(autostart, as_admin) {
            return format!("startup setting failed: {e}");
        }
        prefs::update(|p| {
            p.start_with_windows = autostart;
            p.start_minimized = start_minimized;
            p.close_to_tray = close_to_tray;
            p.run_as_admin = as_admin;
        });
        if autostart && as_admin {
            "admin startup task registered (runs elevated on boot)".to_string()
        } else {
            "startup & tray settings saved".to_string()
        }
    })
    .await
}

#[tauri::command]
async fn relaunch_as_admin(app: tauri::AppHandle) -> String {
    match bg(prefs::relaunch_as_admin).await {
        Ok(()) => {
            app.exit(0);
            "relaunching as administrator...".to_string()
        }
        Err(e) => format!("elevation failed: {e}"),
    }
}

#[tauri::command]
fn chroma_apply(json: String) -> String {
    // stop old ble scene loop so Chroma Studio 25fps engine has exclusive smooth control
    ble::set_scene_cfg(ble::RgbSceneCfg::default());
    match pcrgb::apply_chroma_studio(&json) {
        Ok(m) => m,
        Err(e) => e,
    }
}

#[tauri::command]
fn chroma_stop() -> String {
    pcrgb::stop_chroma_studio();
    "chroma studio stopped".to_string()
}

#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

#[tauri::command]
async fn set_lights(
    mode: String,
    r: u8,
    g: u8,
    b: u8,
    pace: u8,
    on: bool,
    engine: tauri::State<'_, Arc<engine::Engine>>,
) -> Result<String, String> {
    let e = engine.inner().clone();
    Ok(bg(move || match e.apply_lights(&mode, r, g, b, pace, on) {
        Ok(()) => if on { format!("rgb {mode} applied") } else { "rgb turned off".to_string() },
        Err(err) => err,
    })
    .await)
}

#[tauri::command]
async fn scene_upload(
    filename: String,
    bytes: Vec<u8>,
    engine: tauri::State<'_, Arc<engine::Engine>>,
) -> Result<String, String> {
    let e = engine.inner().clone();
    Ok(bg(move || match e.save_scene(&filename, &bytes) {
        Ok(name) => format!("uploaded {name}"),
        Err(err) => format!("upload failed: {err}"),
    })
    .await)
}

#[tauri::command]
async fn scene_delete(
    name: String,
    engine: tauri::State<'_, Arc<engine::Engine>>,
) -> Result<String, String> {
    let e = engine.inner().clone();
    Ok(bg(move || match e.delete_scene(&name) {
        Ok(()) => format!("deleted {name}"),
        Err(err) => err,
    })
    .await)
}

#[tauri::command]
async fn conflict_status(engine: tauri::State<'_, Arc<engine::Engine>>) -> Result<String, String> {
    let e = engine.inner().clone();
    Ok(bg(move || e.conflict_status_json()).await)
}

#[tauri::command]
async fn terminate_conflicts() -> String {
    bg(|| {
        let msg = conflict::terminate_conflicts();
        if msg.is_empty() { "no conflicting apps running".to_string() } else { msg }
    })
    .await
}

#[tauri::command]
async fn tv_status(ip: Option<String>, mac: Option<String>) -> String {
    bg(move || {
        let ip = ip.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| tv::DEFAULT_IP.to_string());
        let mac = mac.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| tv::DEFAULT_MAC.to_string());
        tv::status_json(&ip, &mac)
    })
    .await
}

#[tauri::command]
async fn tv_volume(ip: String, vol: u8) -> String {
    bg(move || match tv::set_volume(&ip, vol) {
        Ok(()) => format!("tv volume {vol}"),
        Err(e) => format!("tv volume failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_mute(ip: String, muted: bool) -> String {
    bg(move || match tv::set_mute(&ip, muted) {
        Ok(()) => if muted { "tv muted".to_string() } else { "tv unmuted".to_string() },
        Err(e) => format!("tv mute failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_key(ip: String, key: String) -> String {
    bg(move || match tv::send_key(&ip, &key) {
        Ok(()) => format!("tv key {key}"),
        Err(e) => format!("tv key failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_wake(mac: String) -> String {
    bg(move || match tv::wake(&mac) {
        Ok(()) => "wake packet sent to tv".to_string(),
        Err(e) => format!("wake failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_cast_url(ip: String, url: String) -> String {
    bg(move || match tv::cast_url(&ip, &url) {
        Ok(()) => "casting to tv".to_string(),
        Err(e) => format!("cast failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_cast_file(ip: String, filename: String, bytes: Vec<u8>) -> String {
    bg(move || match tv::cast_bytes(&ip, &filename, bytes) {
        Ok(()) => format!("casting {filename} to tv"),
        Err(e) => format!("cast failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_cast_stop(ip: String) -> String {
    bg(move || match tv::cast_stop(&ip) {
        Ok(()) => "tv cast stopped".to_string(),
        Err(e) => format!("stop failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_stream_screen(ip: String) -> String {
    bg(move || match tv::stream_screen(&ip) {
        Ok(()) => "streaming pc screen to tv".to_string(),
        Err(e) => format!("screen stream failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_cast_template(
    ip: String,
    html: String,
    animated: bool,
    engine: tauri::State<'_, Arc<engine::Engine>>,
) -> Result<String, String> {
    let e = engine.inner().clone();
    Ok(bg(move || {
        let snap = e.monitor_snapshot();
        let data = engine::data_map(&snap, session::latest());
        match tv::cast_html_template(&ip, &html, &data, animated) {
            Ok(()) => if animated { "animated template cast to tv".to_string() } else { "1080p template cast to tv".to_string() },
            Err(err) => format!("tv template failed: {err}"),
        }
    })
    .await)
}

#[tauri::command]
fn tv_display_url(ip: Option<String>) -> String {
    let ip = ip.unwrap_or_else(|| tv::DEFAULT_IP.to_string());
    tv::display_url(&ip)
}

#[tauri::command]
fn tv_display_mode(mode: String) -> String {
    tv::set_display_mode(&mode);
    format!("tv live display: {mode}")
}

#[tauri::command]
fn tv_display_media(filename: String, bytes: Vec<u8>) -> String {
    tv::set_display_media(&filename, bytes);
    format!("tv live display showing {filename}")
}

#[tauri::command]
fn tv_display_html(html: String) -> String {
    tv::set_display_html(html);
    "tv live display updated with custom html".to_string()
}

#[tauri::command]
async fn tv_launch_dashboard(ip: String) -> String {
    bg(move || match tv::launch_dashboard(&ip) {
        Ok(url) => format!("tv browser launched: {url}"),
        Err(e) => format!("launch tv browser failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_stop_browser(ip: String) -> String {
    bg(move || match tv::stop_browser(&ip) {
        Ok(()) => "tv browser closed".to_string(),
        Err(e) => format!("stop browser failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_screen_off(ip: String, off: bool) -> String {
    bg(move || match tv::set_av_off(&ip, off) {
        Ok(()) => if off { "tv screen off".to_string() } else { "tv screen on".to_string() },
        Err(e) => format!("tv screen toggle failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_pick_and_play(ip: String) -> String {
    bg(move || match tv::pick_and_cast_file(&ip) {
        Ok(name) => format!("playing {name} on tv"),
        Err(e) if e == "cancelled" => "cancelled".to_string(),
        Err(e) => format!("play movie failed: {e}"),
    })
    .await
}

#[tauri::command]
async fn tv_play_path(ip: String, path: String) -> String {
    bg(move || match tv::cast_file_path(&ip, &path) {
        Ok(name) => format!("playing {name} on tv"),
        Err(e) => format!("play failed: {e}"),
    })
    .await
}

#[tauri::command]
fn tv_stream_quality(quality: String) -> String {
    tv::set_stream_quality(&quality);
    format!("stream quality set to {quality}")
}

#[tauri::command]
fn tv_stream_audio(target: String) -> String {
    tv::set_stream_audio(&target);
    format!("stream audio output set to {}", target.to_uppercase())
}

#[tauri::command]
async fn pcrgb_device_color(id: String, r: u8, g: u8, b: u8) -> String {
    bg(move || match pcrgb::set_device_rgb(&id, r, g, b) {
        Ok(msg) => msg,
        Err(e) => e,
    })
    .await
}

#[tauri::command]
fn tv_display_banner(text: String) -> String {
    let empty = text.trim().is_empty();
    tv::set_display_banner(text);
    if empty { "tv banner cleared".to_string() } else { "tv banner updated".to_string() }
}

#[tauri::command]
async fn tv_watchdog_tick(ip: String, mode: String, skip_if_tv: bool) -> String {
    bg(move || tv::watchdog_tick(&ip, &mode, skip_if_tv)).await
}

#[tauri::command]
fn tv_set_auto_prefs(auto_launch: bool, auto_mode: String, skip_tv: bool) -> String {
    prefs::update(|p| {
        p.tv_auto_launch = auto_launch;
        p.tv_auto_mode = auto_mode.clone();
        p.tv_skip_tv = skip_tv;
    });
    if auto_launch {
        format!("tv auto-launch enabled ({auto_mode})")
    } else {
        "tv auto-launch disabled".to_string()
    }
}

fn spawn_system_tray(app: tauri::AppHandle) {
    thread::spawn(move || {
        let exe_escaped = std::env::current_exe()
            .map(|p| p.display().to_string().replace('\'', "''"))
            .unwrap_or_default();
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
            Add-Type -AssemblyName System.Drawing; \
            $ni = New-Object System.Windows.Forms.NotifyIcon; \
            try {{ $ni.Icon = [System.Drawing.Icon]::ExtractAssociatedIcon('{exe_escaped}') }} catch {{ $ni.Icon = [System.Drawing.SystemIcons]::Application }}; \
            $ni.Text = 'Your Room Your Control (YRYC)'; \
            $ni.Visible = $true; \
            $menu = New-Object System.Windows.Forms.ContextMenuStrip; \
            $open = $menu.Items.Add('Open Your Room Your Control'); \
            $open.Add_Click({{ [Console]::Out.WriteLine('show'); [Console]::Out.Flush() }}); \
            $quit = $menu.Items.Add('Quit'); \
            $quit.Add_Click({{ $ni.Visible = $false; [Console]::Out.WriteLine('quit'); [Console]::Out.Flush(); [System.Windows.Forms.Application]::Exit() }}); \
            $ni.ContextMenuStrip = $menu; \
            $ni.Add_DoubleClick({{ [Console]::Out.WriteLine('show'); [Console]::Out.Flush() }}); \
            [System.Windows.Forms.Application]::Run()"
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-STA", "-Command", &script])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let Ok(mut child) = cmd.spawn() else { return };
        if let Some(out) = child.stdout.take() {
            let reader = BufReader::new(out);
            for line in reader.lines().flatten() {
                match line.trim() {
                    "show" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                    "quit" => {
                        app.exit(0);
                        break;
                    }
                    _ => {}
                }
            }
        }
        let _ = child.kill();
    });
}

static INSTANCE_LOCK: std::sync::OnceLock<std::net::TcpListener> = std::sync::OnceLock::new();
static INSTANCE_MUTEX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

fn acquire_single_instance() -> bool {
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn CreateMutexW(attrs: *const std::ffi::c_void, initial_owner: i32, name: *const u16) -> *mut std::ffi::c_void;
        }
        let name: Vec<u16> = "Global\\YourRoomYourControl_SingleInstance_v2\0".encode_utf16().collect();
        let h = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
        if std::io::Error::last_os_error().raw_os_error() == Some(183) {
            return false;
        }
        if !h.is_null() {
            let _ = INSTANCE_MUTEX.set(h as usize);
        }
    }
    match std::net::TcpListener::bind("127.0.0.1:18765") {
        Ok(l) => {
            let _ = INSTANCE_LOCK.set(l);
            true
        }
        Err(_) => false,
    }
}

fn main() {
    if !acquire_single_instance() {
        return;
    }
    let mut cfg = config::Config::load();
    let engine = Arc::new(engine::Engine::new(cfg.clone()));
    tv::start_display_server(engine.clone());
    hub::start_hub_server(engine.clone());
    ble::start_rgb_engine(engine.clone());
    // automatically terminate DeepCool on startup and watch in background so it never steals the LCD
    cfg.device.kill_conflict = true;
    let note = conflict::ensure_free(&cfg);
    thread::spawn(|| loop {
        thread::sleep(Duration::from_secs(15));
        if !conflict::list_conflicts().is_empty() {
            let _ = conflict::terminate_conflicts();
        }
    });
    {
        let e = engine.clone();
        thread::spawn(move || e.run());
    }
    {
        let e = engine.clone();
        thread::spawn(move || loop {
            if e.monitoring() {
                e.poll(false);
            }
            thread::sleep(Duration::from_millis(200));
        });
    }
    engine.set_running(true);

    let start_min_arg = std::env::args().any(|a| a == "--minimized");

    tauri::Builder::default()
        .setup(move |app| {
            let p = prefs::get();
            if !p.tv_mode.is_empty() {
                tv::set_display_mode(&p.tv_mode);
            }
            if !p.tv_quality.is_empty() {
                tv::set_stream_quality(&p.tv_quality);
            }
            // auto-take PC RGB priority (stop conflicts + ensure OpenRGB SDK) and resume saved Chroma Studio / color
            {
                let saved_chroma = p.chroma_json.clone();
                let saved_hex = p.pc_rgb_hex.clone();
                thread::spawn(move || {
                    pcrgb::auto_priority_silent();
                    thread::sleep(Duration::from_secs(3));
                    if !saved_chroma.is_empty() {
                        let _ = pcrgb::apply_chroma_studio(&saved_chroma);
                    } else if saved_hex.len() == 7 && saved_hex.starts_with('#') {
                        if let (Ok(r), Ok(g), Ok(b)) = (
                            u8::from_str_radix(&saved_hex[1..3], 16),
                            u8::from_str_radix(&saved_hex[3..5], 16),
                            u8::from_str_radix(&saved_hex[5..7], 16),
                        ) {
                            let _ = pcrgb::set_all_rgb(r, g, b);
                        }
                    }
                });
            }
            if p.tv_auto_launch {
                let ip = p.tv_ip.clone();
                let saved_tpl = if p.tv_mode.is_empty() { "mission".to_string() } else { p.tv_mode.clone() };
                let auto_mode = p.tv_auto_mode.clone();
                let skip = p.tv_skip_tv;
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(2));
                    let st = tv::probe(&ip, "");
                    if !st.online {
                        return;
                    }
                    if auto_mode == "stream" {
                        let _ = tv::stream_screen(&ip);
                    } else {
                        if skip && (st.source.starts_with("HDMI") || st.source == "TV") {
                            return;
                        }
                        tv::set_display_mode(&saved_tpl);
                        let _ = tv::launch_dashboard(&ip);
                        // re-apply saved template after TV browser finishes loading so it always snaps to the exact saved view
                        thread::sleep(Duration::from_secs(5));
                        tv::set_display_mode(&saved_tpl);
                    }
                });
            }
            if start_min_arg || p.start_minimized {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            spawn_system_tray(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if prefs::get().close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .manage(note)
        .manage(engine)
        .invoke_handler(tauri::generate_handler![
            startup_note,
            probe,
            engine_status,
            engine_scenes,
            engine_set_scene,
            engine_set_running,
            engine_set_tick,
            engine_set_dashboard,
            engine_frame,
            set_mode,
            set_options,
            set_lights,
            scene_upload,
            scene_delete,
            conflict_status,
            terminate_conflicts,
            tv_status,
            tv_volume,
            tv_mute,
            tv_key,
            tv_wake,
            tv_cast_url,
            tv_cast_file,
            tv_cast_stop,
            tv_stream_screen,
            tv_cast_template,
            tv_display_url,
            tv_display_mode,
            tv_display_media,
            tv_display_html,
            tv_launch_dashboard,
            tv_stop_browser,
            tv_screen_off,
            tv_pick_and_play,
            tv_play_path,
            tv_stream_quality,
            tv_stream_audio,
            tv_display_banner,
            tv_watchdog_tick,
            tv_set_auto_prefs,
            app_prefs,
            ble_list,
            ble_scan,
            ble_power,
            ble_rgb,
            ble_brightness,
            ble_effect,
            ble_set_scene,
            pcrgb_status,
            pcrgb_set_all,
            pcrgb_device_color,
            pcrgb_take_priority,
            chroma_apply,
            chroma_stop,
            hub_url,
            plugins_list,
            plugin_run,
            set_startup_prefs,
            relaunch_as_admin,
            quit_app,
            monitor_json,
            monitor_history,
            monitor_set_layout,
            monitor_set_active
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
