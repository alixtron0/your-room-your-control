// unified pc rgb controller:
// 1. openrgb sdk tcp client (127.0.0.1:6742) for corsair ram, motherboard, gpu, fans, peripherals
// 2. direct native windows usb/hid controller for asus aura (0b05:19af), gigabyte aorus c700 (1044:7a4c),
//    razer basilisk v3 (1532:0099), razer kraken v3 (1532:0549), and generic hid rgb keyboards
// 3. priority conflict takeover with optional uac admin elevation

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

struct HidDaemon {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

static HID_DAEMON: OnceLock<Mutex<Option<HidDaemon>>> = OnceLock::new();
static OPENRGB_LAST_FAIL: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct PcRgbDevice {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub vid_pid: String,
    pub backend: String, // "openrgb" | "hid"
}

#[derive(Clone, Debug, Serialize)]
pub struct PcRgbStatus {
    pub openrgb_connected: bool,
    pub devices: Vec<PcRgbDevice>,
    pub conflicts: Vec<String>,
}

const KNOWN_USB_RGB: &[(&str, &str, &str)] = &[
    ("VID_0B05&PID_19AF", "ASUS AURA Motherboard / ARGB Headers (Strimer & Fans)", "Motherboard / ARGB"),
    ("VID_1044&PID_7A4C", "Gigabyte AORUS C700 Case RGB", "PC Case"),
    ("VID_1532&PID_0099", "Razer Basilisk V3", "Mouse"),
    ("VID_1532&PID_0549", "Razer Kraken V3", "Headset"),
    ("VID_320F&PID_5000", "RGB Mechanical Keyboard", "Keyboard"),
    ("VID_3633&PID_0009", "DeepCool Mystique 360 Pump RGB", "Cooler"),
];

const RGB_CONFLICT_PROCS: &[&str] = &[
    "ArmouryCrate.Service",
    "ArmouryCrate.UserSessionHelper",
    "ArmourySwAgent",
    "ArmourySocketServer",
    "LightingService",
    "SignalRgb",
    "SignalRgbLauncher",
    "SignalRgbService",
    "iCUE",
    "Corsair.Service",
    "Razer Synapse",
    "RazerCentralService",
    "GCC",
    "L-Connect",
    "DeepCool",
    "deep_service",
];

pub fn detect_conflicts() -> Vec<String> {
    let mut cmd = Command::new("tasklist");
    cmd.args(["/FO", "CSV", "/NH"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let Ok(out) = cmd.output() else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let mut found = Vec::new();
    for p in RGB_CONFLICT_PROCS {
        let needle = p.to_lowercase();
        if text.contains(&needle) && !found.iter().any(|x: &String| x.eq_ignore_ascii_case(p)) {
            found.push((*p).to_string());
        }
    }
    found
}

// triggers windows UAC elevation prompt to stop conflicting vendor rgb apps and start OpenRGB SDK for SMBus Corsair RAM
pub fn take_priority_control() -> Result<String, String> {
    let ps_inner = r#"$svcs = @('ArmouryCrateService','AsusFanControlService','LightingService','SignalRgbService','CorsairDeviceControlService','CorsairCpuIdService','iCUEDevicePluginHost','Razer Game Manager Service','deep_service')
foreach($s in $svcs) { Stop-Service -Name $s -Force -ErrorAction SilentlyContinue }
$procs = @('ArmouryCrate*','AsusFanControlService','ArmourySwAgent','ArmourySocketServer','LightingService','SignalRgb*','iCUE*','Corsair*','Razer*','GCC*','L-Connect*','DeepCool*','deep_service','OpenRGB')
foreach($p in $procs) { Get-Process -Name $p -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue }
$wg = Get-Command winget -ErrorAction SilentlyContinue
if(-not (Get-Service -Name 'PawnIO' -ErrorAction SilentlyContinue) -and $wg) {
  & winget install -e --id namazso.PawnIO --silent --accept-package-agreements --accept-source-agreements 2>$null | Out-Null
}
function Find-OpenRgb {
  $cands = @(
    'C:\Program Files\OpenRGB\OpenRGB.exe',
    'C:\Program Files (x86)\OpenRGB\OpenRGB.exe',
    "$env:LOCALAPPDATA\Programs\OpenRGB\OpenRGB.exe"
  )
  foreach($c in $cands) { if(Test-Path $c) { return $c } }
  $w = Get-Command OpenRGB.exe -ErrorAction SilentlyContinue
  if($w) { return $w.Source }
  return $null
}
$orgb = Find-OpenRgb
if(-not $orgb -and $wg) {
  & winget install -e --id OpenRGB.OpenRGB --silent --accept-package-agreements --accept-source-agreements 2>$null | Out-Null
  $orgb = Find-OpenRgb
}
if($orgb) {
  Start-Process -FilePath $orgb -ArgumentList '--server','--startminimized' -WindowStyle Minimized
}"#;
    let script_path = std::env::temp_dir().join("roomctl_take_priority.ps1");
    std::fs::write(&script_path, ps_inner).map_err(|e| e.to_string())?;
    let elevate = format!(
        "Start-Process powershell -Verb RunAs -Wait -ArgumentList '-NoProfile -ExecutionPolicy Bypass -File \"{}\"'",
        script_path.display()
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-Command", &elevate]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        // clear backoff so OpenRGB SDK is picked up immediately
        if let Ok(mut g) = OPENRGB_LAST_FAIL.get_or_init(|| Mutex::new(None)).lock() {
            *g = None;
        }
        Ok("priority rgb control acquired (conflicts stopped, OpenRGB SMBus server launched if installed)".to_string())
    } else {
        Err("uac prompt cancelled or failed".to_string())
    }
}

pub fn discover_status() -> PcRgbStatus {
    if let Ok(mut g) = OPENRGB_LAST_FAIL.get_or_init(|| Mutex::new(None)).lock() {
        *g = None;
    }
    let openrgb_devs = openrgb_list().unwrap_or_default();
    let openrgb_connected = !openrgb_devs.is_empty() || openrgb_ping();
    let mut devices = openrgb_devs;

    // also detect connected USB/HID RGB hardware + Corsair RAM directly
    let mut cmd = Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-Command",
        "Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -match '^(USB|HID)\\\\VID_' } | Select-Object -ExpandProperty InstanceId; (Get-CimInstance Win32_PhysicalMemory | Select-Object -ExpandProperty Manufacturer) -join ','",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Ok(out) = cmd.output() {
        let text = String::from_utf8_lossy(&out.stdout).to_uppercase();
        for (vp, name, kind) in KNOWN_USB_RGB {
            if text.contains(vp) && !devices.iter().any(|d| d.vid_pid == *vp) {
                devices.push(PcRgbDevice {
                    id: vp.to_string(),
                    name: (*name).to_string(),
                    kind: (*kind).to_string(),
                    vid_pid: (*vp).to_string(),
                    backend: "hid".to_string(),
                });
            }
        }
        if text.contains("CORSAIR") && !devices.iter().any(|d| d.name.to_uppercase().contains("CORSAIR")) {
            devices.push(PcRgbDevice {
                id: "smbus:corsair-ram".to_string(),
                name: "Corsair RGB RAM (SMBus via OpenRGB SDK)".to_string(),
                kind: "RAM".to_string(),
                vid_pid: "SMBUS".to_string(),
                backend: if openrgb_connected { "openrgb".to_string() } else { "needs-openrgb".to_string() },
            });
        }
    }

    PcRgbStatus {
        openrgb_connected,
        devices,
        conflicts: detect_conflicts(),
    }
}

pub fn status_json() -> String {
    serde_json::to_string(&discover_status()).unwrap_or_else(|_| "{}".to_string())
}

// applies an RGB color across OpenRGB SDK (if running) + direct native HID drivers (ASUS AURA, Gigabyte, Razer)
pub fn set_all_rgb(r: u8, g: u8, b: u8) -> Result<String, String> {
    let mut applied = Vec::new();
    if let Ok(n) = openrgb_set_all(r, g, b) {
        if n > 0 {
            applied.push(format!("OpenRGB ({n} devices)"));
        }
    }
    if let Ok(hid_msg) = hid_set_all(r, g, b) {
        if !hid_msg.is_empty() && hid_msg != "NONE" {
            applied.push(hid_msg);
        }
    }
    if applied.is_empty() {
        Ok(format!("rgb #{r:02X}{g:02X}{b:02X} sent (start OpenRGB SDK or click Take Priority for full SMBus/HID access)"))
    } else {
        Ok(format!("pc rgb #{r:02X}{g:02X}{b:02X} -> {}", applied.join(" + ")))
    }
}

// --- OpenRGB SDK binary protocol client (127.0.0.1:6742) ---
fn openrgb_connect() -> Option<TcpStream> {
    let lock = OPENRGB_LAST_FAIL.get_or_init(|| Mutex::new(None));
    if let Ok(g) = lock.lock() {
        if let Some(t) = *g {
            if t.elapsed() < Duration::from_secs(15) {
                return None;
            }
        }
    }
    let addr: SocketAddr = "127.0.0.1:6742".parse().ok()?;
    match TcpStream::connect_timeout(&addr, Duration::from_millis(120)) {
        Ok(s) => {
            let _ = s.set_read_timeout(Some(Duration::from_millis(350)));
            let _ = s.set_write_timeout(Some(Duration::from_millis(350)));
            Some(s)
        }
        Err(_) => {
            if let Ok(mut g) = lock.lock() {
                *g = Some(Instant::now());
            }
            None
        }
    }
}

fn openrgb_ping() -> bool {
    openrgb_connect().is_some()
}

fn openrgb_send(s: &mut TcpStream, dev_idx: u32, pkt_id: u32, payload: &[u8]) -> std::io::Result<()> {
    let mut hdr = Vec::with_capacity(16 + payload.len());
    hdr.extend_from_slice(b"ORGB");
    hdr.extend_from_slice(&dev_idx.to_le_bytes());
    hdr.extend_from_slice(&pkt_id.to_le_bytes());
    hdr.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    hdr.extend_from_slice(payload);
    s.write_all(&hdr)
}

fn openrgb_recv(s: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut hdr = [0u8; 16];
    s.read_exact(&mut hdr)?;
    let len = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    let mut body = vec![0u8; len.min(256 * 1024)];
    s.read_exact(&mut body)?;
    Ok(body)
}

fn openrgb_list() -> Result<Vec<PcRgbDevice>, String> {
    let mut s = openrgb_connect().ok_or("openrgb offline")?;
    let _ = openrgb_send(&mut s, 0, 50, b"Your Room Your Control\0");
    openrgb_send(&mut s, 0, 0, &[]).map_err(|e| e.to_string())?;
    let cnt_buf = openrgb_recv(&mut s).map_err(|e| e.to_string())?;
    if cnt_buf.len() < 4 {
        return Ok(Vec::new());
    }
    let count = u32::from_le_bytes([cnt_buf[0], cnt_buf[1], cnt_buf[2], cnt_buf[3]]).min(32);
    let mut list = Vec::new();
    for i in 0..count {
        if openrgb_send(&mut s, i, 1, &[]).is_err() {
            continue;
        }
        let Ok(data) = openrgb_recv(&mut s) else { continue };
        // parse controller type (offset 4) and name string (offset 8: u16 len + bytes)
        let name = if data.len() > 10 {
            let nlen = u16::from_le_bytes([data[8], data[9]]) as usize;
            let end = (10 + nlen).min(data.len());
            String::from_utf8_lossy(&data[10..end]).trim_matches('\0').to_string()
        } else {
            format!("OpenRGB Device {i}")
        };
        list.push(PcRgbDevice {
            id: format!("orgb:{i}"),
            name,
            kind: "OpenRGB".to_string(),
            vid_pid: format!("ORGB#{i}"),
            backend: "openrgb".to_string(),
        });
    }
    Ok(list)
}

pub fn set_device_rgb(id: &str, r: u8, g: u8, b: u8) -> Result<String, String> {
    if let Some(idx_str) = id.strip_prefix("orgb:") {
        let idx = idx_str.parse::<u32>().map_err(|_| "bad openrgb index".to_string())?;
        openrgb_set_device(idx, r, g, b)?;
        return Ok(format!("device {id} -> #{r:02X}{g:02X}{b:02X}"));
    }
    let up = id.to_uppercase();
    if up.contains("0B05") {
        let msg = hid_set_target("aura", r, g, b)?;
        return Ok(format!("ASUS AURA -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("1532&PID_0549") || up.contains("0549") {
        let msg = hid_set_target("headset", r, g, b)?;
        return Ok(format!("Razer Kraken V3 -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("1532") {
        let msg = hid_set_target("mouse", r, g, b)?;
        return Ok(format!("Razer Basilisk V3 -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("320F") {
        let msg = hid_set_target("keyboard", r, g, b)?;
        return Ok(format!("RGB Keyboard -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("1044") {
        let msg = hid_set_target("gigabyte", r, g, b)?;
        return Ok(format!("Gigabyte AORUS -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("CORSAIR") || up.contains("SMBUS") {
        if let Ok(n) = openrgb_set_all(r, g, b) {
            if n > 0 {
                return Ok(format!("Corsair RAM via OpenRGB ({n} devices) -> #{r:02X}{g:02X}{b:02X}"));
            }
        }
        return Err("Corsair RAM requires OpenRGB SDK (click Take Priority Control (Admin) to auto-start OpenRGB)".to_string());
    }
    set_all_rgb(r, g, b)
}

fn openrgb_set_device(dev_idx: u32, r: u8, g: u8, b: u8) -> Result<(), String> {
    let mut s = openrgb_connect().ok_or("openrgb offline")?;
    let n_leds: u16 = 64;
    let data_size: u32 = 4 + 2 + (n_leds as u32) * 4;
    let mut payload = Vec::with_capacity(data_size as usize);
    payload.extend_from_slice(&data_size.to_le_bytes());
    payload.extend_from_slice(&n_leds.to_le_bytes());
    for _ in 0..n_leds {
        payload.extend_from_slice(&[r, g, b, 0]);
    }
    let _ = openrgb_send(&mut s, dev_idx, 1100, &[]);
    openrgb_send(&mut s, dev_idx, 1050, &payload).map_err(|e| e.to_string())
}

fn openrgb_set_all(r: u8, g: u8, b: u8) -> Result<u32, String> {
    let mut s = openrgb_connect().ok_or("openrgb offline")?;
    openrgb_send(&mut s, 0, 0, &[]).map_err(|e| e.to_string())?;
    let cnt_buf = openrgb_recv(&mut s).map_err(|e| e.to_string())?;
    if cnt_buf.len() < 4 {
        return Ok(0);
    }
    let count = u32::from_le_bytes([cnt_buf[0], cnt_buf[1], cnt_buf[2], cnt_buf[3]]).min(32);
    // send SET_CUSTOM_MODE (1100) + UPDATE_LEDS (1050) with up to 64 LEDs per controller
    let n_leds: u16 = 64;
    let data_size: u32 = 4 + 2 + (n_leds as u32) * 4;
    let mut payload = Vec::with_capacity(data_size as usize);
    payload.extend_from_slice(&data_size.to_le_bytes());
    payload.extend_from_slice(&n_leds.to_le_bytes());
    for _ in 0..n_leds {
        payload.extend_from_slice(&[r, g, b, 0]);
    }
    for i in 0..count {
        let _ = openrgb_send(&mut s, i, 1100, &[]);
        let _ = openrgb_send(&mut s, i, 1050, &payload);
    }
    Ok(count)
}

// --- Direct Native Windows HID RGB Helper (ASUS AURA 0B05:19AF, Gigabyte 1044:7A4C, Razer 1532:0099/0549) ---
fn hid_helper_exe() -> Result<PathBuf, String> {
    let dir = crate::prefs::state_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    let exe = dir.join("roomctl_hid_rgb_v6.exe");
    if exe.exists() {
        return Ok(exe);
    }
    let cs = dir.join("roomctl_hid_rgb_v6.cs");
    std::fs::write(&cs, HID_RGB_CS).map_err(|e| e.to_string())?;
    let csc = r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe";
    let mut cmd = Command::new(csc);
    cmd.args([
        "/nologo",
        &format!("/out:{}", exe.display()),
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

// persistent stdin daemon: zero process-spawn overhead during live ambilight / animations
fn hid_set_all(r: u8, g: u8, b: u8) -> Result<String, String> {
    hid_set_target("all", r, g, b)
}

fn hid_set_target(target: &str, r: u8, g: u8, b: u8) -> Result<String, String> {
    let lock = HID_DAEMON.get_or_init(|| Mutex::new(None));
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if guard.is_none() {
        let exe = hid_helper_exe()?;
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
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().ok_or("no hid stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("no hid stdout")?);
        *guard = Some(HidDaemon { _child: child, stdin, stdout });
    }
    if let Some(d) = guard.as_mut() {
        if writeln!(d.stdin, "{target} {r} {g} {b}").is_ok() && d.stdin.flush().is_ok() {
            let mut resp = String::new();
            if d.stdout.read_line(&mut resp).is_ok() && !resp.trim().is_empty() {
                return Ok(resp.trim().to_string());
            }
        }
    }
    *guard = None;
    Err("hid daemon restarted".to_string())
}

const HID_RGB_CS: &str = r#"using System;
using System.Collections.Generic;
using System.Threading;
using System.Runtime.InteropServices;

class Program {
    [DllImport("hid.dll")] static extern void HidD_GetHidGuid(out Guid g);
    [DllImport("hid.dll", SetLastError = true)] static extern bool HidD_SetFeature(IntPtr h, byte[] buf, int len);
    [DllImport("hid.dll", SetLastError = true)] static extern bool HidD_GetFeature(IntPtr h, byte[] buf, int len);
    [DllImport("hid.dll", SetLastError = true)] static extern bool HidD_SetOutputReport(IntPtr h, byte[] buf, int len);
    [DllImport("setupapi.dll", CharSet = CharSet.Auto, SetLastError = true)]
    static extern IntPtr SetupDiGetClassDevs(ref Guid g, IntPtr e, IntPtr hwnd, uint flags);
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiEnumDeviceInterfaces(IntPtr set, IntPtr info, ref Guid g, uint idx, ref SP_DEVICE_INTERFACE_DATA data);
    [DllImport("setupapi.dll", CharSet = CharSet.Auto, SetLastError = true)]
    static extern bool SetupDiGetDeviceInterfaceDetail(IntPtr set, ref SP_DEVICE_INTERFACE_DATA data, IntPtr detail, uint size, out uint req, IntPtr info);
    [DllImport("setupapi.dll")] static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
    [DllImport("kernel32.dll", CharSet = CharSet.Auto, SetLastError = true)]
    static extern IntPtr CreateFile(string name, uint access, uint share, IntPtr sec, uint disp, uint flags, IntPtr tmpl);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool WriteFile(IntPtr h, byte[] buf, uint len, out uint written, IntPtr ov);

    [StructLayout(LayoutKind.Sequential)]
    struct SP_DEVICE_INTERFACE_DATA { public uint cbSize; public Guid InterfaceClassGuid; public uint Flags; public IntPtr Reserved; }

    static List<string> EnumHidPaths() {
        var list = new List<string>();
        Guid g; HidD_GetHidGuid(out g);
        IntPtr set = SetupDiGetClassDevs(ref g, IntPtr.Zero, IntPtr.Zero, 0x12);
        if (set == new IntPtr(-1)) return list;
        var data = new SP_DEVICE_INTERFACE_DATA();
        data.cbSize = (uint)Marshal.SizeOf(data);
        for (uint i = 0; SetupDiEnumDeviceInterfaces(set, IntPtr.Zero, ref g, i, ref data); i++) {
            uint req = 0;
            SetupDiGetDeviceInterfaceDetail(set, ref data, IntPtr.Zero, 0, out req, IntPtr.Zero);
            if (req == 0) continue;
            IntPtr mem = Marshal.AllocHGlobal((int)req);
            Marshal.WriteInt32(mem, IntPtr.Size == 8 ? 8 : 6);
            if (SetupDiGetDeviceInterfaceDetail(set, ref data, mem, req, out req, IntPtr.Zero)) {
                string path = Marshal.PtrToStringAuto(new IntPtr(mem.ToInt64() + 4));
                if (!string.IsNullOrEmpty(path)) list.Add(path);
            }
            Marshal.FreeHGlobal(mem);
        }
        SetupDiDestroyDeviceInfoList(set);
        return list;
    }

    static bool SendAura(IntPtr h, byte r, byte g, byte b) {
        // ASUS AURA USB Gen2 (0B05:19AF MI_02): stop Gen2 + Direct mode on ch 0..4 (0..3 ARGB headers, 4 = Mainboard LEDs)
        uint w = 0;
        bool ok = false;
        byte[] stopg2 = new byte[65];
        stopg2[0] = 0xEC; stopg2[1] = 0x52; stopg2[2] = 0x53; stopg2[3] = 0x00; stopg2[4] = 0x01;
        WriteFile(h, stopg2, 65, out w, IntPtr.Zero);
        for (byte ch = 0; ch < 5; ch++) {
            byte[] mode = new byte[65];
            mode[0] = 0xEC; mode[1] = 0x35; mode[2] = ch; mode[3] = 0x00; mode[4] = 0x00; mode[5] = 0xFF;
            if (WriteFile(h, mode, 65, out w, IntPtr.Zero)) ok = true;
        }
        for (byte ch = 0; ch < 5; ch++) {
            for (byte start = 0; start < 60; start += 20) {
                byte[] pkt = new byte[65];
                pkt[0] = 0xEC; pkt[1] = 0x40;
                pkt[2] = (byte)(ch | (start == 40 ? 0x80 : 0x00));
                pkt[3] = start; pkt[4] = 20;
                for (int k = 0; k < 20; k++) { pkt[5 + k * 3] = r; pkt[6 + k * 3] = g; pkt[7 + k * 3] = b; }
                if (WriteFile(h, pkt, 65, out w, IntPtr.Zero)) ok = true;
            }
        }
        return ok;
    }

    static bool RazerCmd(IntPtr h, byte tx, byte cls, byte cmd, byte[] args) {
        byte[] rep = new byte[91];
        rep[0] = 0x00; rep[1] = 0x00; rep[2] = tx;
        rep[6] = (byte)args.Length; rep[7] = cls; rep[8] = cmd;
        Array.Copy(args, 0, rep, 9, args.Length);
        byte crc = 0; for (int i = 3; i <= 88; i++) crc ^= rep[i];
        rep[89] = crc;
        if (!HidD_SetFeature(h, rep, 91)) return false;
        Thread.Sleep(8);
        byte[] resp = new byte[91]; resp[0] = 0x00;
        HidD_GetFeature(h, resp, 91);
        return resp[1] == 0x02;
    }

    static bool SendRazer(IntPtr h, byte r, byte g, byte b) {
        // Ensure Normal device mode (0x00, 0x00) then Extended Matrix Static color
        RazerCmd(h, 0x1F, 0x00, 0x04, new byte[] { 0x00, 0x00 });
        return RazerCmd(h, 0x1F, 0x0F, 0x02, new byte[] { 0x00, 0x00, 0x01, 0x00, 0x00, 0x01, r, g, b });
    }

    static bool SendRazerHeadset(IntPtr h, byte r, byte g, byte b) {
        // Razer Kraken V3 (1532:0549 MI_03&Col01): 62-byte Output Report (0x40 0x01 mode + 0x40 0x03 RGB)
        uint w;
        byte[] mode = new byte[62];
        mode[0] = 0x40; mode[1] = 0x01; mode[2] = 0x00; mode[3] = 0x0F; mode[4] = 0x08;
        WriteFile(h, mode, 62, out w, IntPtr.Zero);
        Thread.Sleep(8);
        byte[] col = new byte[62];
        col[0] = 0x40; col[1] = 0x03; col[2] = 0x00;
        for (int k = 3; k + 2 < 15; k += 3) { col[k] = r; col[k + 1] = g; col[k + 2] = b; }
        return WriteFile(h, col, 62, out w, IntPtr.Zero);
    }

    static bool SendKeyboard(IntPtr h, byte r, byte g, byte b) {
        // Redragon K580RGB / EVision (320F:5000 MI_01&Col04): 64-byte Output Report (0x04 0x8C init + 8x 56-byte RGB frames)
        uint w;
        byte[] init = new byte[64];
        init[0] = 0x04; init[1] = 0x8C; init[2] = 0x00; init[3] = 0x0B; init[4] = 0x30; init[5] = 0x50; init[6] = 0x01;
        WriteFile(h, init, 64, out w, IntPtr.Zero);
        Thread.Sleep(10);
        byte[] rgb = new byte[448];
        for (int k = 0; k + 2 < rgb.Length; k += 3) { rgb[k] = r; rgb[k + 1] = g; rgb[k + 2] = b; }
        bool ok = false;
        for (int idx = 0; idx < 8; idx++) {
            byte[] pkt = new byte[64];
            int bytesSent = idx * 56;
            int sum = 0;
            for (int j = 0; j < 56; j++) { pkt[8 + j] = rgb[bytesSent + j]; sum += pkt[8 + j]; }
            int chk = idx >= 5 ? (sum + (idx - 5) * 56 + 99) : (sum + bytesSent + 74);
            pkt[0] = 0x04;
            pkt[1] = (byte)(chk & 0xFF);
            pkt[2] = (byte)((chk >> 8) & 0xFF);
            pkt[3] = 0x12;
            pkt[4] = 56;
            pkt[5] = (byte)(bytesSent & 0xFF);
            pkt[6] = (byte)((bytesSent >> 8) & 0xFF);
            pkt[7] = 0x00;
            if (WriteFile(h, pkt, 64, out w, IntPtr.Zero)) ok = true;
        }
        return ok;
    }

    static bool SendGigabyte(IntPtr h, byte r, byte g, byte b) {
        // Gigabyte AORUS C700 Case (1044:7A4C MI_00): exact Aorus_ATC800 9-byte sequence
        HidD_SetFeature(h, new byte[] { 0x00, 0xBE, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xCC }, 9);
        HidD_SetFeature(h, new byte[] { 0x00, 0xC9, 0x01, 100, 2, 0x00, 0x00, 0x00, 0x00 }, 9);
        bool ok = HidD_SetFeature(h, new byte[] { 0x00, 0xBC, r, g, b, 0x00, 0x00, 0x00, 0x00 }, 9);
        HidD_SetFeature(h, new byte[] { 0x00, 0xC9, 0x01, 100, 2, 0x08, 0x01, 0x00, 0x00 }, 9);
        for (byte z = 0; z < 4; z++) {
            if (HidD_SetFeature(h, new byte[] { 0x00, (byte)(0xB0 + z), 0x01, r, g, b, r, g, b }, 9)) ok = true;
        }
        HidD_SetFeature(h, new byte[] { 0x00, 0xB6, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00 }, 9);
        return ok;
    }

    static string ApplyTarget(List<string> paths, string target, byte r, byte g, byte b) {
        var hit = new List<string>();
        bool wantAura = target == "all" || target == "aura";
        bool wantMouse = target == "all" || target == "mouse" || target == "razer";
        bool wantHeadset = target == "all" || target == "headset" || target == "razer";
        bool wantKbd = target == "all" || target == "keyboard";
        bool wantGiga = target == "all" || target == "gigabyte";
        foreach (var path in paths) {
            string up = path.ToUpperInvariant();
            bool isAura = wantAura && up.Contains("VID_0B05&PID_19AF&MI_02");
            bool isMouse = wantMouse && up.Contains("VID_1532&PID_0099&MI_03");
            bool isHeadset = wantHeadset && up.Contains("VID_1532&PID_0549&MI_03&COL01");
            bool isKbd = wantKbd && up.Contains("VID_320F&PID_5000&MI_01&COL04");
            bool isGiga = wantGiga && up.Contains("VID_1044&PID_7A4C&MI_00");
            if (!isAura && !isMouse && !isHeadset && !isKbd && !isGiga) continue;
            IntPtr h = CreateFile(path, 0xC0000000, 0x03, IntPtr.Zero, 3, 0, IntPtr.Zero);
            if (h == new IntPtr(-1)) continue;
            try {
                if (isAura && SendAura(h, r, g, b) && !hit.Contains("ASUS AURA")) hit.Add("ASUS AURA");
                if (isMouse && SendRazer(h, r, g, b) && !hit.Contains("Razer Basilisk V3")) hit.Add("Razer Basilisk V3");
                if (isHeadset && SendRazerHeadset(h, r, g, b) && !hit.Contains("Razer Kraken V3")) hit.Add("Razer Kraken V3");
                if (isKbd && SendKeyboard(h, r, g, b) && !hit.Contains("Redragon Keyboard")) hit.Add("Redragon Keyboard");
                if (isGiga && SendGigabyte(h, r, g, b) && !hit.Contains("Gigabyte AORUS")) hit.Add("Gigabyte AORUS");
            } finally { CloseHandle(h); }
        }
        return hit.Count > 0 ? string.Join(", ", hit) : "NONE";
    }

    static void Main(string[] args) {
        var paths = EnumHidPaths();
        if (args.Length > 0 && args[0] == "daemon") {
            string line;
            while ((line = Console.ReadLine()) != null) {
                var p = line.Trim().Split(' ');
                if (p.Length >= 4) {
                    byte r, g, b;
                    if (byte.TryParse(p[1], out r) && byte.TryParse(p[2], out g) && byte.TryParse(p[3], out b)) {
                        Console.WriteLine(ApplyTarget(paths, p[0], r, g, b));
                        continue;
                    }
                }
                Console.WriteLine("NONE");
            }
            return;
        }
        if (args.Length < 4) return;
        Console.WriteLine(ApplyTarget(paths, args[0], byte.Parse(args[1]), byte.Parse(args[2]), byte.Parse(args[3])));
    }
}
"#;
