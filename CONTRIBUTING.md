# Contributing to Your Room Your Control (`YRYC`)

Thanks for wanting to make `YRYC` even better! We welcome:
- New native Rust hardware drivers (USB/HID/BLE/LAN)
- Zero-code JSON plugins in `plugins/`
- Smooth 25 FPS Chroma Studio effects in `src/pcrgb.rs`
- LCD & Samsung TV templates in `templates/` and `src/tv.rs`

## Quick Dev Setup
```powershell
git clone https://github.com/alixtron0/your-room-your-control.git
cd your-room-your-control
cargo test
cargo run --manifest-path gui/src-tauri/Cargo.toml
```

See [`docs/ADDING_DEVICES.md`](docs/ADDING_DEVICES.md) for the exact step-by-step architecture guide for both humans and AI coding assistants.
