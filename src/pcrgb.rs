// safe unified pc rgb controller:
// 1. direct safe HID lighting endpoints ONLY:
//    - ASUS AURA (0B05:19AF MI_02): motherboard + ARGB headers (Strimer, fans, AORUS C700 in M/B Sync mode)
//    - Razer Basilisk V3 (1532:0099 MI_03): dedicated Feature-only Chroma interface (never touches mouse input)
//    - Razer Kraken V3 (1532:0549 MI_03&COL01): dedicated vendor LED report 0x40 (never touches USB audio)
// 2. OpenRGB SDK protocol v4 client (127.0.0.1:6742) for Corsair DDR5 RAM (SMBus) with exact LED counts
// never sends raw HID packets to keyboards or unknown devices.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

struct HidDaemon {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

static HID_DAEMON: OnceLock<Mutex<Option<HidDaemon>>> = OnceLock::new();
static OPENRGB_LAST_FAIL: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

#[derive(Clone, Debug, Serialize)]
pub struct PcRgbDevice {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub vid_pid: String,
    pub backend: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PcRgbStatus {
    pub openrgb_connected: bool,
    pub devices: Vec<PcRgbDevice>,
    pub conflicts: Vec<String>,
}

const KNOWN_USB_RGB: &[(&str, &str, &str)] = &[
    ("VID_0B05&PID_19AF", "ASUS AURA Motherboard & ARGB Headers (Strimer / Fans)", "Motherboard / ARGB"),
    ("VID_1044&PID_7A4C", "Gigabyte AORUS C700G Case RGB", "PC Case"),
    ("VID_1532&PID_0099", "Razer Basilisk V3", "Mouse"),
    ("VID_1532&PID_0549", "Razer Kraken V3", "Headset"),
    ("VID_3633&PID_0009", "DeepCool Mystique 360 Pump RGB", "Cooler"),
];

const RGB_CONFLICT_PROCS: &[&str] = &[
    "ArmouryCrate.Service",
    "ArmourySwAgent",
    "LightingService",
    "SignalRgb",
    "SignalRgbService",
    "iCUE",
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
        if text.contains(&p.to_lowercase()) && !found.iter().any(|x: &String| x.eq_ignore_ascii_case(p)) {
            found.push((*p).to_string());
        }
    }
    found
}

// stops conflicting ASUS/SignalRGB/iCUE/DeepCool services via UAC and launches OpenRGB SDK as Admin for Corsair DDR5 RAM
pub fn take_priority_control() -> Result<String, String> {
    let ps_inner = r#"$svcs = @('Deep Cool Helper Service','ArmouryCrateService','AsusFanControlService','LightingService','SignalRgbService','CorsairDeviceControlService','CorsairCpuIdService','iCUEDevicePluginHost','deep_service')
foreach($s in $svcs) { Stop-Service -Name $s -Force -ErrorAction SilentlyContinue }
$procs = @('ArmouryCrate*','AsusFanControlService','ArmourySwAgent','ArmourySocketServer','LightingService','SignalRgb*','iCUE*','Corsair*','DeepCool*','deep_service','OpenRGB')
foreach($p in $procs) { Get-Process -Name $p -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue }
$orgb = 'C:\Program Files\OpenRGB\OpenRGB.exe'
if(Test-Path $orgb) {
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
        openrgb_reset();
        Ok("priority rgb control acquired (conflicts stopped, OpenRGB SMBus server launched)".to_string())
    } else {
        Err("uac prompt cancelled or failed".to_string())
    }
}

pub fn discover_status() -> PcRgbStatus {
    openrgb_reset();
    let openrgb_devs = openrgb_list().unwrap_or_default();
    let openrgb_connected = !openrgb_devs.is_empty() || openrgb_ping();
    let mut devices = openrgb_devs;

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
                    id: (*vp).to_string(),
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

// silent startup priority takeover (runs without UAC popup when app is already elevated, or best-effort otherwise)
pub fn auto_priority_silent() {
    let ps = r#"$svcs = @('Deep Cool Helper Service','ArmouryCrateService','AsusFanControlService','LightingService','SignalRgbService','CorsairDeviceControlService','CorsairCpuIdService','iCUEDevicePluginHost','deep_service')
foreach($s in $svcs) { Stop-Service -Name $s -Force -ErrorAction SilentlyContinue }
$procs = @('ArmouryCrate*','AsusFanControlService','ArmourySwAgent','ArmourySocketServer','LightingService','SignalRgb*','iCUE*','Corsair*','DeepCool*','deep_service')
foreach($p in $procs) { Get-Process -Name $p -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue }
$orgb = 'C:\Program Files\OpenRGB\OpenRGB.exe'
if((Test-Path $orgb) -and -not (Get-Process -Name 'OpenRGB' -ErrorAction SilentlyContinue)) {
  Start-Process -FilePath $orgb -ArgumentList '--server','--startminimized' -WindowStyle Minimized
}"#;
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-Command", ps]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let _ = cmd.output();
    openrgb_reset();
}

pub fn set_all_rgb(r: u8, g: u8, b: u8) -> Result<String, String> {
    let hex = format!("#{r:02X}{g:02X}{b:02X}");
    crate::prefs::update(|p| p.pc_rgb_hex = hex);
    let mut applied = Vec::new();
    if let Ok(n) = openrgb_set_all(r, g, b) {
        if n > 0 {
            applied.push(format!("OpenRGB RAM ({n})"));
        }
    }
    if let Ok(msg) = hid_set_target("all", r, g, b) {
        if !msg.is_empty() && msg != "NONE" {
            applied.push(msg);
        }
    }
    if applied.is_empty() {
        Ok(format!("rgb #{r:02X}{g:02X}{b:02X} sent"))
    } else {
        Ok(format!("pc rgb #{r:02X}{g:02X}{b:02X} -> {}", applied.join(" + ")))
    }
}

pub fn set_device_rgb(id: &str, r: u8, g: u8, b: u8) -> Result<String, String> {
    if let Some(idx_str) = id.strip_prefix("orgb:") {
        let idx = idx_str.parse::<u32>().map_err(|_| "bad openrgb index".to_string())?;
        let name = with_openrgb(|c| {
            let (leds, name) = c
                .ctrls
                .iter()
                .find(|x| x.idx == idx)
                .map(|x| (x.leds, x.name.clone()))
                .unwrap_or((0, String::new()));
            orgb_paint(c, idx, leds, r, g, b)?;
            Ok(name)
        })?;
        return Ok(format!("{name} -> #{r:02X}{g:02X}{b:02X}"));
    }
    let up = id.to_uppercase();
    if up.contains("0B05") {
        let msg = hid_set_target("aura", r, g, b)?;
        return Ok(format!("ASUS AURA -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("1044") || up.contains("7A4C") {
        let msg = hid_set_target("case", r, g, b)?;
        return Ok(format!("Gigabyte AORUS C700G -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("0549") {
        let msg = hid_set_target("headset", r, g, b)?;
        return Ok(format!("Razer Kraken V3 -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("0099") {
        let msg = hid_set_target("mouse", r, g, b)?;
        return Ok(format!("Razer Basilisk V3 -> #{r:02X}{g:02X}{b:02X} ({msg})"));
    }
    if up.contains("CORSAIR") || up.contains("SMBUS") {
        let n = openrgb_set_all(r, g, b)?;
        if n > 0 {
            return Ok(format!("Corsair RAM ({n}) -> #{r:02X}{g:02X}{b:02X}"));
        }
        return Err("Corsair RAM needs OpenRGB SDK running as Admin (click Take Priority Control)".to_string());
    }
    Ok(format!("device {id} skipped"))
}

// --- OpenRGB SDK Protocol v4 Client (used ONLY for Corsair DDR5 RAM / SMBus devices) ---
const ORGB_PROTO: u32 = 4;

struct OrgbCtrl {
    idx: u32,
    name: String,
    leds: u16,
}

struct OrgbConn {
    stream: TcpStream,
    ctrls: Vec<OrgbCtrl>,
    custom_set: Vec<u32>,
}

static OPENRGB_CONN: OnceLock<Mutex<Option<OrgbConn>>> = OnceLock::new();

fn openrgb_connect() -> Option<TcpStream> {
    let lock = OPENRGB_LAST_FAIL.get_or_init(|| Mutex::new(None));
    if let Ok(g) = lock.lock() {
        if let Some(t) = *g {
            if t.elapsed() < Duration::from_secs(12) {
                return None;
            }
        }
    }
    let addr: SocketAddr = "127.0.0.1:6742".parse().ok()?;
    match TcpStream::connect_timeout(&addr, Duration::from_millis(120)) {
        Ok(s) => {
            let _ = s.set_read_timeout(Some(Duration::from_millis(1200)));
            let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
            let _ = s.set_nodelay(true);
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
    let mut body = vec![0u8; len.min(512 * 1024)];
    s.read_exact(&mut body)?;
    Ok(body)
}

struct Rd<'a> {
    b: &'a [u8],
    off: usize,
}

impl Rd<'_> {
    fn u16(&mut self) -> Option<u16> {
        let v = self.b.get(self.off..self.off + 2)?;
        self.off += 2;
        Some(u16::from_le_bytes([v[0], v[1]]))
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        if self.off + n > self.b.len() {
            return None;
        }
        self.off += n;
        Some(())
    }
    fn string(&mut self) -> Option<String> {
        let n = self.u16()? as usize;
        let v = self.b.get(self.off..self.off + n)?;
        self.off += n;
        Some(String::from_utf8_lossy(v).trim_matches('\0').to_string())
    }
}

fn parse_controller(b: &[u8], proto: u32) -> Option<(String, u16)> {
    let mut r = Rd { b, off: 8 };
    let name = r.string()?;
    if proto >= 1 {
        r.string()?;
    }
    for _ in 0..4 {
        r.string()?;
    }
    let modes = r.u16()?;
    r.skip(4)?;
    for _ in 0..modes {
        r.string()?;
        r.skip(4 + 4 * 8 + 4 * 2 + 4)?;
        let cols = r.u16()? as usize;
        r.skip(cols * 4)?;
    }
    let zones = r.u16()?;
    for _ in 0..zones {
        r.string()?;
        r.skip(4 + 4 * 3)?;
        let mat = r.u16()? as usize;
        r.skip(mat)?;
        if proto >= 4 {
            let segs = r.u16()?;
            for _ in 0..segs {
                r.string()?;
                r.skip(4 * 3)?;
            }
        }
    }
    let leds = r.u16()?;
    Some((name, leds))
}

fn openrgb_open() -> Result<OrgbConn, String> {
    let mut s = openrgb_connect().ok_or("openrgb offline")?;
    openrgb_send(&mut s, 0, 40, &ORGB_PROTO.to_le_bytes()).map_err(|e| e.to_string())?;
    let ver = openrgb_recv(&mut s).map_err(|e| e.to_string())?;
    let server = ver.get(0..4).map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]])).unwrap_or(0);
    let proto = server.min(ORGB_PROTO);
    let _ = openrgb_send(&mut s, 0, 50, b"Your Room Your Control\0");
    openrgb_send(&mut s, 0, 0, &[]).map_err(|e| e.to_string())?;
    let cnt = openrgb_recv(&mut s).map_err(|e| e.to_string())?;
    let count = cnt.get(0..4).map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]])).unwrap_or(0).min(32);
    let mut ctrls = Vec::new();
    for idx in 0..count {
        openrgb_send(&mut s, idx, 1, &proto.to_le_bytes()).map_err(|e| e.to_string())?;
        let data = openrgb_recv(&mut s).map_err(|e| e.to_string())?;
        if let Some((name, leds)) = parse_controller(&data, proto) {
            ctrls.push(OrgbCtrl { idx, name, leds });
        }
    }
    Ok(OrgbConn { stream: s, ctrls, custom_set: Vec::new() })
}

