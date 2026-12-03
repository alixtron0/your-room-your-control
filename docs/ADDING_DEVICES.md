# Adding New Devices — Guide for Humans & AI Agents

**Your Room Your Control** (`YRYC`) is built around a clean separation:
- `src/` is the core Rust library.
- `gui/src-tauri/src/main.rs` is a thin async Tauri command layer (no business logic or JSON building).
- `gui/dist/index.html` is the UI.

There are **two ways** to add a new device.

---

## Option 1: Zero-Code JSON Plugin (Fastest — 30 Seconds)

Use this for any LAN/Wi-Fi device with an HTTP API (WLED, ESP32, Home Assistant webhook, Shelly, Tasmota, Philips Hue local bridge, etc.).

1. Create a `.json` file in `plugins/` (repo root) or `%APPDATA%\roomctl\plugins\`.
2. Use this schema:

```json
{
  "id": "desk-wled",
  "name": "Desk WLED Strip",
  "category": "Wi-Fi RGB",
  "description": "ESP32 WLED behind monitor",
  "actions": [
    {
      "id": "on",
      "label": "Turn On",
      "method": "POST",
      "url": "http://192.168.100.50/json/state",
      "body": "{\"on\":true,\"bri\":200}"
    },
    {
      "id": "green",
      "label": "Neon Green",
      "method": "POST",
      "url": "http://192.168.100.50/json/state",
      "body": "{\"on\":true,\"seg\":[{\"col\":[[0,255,4]]}]}"
    },
    {
      "id": "off",
      "label": "Off",
      "method": "POST",
      "url": "http://192.168.100.50/json/state",
      "body": "{\"on\":false}"
    }
  ]
}
```

3. Restart the app — your device card and action buttons appear automatically on the **Devices** page.

---

## Option 2: Native Rust Driver (USB, HID, BLE, Serial, TCP/UDP)

### Instructions for Humans & AI Coding Agents
Follow these exact 4 steps to keep the architecture clean:

1. **Create `src/<device>.rs`** and export `pub mod <device>;` in `src/lib.rs`:
   - Keep all protocol logic, discovery, state, and JSON serialization inside `src/<device>.rs`.
   - Persist user settings via `crate::prefs::update(...)` so choices survive restarts.
   - Add at least one unit test in `#[cfg(test)] mod tests`.
2. **Expose thin async Tauri commands in `gui/src-tauri/src/main.rs`**:
   - Each `#[tauri::command]` should be an `async fn` wrapping blocking I/O in `tauri::async_runtime::spawn_blocking` so the UI thread never lags.
   - Register the commands in `tauri::generate_handler![...]`.
   - Note: `gui/src-tauri/Cargo.toml` does **not** depend on `serde_json`; return JSON strings from `src/<device>.rs`.
3. **Add a Device Card + Studio view in `gui/dist/index.html`**:
   - Follow the Apple HIG / Unslop graphite neutral design in `gui/dist/app.css` (4px spacing grid, quiet hairlines, sentence-case labels, no decorative glows).
   - Never write a literal closing script tag inside JS strings — split as `'<' + '/script>'`.
4. **Verify**:
   - Run `cargo test`
   - Run `cargo build --manifest-path gui/src-tauri/Cargo.toml`
   - Verify zero JS runtime errors in the GUI.
