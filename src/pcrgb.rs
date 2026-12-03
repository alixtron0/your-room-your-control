// safe pc rgb controller:
// only controls ASUS AURA USB Gen2 (0B05:19AF MI_02: motherboard + ARGB headers for Strimer & fans)
// never touches keyboards, mice, headsets, or unknown HID devices.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;

struct HidDaemon {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

static HID_DAEMON: OnceLock<Mutex<Option<HidDaemon>>> = OnceLock::new();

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
    ("VID_3633&PID_0009", "DeepCool Mystique 360 Pump RGB", "Cooler"),
];

const RGB_CONFLICT_PROCS: &[&str] = &[
    "ArmouryCrate.Service",
    "ArmourySwAgent",
    "LightingService",
    "SignalRgb",
    "SignalRgbService",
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

// stops conflicting ASUS/SignalRGB services via UAC so motherboard & ARGB lights stay under our control
pub fn take_priority_control() -> Result<String, String> {
    let ps_inner = r#"$svcs = @('ArmouryCrateService','LightingService','SignalRgbService')
foreach($s in $svcs) { Stop-Service -Name $s -Force -ErrorAction SilentlyContinue }
$procs = @('ArmouryCrate*','ArmourySwAgent','ArmourySocketServer','LightingService','SignalRgb*')
foreach($p in $procs) { Get-Process -Name $p -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue }"#;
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
        Ok("priority rgb control acquired (conflicting motherboard services stopped)".to_string())
    } else {
        Err("uac prompt cancelled or failed".to_string())
    }
}

pub fn discover_status() -> PcRgbStatus {
    let mut devices = Vec::new();
    let mut cmd = Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-Command",
        "Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -match '^(USB|HID)\\\\VID_' } | Select-Object -ExpandProperty InstanceId",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Ok(out) = cmd.output() {
        let text = String::from_utf8_lossy(&out.stdout).to_uppercase();
        for (vp, name, kind) in KNOWN_USB_RGB {
            if text.contains(vp) {
                devices.push(PcRgbDevice {
                    id: (*vp).to_string(),
                    name: (*name).to_string(),
                    kind: (*kind).to_string(),
                    vid_pid: (*vp).to_string(),
                    backend: "hid".to_string(),
                });
            }
        }
    }
    PcRgbStatus {
        openrgb_connected: false,
        devices,
        conflicts: detect_conflicts(),
    }
}

pub fn status_json() -> String {
    serde_json::to_string(&discover_status()).unwrap_or_else(|_| "{}".to_string())
}

pub fn set_all_rgb(r: u8, g: u8, b: u8) -> Result<String, String> {
    match hid_set_aura(r, g, b) {
        Ok(msg) if !msg.is_empty() && msg != "NONE" => {
            Ok(format!("pc rgb #{r:02X}{g:02X}{b:02X} -> {msg}"))
        }
        Ok(_) => Ok(format!("rgb #{r:02X}{g:02X}{b:02X} sent")),
        Err(e) => Err(e),
    }
}

pub fn set_device_rgb(id: &str, r: u8, g: u8, b: u8) -> Result<String, String> {
    if id.to_uppercase().contains("0B05") {
        return set_all_rgb(r, g, b);
    }
    Ok(format!("device {id} ignored (only motherboard/ARGB is enabled)"))
}

fn hid_helper_exe() -> Result<PathBuf, String> {
    let dir = crate::prefs::state_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    let exe = dir.join("roomctl_aura_only_v1.exe");
    if exe.exists() {
        return Ok(exe);
    }
    let cs = dir.join("roomctl_aura_only_v1.cs");
    std::fs::write(&cs, HID_AURA_CS).map_err(|e| e.to_string())?;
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

fn hid_set_aura(r: u8, g: u8, b: u8) -> Result<String, String> {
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
        if writeln!(d.stdin, "{r} {g} {b}").is_ok() && d.stdin.flush().is_ok() {
            let mut resp = String::new();
            if d.stdout.read_line(&mut resp).is_ok() && !resp.trim().is_empty() {
                return Ok(resp.trim().to_string());
            }
        }
    }
    *guard = None;
    Err("hid daemon restarted".to_string())
}

const HID_AURA_CS: &str = r#"using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

class Program {
    [DllImport("hid.dll")] static extern void HidD_GetHidGuid(out Guid g);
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

    static List<string> EnumAuraPaths() {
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
                if (!string.IsNullOrEmpty(path) && path.ToUpperInvariant().Contains("VID_0B05&PID_19AF&MI_02")) {
                    list.Add(path);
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

    static string Apply(List<string> paths, byte r, byte g, byte b) {
        foreach (var path in paths) {
            IntPtr h = CreateFile(path, 0xC0000000, 0x03, IntPtr.Zero, 3, 0, IntPtr.Zero);
            if (h == new IntPtr(-1)) continue;
            try {
                if (SendAura(h, r, g, b)) return "ASUS AURA";
            } finally { CloseHandle(h); }
        }
        return "NONE";
    }

    static void Main(string[] args) {
        var paths = EnumAuraPaths();
        if (args.Length > 0 && args[0] == "daemon") {
            string line;
            while ((line = Console.ReadLine()) != null) {
                var p = line.Trim().Split(' ');
                if (p.Length >= 3) {
                    byte r, g, b;
                    if (byte.TryParse(p[0], out r) && byte.TryParse(p[1], out g) && byte.TryParse(p[2], out b)) {
                        Console.WriteLine(Apply(paths, r, g, b));
                        continue;
                    }
                }
                Console.WriteLine("NONE");
            }
            return;
        }
        if (args.Length < 3) return;
        Console.WriteLine(Apply(paths, byte.Parse(args[0]), byte.Parse(args[1]), byte.Parse(args[2])));
    }
}
"#;
