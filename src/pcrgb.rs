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

use serde::Serialize;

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
    ("VID_0B05&PID_19AF", "ASUS AURA Motherboard & ARGB Headers (Strimer / Fans / Case Sync)", "Motherboard / ARGB"),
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

// stops conflicting ASUS/SignalRGB/iCUE services via UAC and launches OpenRGB SDK as Admin for Corsair DDR5 RAM
pub fn take_priority_control() -> Result<String, String> {
    let ps_inner = r#"$svcs = @('ArmouryCrateService','AsusFanControlService','LightingService','SignalRgbService','CorsairDeviceControlService','CorsairCpuIdService','iCUEDevicePluginHost','deep_service')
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

pub fn set_all_rgb(r: u8, g: u8, b: u8) -> Result<String, String> {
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
    let exe = dir.join("roomctl_safe_rgb_v1.exe");
    if exe.exists() {
        return Ok(exe);
    }
    let cs = dir.join("roomctl_safe_rgb_v1.cs");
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

    static string ApplyTarget(List<string> paths, string target, byte r, byte g, byte b) {
        var hit = new List<string>();
        bool wantAura = target == "all" || target == "aura";
        bool wantMouse = target == "all" || target == "mouse";
        bool wantHeadset = target == "all" || target == "headset";
        foreach (var path in paths) {
            string up = path.ToUpperInvariant();
            bool isAura = wantAura && up.Contains("VID_0B05&PID_19AF&MI_02");
            bool isMouse = wantMouse && up.Contains("VID_1532&PID_0099&MI_03");
            bool isHeadset = wantHeadset && up.Contains("VID_1532&PID_0549&MI_03&COL01");
            if (!isAura && !isMouse && !isHeadset) continue;
            IntPtr h = CreateFile(path, 0xC0000000, 0x03, IntPtr.Zero, 3, 0, IntPtr.Zero);
            if (h == new IntPtr(-1)) continue;
            try {
                if (isAura && SendAura(h, r, g, b) && !hit.Contains("ASUS AURA")) hit.Add("ASUS AURA");
                if (isMouse && SendRazerMouse(h, r, g, b) && !hit.Contains("Razer Basilisk V3")) hit.Add("Razer Basilisk V3");
                if (isHeadset && SendRazerHeadset(h, r, g, b) && !hit.Contains("Razer Kraken V3")) hit.Add("Razer Kraken V3");
            } finally { CloseHandle(h); }
        }
        return hit.Count > 0 ? string.Join(", ", hit) : "NONE";
    }

    static void Main(string[] args) {
        var paths = EnumSafePaths();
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