fn with_openrgb<T>(f: impl Fn(&mut OrgbConn) -> std::io::Result<T>) -> Result<T, String> {
    let lock = OPENRGB_CONN.get_or_init(|| Mutex::new(None));
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    for _ in 0..2 {
        if guard.is_none() {
            *guard = Some(openrgb_open()?);
        }
        if let Some(c) = guard.as_mut() {
            match f(c) {
                Ok(v) => return Ok(v),
                Err(_) => *guard = None,
            }
        }
    }
    Err("openrgb offline".to_string())
}

fn openrgb_reset() {
    if let Some(lock) = OPENRGB_CONN.get() {
        if let Ok(mut g) = lock.lock() {
            *g = None;
        }
    }
    if let Ok(mut g) = OPENRGB_LAST_FAIL.get_or_init(|| Mutex::new(None)).lock() {
        *g = None;
    }
}

// only let OpenRGB drive RAM / SMBus devices; never touch keyboards or already-driven HID devices
fn orgb_is_ram(name: &str) -> bool {
    let n = name.to_uppercase();
    n.contains("CORSAIR") || n.contains("DRAM") || n.contains("VENGEANCE") || n.contains("DOMINATOR") || n.contains("RAM")
}

fn orgb_paint(c: &mut OrgbConn, idx: u32, leds: u16, r: u8, g: u8, b: u8) -> std::io::Result<()> {
    if leds == 0 {
        return Ok(());
    }
    if !c.custom_set.contains(&idx) {
        openrgb_send(&mut c.stream, idx, 1100, &[])?;
        c.custom_set.push(idx);
    }
    let size: u32 = 4 + 2 + leds as u32 * 4;
    let mut p = Vec::with_capacity(size as usize);
    p.extend_from_slice(&size.to_le_bytes());
    p.extend_from_slice(&leds.to_le_bytes());
    for _ in 0..leds {
        p.extend_from_slice(&[r, g, b, 0]);
    }
    openrgb_send(&mut c.stream, idx, 1050, &p)
}

