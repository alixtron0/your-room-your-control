<div align="center">

# Your Room Your Control (`YRYC`)

**One fast, local-first Rust + Tauri v2 control center for your entire desk & room.**  
DeepCool Mystique LCD · Samsung Smart TV Live Studio · PC & BLE RGB Ambilight · Phone Trackpad & Remote · Drop-In JSON Plugins.

[![Release](https://img.shields.io/github/v/release/alixtron0/your-room-your-control?style=flat-square&color=22c55e)](https://github.com/alixtron0/your-room-your-control/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/alixtron0/your-room-your-control/release.yml?style=flat-square&label=Windows%20Build)](https://github.com/alixtron0/your-room-your-control/actions)
[![Rust](https://img.shields.io/badge/Rust-2024-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Tauri](https://img.shields.io/badge/Tauri-v2-38bdf8?style=flat-square&logo=tauri)](https://tauri.app/)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11-0ea5e9?style=flat-square)](https://github.com/alixtron0/your-room-your-control/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-94a3b8?style=flat-square)](LICENSE)

</div>

---

## Why `YRYC`?

> **Say NO to bloated big-company apps that hog gigabytes of RAM, spy on your telemetry, force logins, and break your hardware.**  
> **Your Room Your Control** is built in **pure native Rust** — light as a feather, blazing fast, 100% local, zero cloud, zero tracking, zero subscriptions.

Tired of running 6 heavy vendor apps (Armoury Crate, SignalRGB, iCUE, DeepCool, Razer Synapse, TV remote apps) that fight over USB/SMBus ports and harvest your data in the background?

**Your Room Your Control** replaces all of them with **one ultra-lightweight native Rust app** that starts silently in your Windows System Tray, claims priority hardware control, and syncs your entire desk & room over USB, Bluetooth LE, and local Wi-Fi.

---

## What It Controls

| Module | Highlights |
| --- | --- |
| **DeepCool Mystique 360 LCD** | Direct USB (`3633:0009`), pure-Rust 4:2:0 baseline JPEG encoder, **Zero-Reload Built-in Live Dashboard**, **24 FPS parallel animated HTML/CSS/JS templates**, Visual LCD Designer, Pump RGB & `deep_service` Conflict Guard |
| **Samsung Smart TV Studio** | Dynamic UPnP discovery + auto-launch full-screen live dashboard (`MainTVAgent2::RunBrowser`), **18 live animated templates** (Mission Control, Audio Reactor with Windows Now Playing music, Neon Green 3D, Electric Blue 3D, Cyber Cockpit HUD, Matrix, Studio Clock), **16:9 Visual TV Designer**, **1080p60 NVIDIA NVENC Screen Mirror** with AAC audio, direct-from-disk **Movie Player** (HTTP Range seeking), Auto-Watchdog (*Don't override TV/HDMI*), Live Banner & Sleep Timer |
| **25 FPS Chroma Studio (PC & BLE RGB)** | **14 silky per-LED effects** (Rainbow Wave, Dropping Stars, Comet Trail, Cyber Aurora, Cyberpunk Neon, Emerald Rain, Fire & Embers, Ocean Ripple, Sunset Horizon, Arctic Frost, Vaporwave Drift, Dual Scanner, Neon Plasma, Smooth Breathe) + **Direction / Density / Saved Custom Presets** + **Per-Device Independent Mode**. Direct native HID for **ASUS AURA** (`0B05:19AF` Motherboard / Lian Li Strimer / ARGB Fans), **Gigabyte AORUS C700G Case** (`1044:7A4C`), **Razer Basilisk V3** & **Razer Kraken V3** + OpenRGB v4 for **Corsair Vengeance RGB DDR5 RAM** + WinRT BLE daemon for room LED strips |
| **Phone Web Remote Hub** | Built-in local server (`:18767`) with **offline QR Code scanner** — open `http://<PC-IP>:18767` on iPhone or Android for a smooth **Touch Trackpad**, **Keyboard & Shortcuts**, **PC Media/Volume**, and full **TV + Room RGB** controls |
| **Hardware Monitoring** | Live CPU temp/clock/power (`sysinfo` + MSI Afterburner `MAHMSharedMemory`), GPU (`nvidia-smi`), RAM, and optional LibreHardwareMonitor with drag-and-drop pinned cards |
| **Startup & System Tray** | Optional **Launch on Windows Startup** (`--minimized`), **Close to System Tray**, and full persistent state in `%APPDATA%\roomctl\state.json` |
| **Zero-Code JSON Plugins** | Drop any `.json` file into `plugins/` to add WLED, ESP32, Home Assistant, Shelly, or custom HTTP devices in 30 seconds — no Rust compilation required |

---

## Download & Quick Start

### Option A: Download Ready-to-Run `.exe` (Recommended)
1. Go to [**Releases**](https://github.com/alixtron0/your-room-your-control/releases) and download `YourRoomYourControl-windows-x64-portable.zip` (or `YourRoomYourControl-windows-x64.exe`).
2. Extract and run `YourRoomYourControl-windows-x64.exe`.
3. Open **Settings → Startup & System Tray** to enable **Launch on Windows startup**.

### Option B: Build from Source
```powershell
git clone https://github.com/alixtron0/your-room-your-control.git
cd your-room-your-control
cargo run --manifest-path gui/src-tauri/Cargo.toml
```

### Prerequisites
- **Windows 10 / 11 (x64)**
- Optional: `ffmpeg` in `PATH` (for Samsung TV 1080p60 NVENC screen mirroring)
- Optional: [OpenRGB](https://openrgb.org/) SDK Server (`127.0.0.1:6742`) for SMBus Corsair RAM lighting (auto-launched by **Take Priority Control (Admin)**)

---

## Adding Your Own Devices (For Humans & AI Agents)

`YRYC` is designed to be effortlessly extensible by both humans and AI coding assistants:
- **Zero-code JSON plugins**: Drop a `.json` manifest into `plugins/` (see [`plugins/example-wled.json`](plugins/example-wled.json)).
- **Native Rust drivers**: Add a module in `src/` and expose thin async Tauri commands in `gui/src-tauri/src/main.rs`.

Full guide: [**`docs/ADDING_DEVICES.md`**](docs/ADDING_DEVICES.md)

---

## Architecture

```text
your-room-your-control/
├── .github/workflows/release.yml   # Automated CI tests + Windows .exe Release builder
├── docs/ADDING_DEVICES.md          # Human & AI guide to adding devices & plugins
├── plugins/example-wled.json       # Drop-in zero-code device plugin example
├── src/
│   ├── engine.rs                   # Core orchestrator, scenes & Mystique LCD loop
│   ├── monitor.rs                  # Hardware telemetry (sysinfo, Afterburner MAHM, nvidia-smi, LHM)
│   ├── tv.rs                       # Samsung dynamic UPnP, 18 live templates (:18766), NVENC mirror, Movie Range server
│   ├── ble.rs                      # WinRT BLE daemon, Screen Ambilight & Dual-Zone Wave engine
│   ├── pcrgb.rs                    # Persistent HID daemon (ASUS/Gigabyte/Razer), OpenRGB SDK (Corsair RAM) & UAC Takeover
│   ├── hub.rs                      # Mobile Web Remote & Trackpad Hub (:18767)
│   ├── plugins.rs                  # Zero-code JSON plugin loader
│   ├── prefs.rs                    # Persistent settings + Windows Startup registry helper
│   ├── render.rs                   # 24fps parallel headless renderer for LCD templates
│   └── jpeg420.rs                  # Pure-Rust 4:2:0 baseline JPEG encoder
├── templates/                      # Static & 24fps animated HTML/CSS/JS LCD templates
└── gui/                            # Thin async Tauri v2 shell + Apple-inspired graphite UI
```

---

## Contributing & Star History

Pull requests, new device drivers, LCD/TV templates, and JSON plugins are always welcome!  
If **Your Room Your Control** makes your setup cleaner, please **star the repo** so others can discover it.

## License

MIT — see [LICENSE](LICENSE).
