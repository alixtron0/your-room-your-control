# design

## Intent

Drive the MYSTIQUE LCD and everything around it from one daemon, with content the official app
refuses: html templates, gifs, live session activity, sensor readouts. Runs at startup.

## Goals

- custom frames on the panel at a real frame rate when patched
- lights under host control when patched
- sensors over pluggable sources
- templates as plain html/css/js the user can edit
- open room devices (bluetooth) and the tv over the network

## Non-goals

- no firmware flashing from this app
- no os install on the Tizen tv
- no fighting the official app for the device

## Approach

Plain Rust, windows crate for WinUSB (no libusb dll), plain threads.

- transport in `device.rs`: frames, pipes, direct draw, light packet, upload header with frame fields
- `engine.rs`: the media stream engine — scenes (html, images, gifs) produce output, a `Sink` takes it,
  the loop repeats; `LcdSink` first (direct draw when patched, slot ring otherwise), tv and signalrgb
  take the same trait later; gifs stream as jpeg frame sequences the panel loops on stock firmware
- `render.rs`: headless Chrome over CDP at 480x640, jpeg per frame, byte budget from fps
- `sensors.rs`: nvidia-smi, sysinfo; cpu temp is a pluggable source (LHM web api when it runs); the
  engine feeds cmd 0x01 each tick so the firmware dashboard shows live values, not the last official feed
- `monitor.rs`: hardware probes as trait impls — sysinfo, nvidia-smi, lhm web api; one flat metric list,
  per-metric history, pinned widget layout saved to monitor.json; polled on demand with per-probe caches
  so an idle ui costs nothing and the gpu probe does not spawn a process every tick. sysinfo initializes
  com as multithreaded on the thread that first refreshes components, so only the engine thread polls and
  tauri keeps single threaded com on the main thread
- `lights.rs`: colour modes on top of cmd 0x24
- `ble.rs`: scan first, then one driver per family once a device shows up
- `tv.rs`: sddp/Tizen common api for power and display, DLNA for casting
- `conflict.rs`: refuse, or kill when `kill_conflict` is set
- `session.rs`: latest Claude Code session activity as a template input
- `ui.rs`: local console on 127.0.0.1:8321 — menu pages: device, detail, settings, monitoring;
  the monitoring page is a pin board, metrics from the palette can be pinned, dragged and renamed;
  the tauri window (`gui/dist`) is the same four pages over invoke commands

## Open calls

- bluetooth family until a device is discovered
- renderer: CDP websocket, `tungstenite` planned
