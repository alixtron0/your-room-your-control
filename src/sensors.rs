// system sensors: the gpu through nvidia-smi, load and memory through sysinfo

use std::process::Command;

use crate::device::{self, DeviceError, Mystique};

#[derive(Clone, Default)]
pub struct Snapshot {
    pub cpu_load: f32,
    pub ram_used: u64,
    pub ram_total: u64,
    pub gpu_temp: Option<u32>,
    pub gpu_load: Option<u32>,
    pub cpu_temp: Option<f32>,
    pub cpu_freq_ghz: Option<f32>,
}

pub fn snapshot() -> Snapshot {
    let sys = sysinfo::System::new_all();
    let gpu = nvidia_gpu();
    Snapshot {
        cpu_load: sys.global_cpu_usage(),
        ram_used: sys.used_memory(),
        ram_total: sys.total_memory(),
        gpu_temp: gpu.0,
        gpu_load: gpu.1,
        cpu_temp: cpu_temp(),
        cpu_freq_ghz: None,
    }
}

// one line like "45, 12" from nvidia-smi
fn nvidia_gpu() -> (Option<u32>, Option<u32>) {
    let mut cmd = Command::new("nvidia-smi");
    cmd.args(["--query-gpu=temperature.gpu,utilization.gpu", "--format=csv,noheader,nounits"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output();
    let out = match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return (None, None),
    };
    let parts: Vec<&str> = out.lines().next().unwrap_or("").split(',').map(|p| p.trim()).collect();
    if parts.len() < 2 {
        return (None, None);
    }
    (parts[0].parse().ok(), parts[1].parse().ok())
}

// no wmi thermal zone on this platform, so the source is pluggable; lhm is not wired yet
pub fn cpu_temp() -> Option<f32> {
    None
}

// write the live values into the firmware dashboard on OUT2 (zero flash wear, zero loading screen)
pub fn feed(dev: &Mystique, snap: &Snapshot) -> Result<(), DeviceError> {
    let mut p = [0u8; 39];
    let ram_pct = if snap.ram_total > 0 {
        (snap.ram_used as f64 / snap.ram_total as f64 * 100.0) as f32
    } else {
        0.0
    };
    put(&mut p, 0, snap.cpu_temp.unwrap_or(0.0));
    put(&mut p, 3, snap.cpu_load);
    put(&mut p, 6, ram_pct);
    if let Some(ghz) = snap.cpu_freq_ghz {
        put(&mut p, 18, ghz);
    }
    dev.send_ep(device::OUT2, device::CMD_SENSORS, &p).map(|_| ())
}

// three-byte field: u16 whole, u8 hundredths (matches deepcool wire format)
fn put(p: &mut [u8], off: usize, v: f32) {
    let hundredths = (v.max(0.0) * 100.0).round() as u32;
    let whole = (hundredths / 100).min(0xFFFF) as u16;
    let frac = (hundredths % 100) as u8;
    p[off..off + 2].copy_from_slice(&whole.to_le_bytes());
    p[off + 2] = frac;
}

impl Snapshot {
    pub fn line(&self) -> String {
        let temp = self.cpu_temp.map(|t| format!("{t:.1}")).unwrap_or_else(|| "-".to_string());
        let gpu = self.gpu_temp.map(|t| format!("{t}")).unwrap_or_else(|| "-".to_string());
        format!(
            "cpu {}% {}c  gpu {}  ram {}mb/{}mb",
            self.cpu_load,
            temp,
            gpu,
            self.ram_used / 1024 / 1024,
            self.ram_total / 1024 / 1024,
        )
    }
}