fn openrgb_ping() -> bool {
    with_openrgb(|_| Ok(())).is_ok()
}

fn openrgb_list() -> Result<Vec<PcRgbDevice>, String> {
    with_openrgb(|c| {
        Ok(c.ctrls
            .iter()
            .filter(|x| orgb_is_ram(&x.name))
            .map(|x| PcRgbDevice {
                id: format!("orgb:{}", x.idx),
                name: x.name.clone(),
                kind: "RAM".to_string(),
                vid_pid: format!("ORGB#{}", x.idx),
                backend: "openrgb".to_string(),
            })
            .collect())
    })
}

fn openrgb_set_all(r: u8, g: u8, b: u8) -> Result<u32, String> {
    with_openrgb(|c| {
        let targets: Vec<(u32, u16)> = c
            .ctrls
            .iter()
            .filter(|x| orgb_is_ram(&x.name))
            .map(|x| (x.idx, x.leds))
            .collect();
        for (idx, leds) in &targets {
            orgb_paint(c, *idx, *leds, r, g, b)?;
        }
        Ok(targets.len() as u32)
    })
}

// --- Safe Direct HID Daemon (ASUS AURA MI_02 + Razer Basilisk MI_03 + Razer Kraken MI_03&COL01) ---
fn hid_helper_exe() -> Result<PathBuf, String> {
    let dir = crate::prefs::state_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    let exe = dir.join("roomctl_safe_rgb_v3.exe");
    if exe.exists() {
        return Ok(exe);
    }
    let cs = dir.join("roomctl_safe_rgb_v3.cs");
    std::fs::write(&cs, HID_SAFE_RGB_CS).map_err(|e| e.to_string())?;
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

const HID_SAFE_RGB_CS: &str = r#"using System;
using System.Collections.Generic;
using System.Threading;
using System.Runtime.InteropServices;

class Program {
    [DllImport("hid.dll")] static extern void HidD_GetHidGuid(out Guid g);
    [DllImport("hid.dll", SetLastError = true)] static extern bool HidD_SetFeature(IntPtr h, byte[] buf, int len);
    [DllImport("hid.dll", SetLastError = true)] static extern bool HidD_GetFeature(IntPtr h, byte[] buf, int len);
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

    static List<string> EnumSafePaths() {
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
                if (!string.IsNullOrEmpty(path)) {
                    string up = path.ToUpperInvariant();
                    if (up.Contains("VID_0B05&PID_19AF&MI_02") ||
                        up.Contains("VID_1044&PID_7A4C&MI_00") ||
                        up.Contains("VID_1532&PID_0099&MI_03") ||
                        up.Contains("VID_1532&PID_0549&MI_03&COL01")) {
                        list.Add(path);
                    }
                }
            }
            Marshal.FreeHGlobal(mem);
        }
        SetupDiDestroyDeviceInfoList(set);
        return list;
    }

    static bool SendAura(IntPtr h, byte r, byte g, byte b) {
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

    // Razer Basilisk V3 MI_03: Chroma lighting feature report only (never resets device mode or touches mouse input)
    static bool SendRazerMouse(IntPtr h, byte r, byte g, byte b) {
        byte[] rep = new byte[91];
        rep[0] = 0x00; rep[1] = 0x00; rep[2] = 0x1F;
        rep[6] = 0x09; rep[7] = 0x0F; rep[8] = 0x02;
        rep[9] = 0x00; rep[10] = 0x00; rep[11] = 0x01;
        rep[14] = 0x01; rep[15] = r; rep[16] = g; rep[17] = b;
        byte crc = 0; for (int i = 3; i <= 88; i++) crc ^= rep[i];
        rep[89] = crc;
        if (!HidD_SetFeature(h, rep, 91)) return false;
        Thread.Sleep(6);
        byte[] resp = new byte[91]; resp[0] = 0x00;
        HidD_GetFeature(h, resp, 91);
        return resp[1] == 0x02;
    }

    // Razer Kraken V3 MI_03&COL01: vendor LED report 0x40 only (never touches USB audio)
    static bool SendRazerHeadset(IntPtr h, byte r, byte g, byte b) {
        uint w;
        byte[] mode = new byte[62];
        mode[0] = 0x40; mode[1] = 0x01; mode[2] = 0x00; mode[3] = 0x0F; mode[4] = 0x08;
        WriteFile(h, mode, 62, out w, IntPtr.Zero);
        Thread.Sleep(6);
        byte[] col = new byte[62];
        col[0] = 0x40; col[1] = 0x03; col[2] = 0x00;
        for (int k = 3; k + 2 < 15; k += 3) { col[k] = r; col[k + 1] = g; col[k + 2] = b; }
        return WriteFile(h, col, 62, out w, IntPtr.Zero);
    }

    // Gigabyte AORUS C700G Case (1044:7A4C MI_00): exact reverse-engineered 9-byte Feature Report protocol
    // 0xCA 0x00 (USB source) -> 0xC9 0x01 0x64 0x05 (consistent, 100%) -> 0xCD R G B -> 0xB6 (apply)
    static bool c700Inited = false;
    static bool SendAorusC700(IntPtr h, byte r, byte g, byte b) {
        if (!c700Inited) {
            HidD_SetFeature(h, new byte[] { 0x00, 0xCA, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00 }, 9);
            HidD_SetFeature(h, new byte[] { 0x00, 0xC9, 0x01, 0x64, 0x05, 0x00, 0x00, 0x00, 0x00 }, 9);
            c700Inited = true;
        }
        bool ok = HidD_SetFeature(h, new byte[] { 0x00, 0xCD, r, g, b, 0x00, 0x00, 0x00, 0x00 }, 9);
        HidD_SetFeature(h, new byte[] { 0x00, 0xB6, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00 }, 9);
        return ok;
    }

    static string ApplyTarget(List<string> paths, string target, byte r, byte g, byte b) {
        var hit = new List<string>();
        bool wantAura = target == "all" || target == "aura";
        bool wantCase = target == "all" || target == "case";
        bool wantMouse = target == "all" || target == "mouse";
        bool wantHeadset = target == "all" || target == "headset";
        foreach (var path in paths) {
            string up = path.ToUpperInvariant();
            bool isAura = wantAura && up.Contains("VID_0B05&PID_19AF&MI_02");
            bool isCase = wantCase && up.Contains("VID_1044&PID_7A4C&MI_00");
            bool isMouse = wantMouse && up.Contains("VID_1532&PID_0099&MI_03");
            bool isHeadset = wantHeadset && up.Contains("VID_1532&PID_0549&MI_03&COL01");
            if (!isAura && !isCase && !isMouse && !isHeadset) continue;
            IntPtr h = CreateFile(path, 0xC0000000, 0x03, IntPtr.Zero, 3, 0, IntPtr.Zero);
            if (h == new IntPtr(-1)) continue;
            try {
                if (isAura && SendAura(h, r, g, b) && !hit.Contains("ASUS AURA")) hit.Add("ASUS AURA");
                if (isCase && SendAorusC700(h, r, g, b) && !hit.Contains("AORUS C700G")) hit.Add("AORUS C700G");
                if (isMouse && SendRazerMouse(h, r, g, b) && !hit.Contains("Razer Basilisk V3")) hit.Add("Razer Basilisk V3");
                if (isHeadset && SendRazerHeadset(h, r, g, b) && !hit.Contains("Razer Kraken V3")) hit.Add("Razer Kraken V3");
            } finally { CloseHandle(h); }
        }
        return hit.Count > 0 ? string.Join(", ", hit) : "NONE";
    }

    static bool SendAuraStrip(IntPtr h, byte[] rgb180) {
        uint w = 0;
        bool ok = false;
        for (byte ch = 0; ch < 5; ch++) {
            for (byte start = 0; start < 60; start += 20) {
                byte[] pkt = new byte[65];
                pkt[0] = 0xEC; pkt[1] = 0x40;
                pkt[2] = (byte)(ch | (start == 40 ? 0x80 : 0x00));
                pkt[3] = start; pkt[4] = 20;
                Buffer.BlockCopy(rgb180, start * 3, pkt, 5, 60);
                if (WriteFile(h, pkt, 65, out w, IntPtr.Zero)) ok = true;
            }
        }
        return ok;
    }

    static bool auraInited = false;
    static void EnsureAuraDirect(IntPtr h) {
        if (auraInited) return;
        uint w = 0;
        byte[] stopg2 = new byte[65];
        stopg2[0] = 0xEC; stopg2[1] = 0x52; stopg2[2] = 0x53; stopg2[3] = 0x00; stopg2[4] = 0x01;
        WriteFile(h, stopg2, 65, out w, IntPtr.Zero);
        for (byte ch = 0; ch < 5; ch++) {
            byte[] mode = new byte[65];
            mode[0] = 0xEC; mode[1] = 0x35; mode[2] = ch; mode[3] = 0x00; mode[4] = 0x00; mode[5] = 0xFF;
            WriteFile(h, mode, 65, out w, IntPtr.Zero);
        }
        auraInited = true;
    }

    static string ApplyStrip(List<string> paths, string hex) {
        if (hex.Length < 360) return "NONE";
        byte[] rgb = new byte[180];
        for (int i = 0; i < 180; i++) rgb[i] = Convert.ToByte(hex.Substring(i * 2, 2), 16);
        foreach (var path in paths) {
            if (!path.ToUpperInvariant().Contains("VID_0B05&PID_19AF&MI_02")) continue;
            IntPtr h = CreateFile(path, 0xC0000000, 0x03, IntPtr.Zero, 3, 0, IntPtr.Zero);
            if (h == new IntPtr(-1)) continue;
            try {
                EnsureAuraDirect(h);
                if (SendAuraStrip(h, rgb)) return "ASUS AURA";
            } finally { CloseHandle(h); }
        }
        return "NONE";
    }

    static void Main(string[] args) {
        var paths = EnumSafePaths();
        if (args.Length > 0 && args[0] == "daemon") {
            string line;
            while ((line = Console.ReadLine()) != null) {
                var p = line.Trim().Split(' ');
                if (p.Length >= 2 && p[0] == "strip") {
                    Console.WriteLine(ApplyStrip(paths, p[1]));
                    continue;
                }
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

// --- 25 FPS Per-LED Chroma Studio Engine (Smooth ASUS/Chroma-grade animations) ---
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ChromaLayer {
    pub effect: String,
    pub c1: [u8; 3],
    pub c2: [u8; 3],
    pub speed: u8,
    pub brightness: u8,
    pub reverse: bool,
    pub density: u8, // 1=wide, 2=medium, 3=tight
}

impl Default for ChromaLayer {
    fn default() -> Self {
        Self {
            effect: "rainbow_wave".to_string(),
            c1: [0, 255, 4],
            c2: [0, 160, 255],
            speed: 55,
            brightness: 95,
            reverse: false,
            density: 2,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ChromaStudioConfig {
    pub active: bool,
    pub sync_all: bool,
    pub global: ChromaLayer,
    pub aura: ChromaLayer,
    pub case_rgb: ChromaLayer,
    pub ram: ChromaLayer,
    pub mouse: ChromaLayer,
    pub headset: ChromaLayer,
    pub ble: ChromaLayer,
}

impl Default for ChromaStudioConfig {
    fn default() -> Self {
        Self {
            active: false,
            sync_all: true,
            global: ChromaLayer::default(),
            aura: ChromaLayer::default(),
            case_rgb: ChromaLayer::default(),
            ram: ChromaLayer::default(),
            mouse: ChromaLayer::default(),
            headset: ChromaLayer::default(),
            ble: ChromaLayer::default(),
        }
    }
}

static CHROMA_CFG: OnceLock<Mutex<ChromaStudioConfig>> = OnceLock::new();
static CHROMA_STARTED: OnceLock<()> = OnceLock::new();

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let h = ((h % 1.0) + 1.0) % 1.0 * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f64;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    let (r, g, b) = match i % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    ((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f64, bri: f64) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let r = (a[0] as f64 + (b[0] as f64 - a[0] as f64) * t) * bri;
    let g = (a[1] as f64 + (b[1] as f64 - a[1] as f64) * t) * bri;
    let bl = (a[2] as f64 + (b[2] as f64 - a[2] as f64) * t) * bri;
    (r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, bl.clamp(0.0, 255.0) as u8)
}

fn render_strip(layer: &ChromaLayer, n: usize, t: f64) -> Vec<(u8, u8, u8)> {
    let bri = (layer.brightness.min(100) as f64) / 100.0;
    let spd = 0.15 + (layer.speed.min(100) as f64 / 100.0) * 1.45;
    let dens = match layer.density {
        1 => 0.55,
        3 => 1.85,
        _ => 1.0,
    };
    let dir = if layer.reverse { -1.0 } else { 1.0 };
    let nf = n.max(1) as f64;
    let mut out = Vec::with_capacity(n);

    match layer.effect.as_str() {
        "off" => {
            for _ in 0..n { out.push((0, 0, 0)); }
        }
        "static" => {
            let c = lerp_rgb(layer.c1, layer.c1, 0.0, bri);
            for _ in 0..n { out.push(c); }
        }
        "rainbow_wave" => {
            for i in 0..n {
                let h = (i as f64 / nf) * dens - dir * t * spd * 0.45;
                out.push(hsv_to_rgb(h, 1.0, bri));
            }
        }
        "cyber_pulse" => {
            // silky cyberpunk cyan <-> magenta flowing wave
            for i in 0..n {
                let x = (i as f64 / nf) * std::f64::consts::TAU * dens;
                let w = 0.5 + 0.5 * (x * 1.3 - dir * t * spd * 1.5).sin();
                out.push(lerp_rgb([0, 229, 255], [255, 0, 140], w, bri));
            }
        }
        "emerald_matrix" => {
            // smooth digital neon-green rain droplets with soft glowing tails
            for i in 0..n {
                let mut boost = 0.0f64;
                for s in 0..5 {
                    let phase = (dir * t * spd * (0.48 + s as f64 * 0.13) + s as f64 * 0.41).rem_euclid(1.0);
                    let head = phase * (nf + 8.0) - 4.0;
                    let dist = head - i as f64;
                    if dist >= 0.0 && dist < 10.0 {
                        let tail = (-dist * 0.42).exp();
                        if tail > boost { boost = tail; }
                    }
                }
                out.push(lerp_rgb([0, 18, 2], [0, 255, 4], boost, bri));
            }
        }
        "sunset_glow" => {
            // warm golden-amber <-> coral <-> twilight indigo drift
            for i in 0..n {
                let x = (i as f64 / nf) * std::f64::consts::TAU * dens;
                let w = 0.5 + 0.5 * (x * 1.0 - dir * t * spd * 0.85).sin();
                let c = if w > 0.5 {
                    lerp_rgb([255, 75, 43], [255, 195, 30], (w - 0.5) * 2.0, bri)
                } else {
                    lerp_rgb([58, 18, 120], [255, 75, 43], w * 2.0, bri)
                };
                out.push(c);
            }
        }
        "ice_crystal" => {
            // crisp glacier white <-> ice cyan <-> deep sapphire shimmer
            for i in 0..n {
                let x = (i as f64 / nf) * std::f64::consts::TAU * dens;
                let w = 0.5 + 0.5 * (x * 1.6 - dir * t * spd * 1.0).sin() * (x * 0.8 + t * spd * 0.5).cos();
                let c = if w > 0.72 {
                    lerp_rgb([0, 210, 255], [225, 248, 255], (w - 0.72) / 0.28, bri)
                } else {
                    lerp_rgb([8, 35, 130], [0, 210, 255], w / 0.72, bri)
                };
                out.push(c);
            }
        }
        "vapor_drift" => {
            // silky pastel teal <-> violet <-> rose wave
            for i in 0..n {
                let x = (i as f64 / nf) * std::f64::consts::TAU * dens;
                let w = 0.5 + 0.5 * (x * 1.1 - dir * t * spd * 0.95).sin();
                let c = if w > 0.5 {
                    lerp_rgb([145, 70, 255], [255, 95, 190], (w - 0.5) * 2.0, bri)
                } else {
                    lerp_rgb([0, 225, 210], [145, 70, 255], w * 2.0, bri)
                };
                out.push(c);
            }
        }
        "dual_sweep" => {
            // smooth mirrored dual-beam scanner sweeping from center outward
            let pos = (0.5 - 0.5 * (t * spd * 2.1).cos()) * (nf * 0.5);
            let mid = nf * 0.5;
            for i in 0..n {
                let d1 = ((i as f64) - (mid - pos)).abs();
                let d2 = ((i as f64) - (mid + pos)).abs();
                let g1 = (-d1 * 0.36).exp();
                let g2 = (-d2 * 0.36).exp();
                let boost = g1.max(g2);
                let col = if g1 >= g2 {
                    lerp_rgb([8, 10, 16], layer.c1, boost, bri)
                } else {
                    lerp_rgb([8, 10, 16], layer.c2, boost, bri)
                };
                out.push(col);
            }
        }
        "dropping_stars" => {
            // deep base sky + 6 independent shooting stars with smooth trailing tails
            let base = [
                (layer.c2[0] as f64 * 0.08) as u8,
                (layer.c2[1] as f64 * 0.08) as u8,
                (layer.c2[2] as f64 * 0.08) as u8,
            ];
            for i in 0..n {
                let mut boost = 0.0f64;
                let mut sparkle = 0.0f64;
                for s in 0..6 {
                    let phase = (t * spd * (0.42 + s as f64 * 0.11) + s as f64 * 0.37) % 1.0;
                    let head = phase * (nf + 10.0) - 5.0;
                    let dist = head - i as f64;
                    if dist >= 0.0 && dist < 9.0 {
                        let tail = (-dist * 0.48).exp();
                        if tail > boost { boost = tail; }
                        if dist < 1.2 { sparkle = (1.0 - dist / 1.2).max(sparkle); }
                    }
                }
                let mut col = lerp_rgb(base, layer.c1, boost, bri);
                if sparkle > 0.1 {
                    col.0 = (col.0 as f64 + 140.0 * sparkle * bri).min(255.0) as u8;
                    col.1 = (col.1 as f64 + 140.0 * sparkle * bri).min(255.0) as u8;
                    col.2 = (col.2 as f64 + 140.0 * sparkle * bri).min(255.0) as u8;
                }
                out.push(col);
            }
        }
        "comet" => {
            let head = ((t * spd * 0.55) % 1.0) * nf;
            for i in 0..n {
                let mut d = head - i as f64;
                if d < 0.0 { d += nf; }
                let tail = (-d * 0.24).exp();
                let mix = (tail * 1.2).clamp(0.0, 1.0);
                let col = lerp_rgb(layer.c2, layer.c1, mix, bri * (0.12 + 0.88 * tail));
                out.push(col);
            }
        }
        "aurora" => {
            for i in 0..n {
                let x = i as f64 / nf * std::f64::consts::TAU;
                let w1 = 0.5 + 0.5 * (x * 1.2 - t * spd * 1.1).sin();
                let w2 = 0.5 + 0.5 * (x * 2.1 + t * spd * 0.7).cos();
                let mix = (w1 * 0.65 + w2 * 0.35).clamp(0.0, 1.0);
                out.push(lerp_rgb(layer.c1, layer.c2, mix, bri * (0.45 + 0.55 * w2)));
            }
        }
        "fire" => {
            for i in 0..n {
                let x = i as f64 / nf;
                let flick = 0.55
                    + 0.25 * (x * 9.0 - t * spd * 4.5).sin()
                    + 0.20 * (x * 17.0 - t * spd * 7.2).cos();
                let heat = (flick * (1.0 - x * 0.35)).clamp(0.0, 1.0);
                let c = if heat > 0.65 {
                    lerp_rgb([255, 70, 0], [255, 210, 40], (heat - 0.65) / 0.35, bri)
                } else {
                    lerp_rgb([120, 8, 0], [255, 70, 0], heat / 0.65, bri)
                };
                out.push(c);
            }
        }
        "ocean" => {
            for i in 0..n {
                let x = i as f64 / nf * std::f64::consts::TAU;
                let w = 0.5 + 0.5 * (x * 1.5 - t * spd * 0.9).sin() * (x * 0.7 + t * spd * 0.4).cos();
                out.push(lerp_rgb([0, 28, 120], [0, 225, 255], w, bri));
            }
        }
        "plasma" => {
            for i in 0..n {
                let x = i as f64 / nf * std::f64::consts::TAU;
                let w = 0.5 + 0.5 * (x * 2.0 - t * spd * 1.6).sin();
                out.push(lerp_rgb(layer.c1, layer.c2, w, bri));
            }
        }
        "breathe" => {
            let w = 0.5 - 0.5 * (t * spd * 1.6).cos();
            let c = lerp_rgb(layer.c2, layer.c1, w, bri * (0.15 + 0.85 * w));
            for _ in 0..n { out.push(c); }
        }
        _ => {
            let c = lerp_rgb(layer.c1, layer.c1, 0.0, bri);
            for _ in 0..n { out.push(c); }
        }
    }
    out
}

fn hid_set_aura_strip(leds: &[(u8, u8, u8)]) -> Result<(), String> {
    let mut hex = String::with_capacity(360);
    for i in 0..60 {
        let (r, g, b) = leds.get(i).copied().unwrap_or((0, 0, 0));
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{r:02X}{g:02X}{b:02X}");
    }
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
        if writeln!(d.stdin, "strip {hex}").is_ok() && d.stdin.flush().is_ok() {
            let mut resp = String::new();
            let _ = d.stdout.read_line(&mut resp);
            return Ok(());
        }
    }
    *guard = None;
    Err("strip daemon reset".to_string())
}

fn openrgb_set_strip(leds: &[(u8, u8, u8)]) -> Result<(), String> {
    with_openrgb(|c| {
        let targets: Vec<(u32, u16)> = c
            .ctrls
            .iter()
            .filter(|x| orgb_is_ram(&x.name))
            .map(|x| (x.idx, x.leds))
            .collect();
        for (idx, count) in targets {
            if count == 0 { continue; }
            if !c.custom_set.contains(&idx) {
                openrgb_send(&mut c.stream, idx, 1100, &[])?;
                c.custom_set.push(idx);
            }
            let size: u32 = 4 + 2 + count as u32 * 4;
            let mut p = Vec::with_capacity(size as usize);
            p.extend_from_slice(&size.to_le_bytes());
            p.extend_from_slice(&count.to_le_bytes());
            for i in 0..count as usize {
                let src_idx = (i * leds.len()) / (count as usize).max(1);
                let (r, g, b) = leds.get(src_idx).copied().unwrap_or((0, 0, 0));
                p.extend_from_slice(&[r, g, b, 0]);
            }
            openrgb_send(&mut c.stream, idx, 1050, &p)?;
        }
        Ok(())
    })
}

pub fn apply_chroma_studio(json_str: &str) -> Result<String, String> {
    let cfg: ChromaStudioConfig = serde_json::from_str(json_str).map_err(|e| format!("bad chroma config: {e}"))?;
    let active = cfg.active;
    let saved_json = if active { json_str.to_string() } else { String::new() };
    crate::prefs::update(|p| p.chroma_json = saved_json);
    let label = if cfg.sync_all {
        cfg.global.effect.clone()
    } else {
        "custom per-device".to_string()
    };
    let lock = CHROMA_CFG.get_or_init(|| Mutex::new(ChromaStudioConfig::default()));
    match lock.lock() {
        Ok(mut g) => *g = cfg,
        Err(e) => *e.into_inner() = cfg,
    }
    ensure_chroma_thread();
    if active {
        Ok(format!("chroma studio running: {label}"))
    } else {
        Ok("chroma studio stopped".to_string())
    }
}

pub fn stop_chroma_studio() {
    crate::prefs::update(|p| p.chroma_json.clear());
    if let Some(lock) = CHROMA_CFG.get() {
        match lock.lock() {
            Ok(mut g) => g.active = false,
            Err(e) => e.into_inner().active = false,
        }
    }
}

fn ensure_chroma_thread() {
    CHROMA_STARTED.get_or_init(|| {
        std::thread::spawn(|| {
            let start = Instant::now();
            let mut tick: u64 = 0;
            loop {
                let cfg = CHROMA_CFG
                    .get()
                    .and_then(|m| m.lock().ok().map(|g| g.clone()))
                    .unwrap_or_default();
                if !cfg.active {
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                let t = start.elapsed().as_secs_f64();
                let aura_layer = if cfg.sync_all { &cfg.global } else { &cfg.aura };
                let case_layer = if cfg.sync_all { &cfg.global } else { &cfg.case_rgb };
                let ram_layer = if cfg.sync_all { &cfg.global } else { &cfg.ram };
                let mouse_layer = if cfg.sync_all { &cfg.global } else { &cfg.mouse };
                let headset_layer = if cfg.sync_all { &cfg.global } else { &cfg.headset };
                let ble_layer = if cfg.sync_all { &cfg.global } else { &cfg.ble };

                // 25 FPS per-LED streaming on ASUS AURA (Motherboard + Strimer + Fans)
                let aura_leds = render_strip(aura_layer, 60, t);
                let _ = hid_set_aura_strip(&aura_leds);

                // 25 FPS per-LED streaming on Corsair DDR5 RAM (OpenRGB)
                let ram_leds = if cfg.sync_all {
                    aura_leds.clone()
                } else {
                    render_strip(ram_layer, 20, t)
                };
                let _ = openrgb_set_strip(&ram_leds);

                // ~12 FPS on Gigabyte AORUS C700G Case + Razer Mouse & Headset
                if tick % 2 == 0 {
                    let cc = render_strip(case_layer, 12, t)[0];
                    let _ = hid_set_target("case", cc.0, cc.1, cc.2);
                    let mc = render_strip(mouse_layer, 12, t)[0];
                    let _ = hid_set_target("mouse", mc.0, mc.1, mc.2);
                    let hc = render_strip(headset_layer, 12, t)[0];
                    let _ = hid_set_target("headset", hc.0, hc.1, hc.2);
                }

                // ~5 FPS on BLE Room LED strips (prevents GATT congestion)
                if tick % 5 == 0 {
                    let bc = render_strip(ble_layer, 12, t)[0];
                    let lights = crate::prefs::get().ble_lights;
                    for l in lights {
                        let _ = crate::ble::set_rgb(&l.mac, &l.family, bc.0, bc.1, bc.2);
                    }
                }

                tick = tick.wrapping_add(1);
                std::thread::sleep(Duration::from_millis(40));
            }
        });
    });
}
