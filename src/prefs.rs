// persistent user preferences saved in %APPDATA%\roomctl\state.json

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPrefs {
    pub scene: String,
    pub dashboard: Option<u8>,
    pub tick_ms: u64,
    pub brightness: u8,
    pub rgb_source: u8,
    pub tv_ip: String,
    pub tv_mac: String,
    pub tv_mode: String,
    pub tv_quality: String,
    pub tv_banner: String,
    pub tv_custom_html: String,
    pub tv_auto_launch: bool,
    pub tv_auto_mode: String,
    pub tv_skip_tv: bool,
    pub ble_lights: Vec<crate::ble::BleLight>,
    pub rgb_mode: String,
    pub chroma_json: String,
    pub pc_rgb_hex: String,
    pub start_with_windows: bool,
    pub start_minimized: bool,
    pub close_to_tray: bool,
    pub run_as_admin: bool,
}

impl Default for AppPrefs {
    fn default() -> Self {
        Self {
            scene: String::new(),
            dashboard: None,
            tick_ms: 5000,
            brightness: 80,
            rgb_source: 2,
            tv_ip: "192.168.100.35".to_string(),
            tv_mac: "78:ab:bb:a2:d3:91".to_string(),
            tv_mode: "mission".to_string(),
            tv_quality: "1080p30".to_string(),
            tv_banner: String::new(),
            tv_custom_html: String::new(),
            tv_auto_launch: true,
            tv_auto_mode: "display".to_string(),
            tv_skip_tv: true,
            ble_lights: Vec::new(),
            rgb_mode: "manual".to_string(),
            chroma_json: String::new(),
            pc_rgb_hex: String::new(),
            start_with_windows: false,
            start_minimized: false,
            close_to_tray: true,
            run_as_admin: false,
        }
    }
}

pub fn set_windows_autostart(enable: bool) -> Result<(), String> {
    set_windows_autostart_mode(enable, false)
}

pub fn set_windows_autostart_mode(enable: bool, as_admin: bool) -> Result<(), String> {
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let name = "YourRoomYourControl";
    let task_name = "YourRoomYourControl_Admin";
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_str = exe.display().to_string();

    if enable && as_admin {
        // remove non-admin HKCU Run entry and register an elevated ONLOGON Scheduled Task (requires one-time UAC)
        let mut del = std::process::Command::new("reg");
        del.args(["delete", key, "/v", name, "/f"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            del.creation_flags(0x0800_0000);
        }
        let _ = del.output();
        let exe_dir = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
        let ps = format!(
            "$act = New-ScheduledTaskAction -Execute '{}' -Argument '--minimized' -WorkingDirectory '{}'; \
             $trig = New-ScheduledTaskTrigger -AtLogOn; \
             $prin = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Highest; \
             $set = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit 0; \
             Register-ScheduledTask -TaskName '{}' -Action $act -Trigger $trig -Principal $prin -Settings $set -Force",
            exe_str.replace('\'', "''"),
            exe_dir.replace('\'', "''"),
            task_name
        );
        let script = std::env::temp_dir().join("roomctl_admin_startup.ps1");
        std::fs::write(&script, ps).map_err(|e| e.to_string())?;
        let elevate = format!(
            "Start-Process powershell -Verb RunAs -Wait -ArgumentList '-NoProfile -ExecutionPolicy Bypass -File \"{}\"'",
            script.display()
        );
        let mut cmd = std::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-Command", &elevate]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let out = cmd.output().map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(());
        }
        return Err("uac prompt cancelled or failed".to_string());
    }

    // clean up admin scheduled task if switching off or back to standard startup
    let mut sch = std::process::Command::new("schtasks");
    sch.args(["/Delete", "/TN", task_name, "/F"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        sch.creation_flags(0x0800_0000);
    }
    let _ = sch.output();

    let mut cmd = std::process::Command::new("reg");
    if enable {
        let val = format!("\"{}\" --minimized", exe_str);
        cmd.args(["add", key, "/v", name, "/t", "REG_SZ", "/d", &val, "/f"]);
    } else {
        cmd.args(["delete", key, "/v", name, "/f"]);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() || !enable {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn relaunch_as_admin() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let cmd_str = format!("Start-Process -FilePath '{}' -Verb RunAs", exe.display().to_string().replace('\'', "''"));
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-Command", &cmd_str]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err("uac cancelled".to_string())
    }
}

static PREFS: OnceLock<Mutex<AppPrefs>> = OnceLock::new();

pub fn state_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("roomctl");
        let _ = std::fs::create_dir_all(&p);
        return p.join("state.json");
    }
    PathBuf::from("state.json")
}

fn store() -> &'static Mutex<AppPrefs> {
    PREFS.get_or_init(|| {
        let loaded = std::fs::read_to_string(state_path())
            .ok()
            .and_then(|s| serde_json::from_str::<AppPrefs>(&s).ok())
            .unwrap_or_default();
        Mutex::new(loaded)
    })
}

pub fn get() -> AppPrefs {
    match store().lock() {
        Ok(g) => g.clone(),
        Err(e) => e.into_inner().clone(),
    }
}

pub fn json() -> String {
    serde_json::to_string(&get()).unwrap_or_else(|_| "{}".to_string())
}

pub fn update<F: FnOnce(&mut AppPrefs)>(f: F) {
    let snap = {
        let mut g = match store().lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        f(&mut g);
        g.clone()
    };
    if cfg!(test) {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(&snap) {
        let _ = std::fs::write(state_path(), text);
    }
}
