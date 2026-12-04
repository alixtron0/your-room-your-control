// conflict manager for vendor apps that hold the device exclusively

use std::process::Command;

use crate::config::Config;

const CONFLICT_PATTERNS: &[&str] = &["deepcool", "deep_service"];

fn is_conflict(name: &str) -> bool {
    let low = name.to_lowercase();
    CONFLICT_PATTERNS.iter().any(|p| low.contains(p))
}

fn process_sys() -> sysinfo::System {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    sys
}

pub fn list_conflicts() -> Vec<String> {
    let sys = process_sys();
    let mut found = Vec::new();
    for p in sys.processes().values() {
        let name = p.name().to_string_lossy().to_string();
        if is_conflict(&name) && !found.iter().any(|x: &String| x.eq_ignore_ascii_case(&name)) {
            found.push(name);
        }
    }
    found.sort();
    found
}

pub fn terminate_conflicts() -> String {
    let mut killed = Vec::new();
    let mut failed = Vec::new();

    // stop the windows helper service first (including NSSM-backed "Deep Cool Helper Service") so it does not respawn
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        for svc in ["Deep Cool Helper Service", "deep_service", "DeepCoolService"] {
            let _ = Command::new("sc").args(["stop", svc]).creation_flags(0x0800_0000).output();
        }
    }

    let sys = process_sys();
    for p in sys.processes().values() {
        let name = p.name().to_string_lossy().to_string();
        if !is_conflict(&name) {
            continue;
        }
        if p.kill() {
            if !killed.iter().any(|x: &String| x.eq_ignore_ascii_case(&name)) {
                killed.push(name);
            }
        } else {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let pid = p.pid().as_u32().to_string();
                let ok = Command::new("taskkill")
                    .args(["/F", "/T", "/PID", &pid])
                    .creation_flags(0x0800_0000)
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if ok {
                    if !killed.iter().any(|x: &String| x.eq_ignore_ascii_case(&name)) {
                        killed.push(name);
                    }
                    continue;
                }
            }
            if !failed.iter().any(|x: &String| x.eq_ignore_ascii_case(&name)) {
                failed.push(name);
            }
        }
    }

    if killed.is_empty() && failed.is_empty() {
        return String::new();
    }
    if failed.is_empty() {
        return format!("terminated: {}", killed.join(", "));
    }
    if killed.is_empty() {
        return format!(
            "could not stop {} (run as administrator to stop system service)",
            failed.join(", ")
        );
    }
    format!(
        "terminated {}, still running: {} (needs admin)",
        killed.join(", "),
        failed.join(", ")
    )
}

// returns "" when free, otherwise what was done or what blocks us, so a gui can show it
pub fn ensure_free(cfg: &Config) -> String {
    let running = list_conflicts();
    if running.is_empty() {
        return String::new();
    }
    if cfg.device.kill_conflict {
        return terminate_conflicts();
    }
    format!(
        "conflict: {} running, close it or enable auto-terminate in Settings",
        running.join(", ")
    )
}
