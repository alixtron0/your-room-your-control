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
    pub start_with_windows: bool,
    pub start_minimized: bool,
    pub close_to_tray: bool,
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
            start_with_windows: false,
            start_minimized: false,
            close_to_tray: true,
        }
    }
}

pub fn set_windows_autostart(enable: bool) -> Result<(), String> {
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let name = "YourRoomYourControl";
    let mut cmd = std::process::Command::new("reg");
    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let val = format!("\"{}\" --minimized", exe.display());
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
    if let Ok(text) = serde_json::to_string_pretty(&snap) {
        let _ = std::fs::write(state_path(), text);
    }
}
