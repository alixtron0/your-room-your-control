// usb transport for the mystique: 48-byte command frames, 64-byte upload packets

use std::error::Error;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use rusb::{Context, DeviceHandle, UsbContext};

pub const VID: u16 = 0x3633;
pub const PID: u16 = 0x0009;
pub const WIDTH: u32 = 480;
pub const HEIGHT: u32 = 640;

pub const CMD_SENSORS: u8 = 0x01;
pub const CMD_OPTIONS: u8 = 0x02;
pub const CMD_MODE: u8 = 0x03;
pub const CMD_SITUATION_MODE: u8 = 0x04;
pub const CMD_RECORDER_MODE: u8 = 0x05;
pub const CMD_REFRESH_RECORDER: u8 = 0x06;
pub const CMD_MOTION_MODE: u8 = 0x07;
pub const CMD_SHOW_SLOT: u8 = 0x08;
pub const CMD_DELETE_SLOT: u8 = 0x09;
pub const CMD_SET_TIME: u8 = 0x0A;
pub const CMD_STATE: u8 = 0x10;
pub const CMD_START_DOWNLOAD: u8 = 0x0F;
pub const CMD_GET_UUID: u8 = 0x12;
pub const CMD_FACTORY_RESET: u8 = 0x13;
pub const CMD_DELETE_ALL: u8 = 0x14;
pub const CMD_DIRECT: u8 = 0x20;
pub const CMD_PEEK: u8 = 0x21;
pub const CMD_RELEASE: u8 = 0x23;
pub const CMD_LIGHT: u8 = 0x24;

pub const DIRECT_GO: u8 = 0x10;
pub const DIRECT_LATER: u8 = 0x11;
pub const DIRECT_REFUSED: u8 = 0x12;
pub const DIRECT_NO_PAGE: u8 = 0x13;

pub const MODE_SITUATIONAL: u8 = 1;
pub const MODE_MOTION: u8 = 2;
pub const MODE_RECORDER: u8 = 3;
pub const LIGHTS: usize = 14;
pub const MAX_STILLS: usize = 9;

pub const OUT1: u8 = 0x01;
pub const IN1: u8 = 0x81;
pub const OUT2: u8 = 0x02;
pub const IN2: u8 = 0x82;

pub const TYPE_JPG: u8 = 0;
pub const TYPE_GIF: u8 = 1;

// file type in the upload header: 0 is a firmware update and never sent here
pub const FILE_JPG: u8 = 1;
pub const FILE_GIF: u8 = 2;

const TIMEOUT: Duration = Duration::from_secs(2);
static BUS: Mutex<()> = Mutex::new(());

#[derive(Debug)]
pub enum DeviceError {
    NotFound,
    Busy(String),
    Io(String),
    BadReply(String),
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            DeviceError::NotFound => write!(f, "mystique (3633:0009) not on the bus"),
            DeviceError::Busy(s) => write!(f, "device is held, is the deepcool app running? ({s})"),
            DeviceError::Io(s) => write!(f, "usb: {s}"),
            DeviceError::BadReply(s) => write!(f, "bad reply: {s}"),
        }
    }
}

impl Error for DeviceError {}

fn sum16(data: &[u8]) -> u16 {
    data.iter().fold(0u32, |a, b| a + *b as u32) as u16
}

pub fn frame(cmd: u8, payload: &[u8]) -> Vec<u8> {
    if payload.len() > 39 {
        panic!("payload over 39 bytes");
    }
    let mut b = vec![0u8; 48];
    b[0] = 0xAA;
    b[1] = 0x2E;
    b[2] = cmd;
    b[3..3 + payload.len()].copy_from_slice(payload);
    b[42..46].copy_from_slice(b"HIDC");
    let c = sum16(&b[..46]);
    b[46..48].copy_from_slice(&c.to_le_bytes());
    b
}

fn in_ep(out: u8) -> u8 {
    out | 0x80
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

pub fn file_id(name: &str) -> String {
    let mut id: String = name.chars().take(32).collect();
    while id.len() < 32 {
        id.push('0');
    }
    id
}

fn upload_header(
    id: &str,
    data: &[u8],
    ftype: u8,
    frames: u16,
    duration_ms: u16,
    index: u16,
) -> Vec<u8> {
    let mut h = vec![0u8; 64];
    h[0..4].copy_from_slice(b"DCLd");
    h[4] = ftype;
    h[5..9].copy_from_slice(&(data.len() as u32).to_le_bytes());
    h[9..13].copy_from_slice(&(sum16(data) as u32).to_le_bytes());
    h[13..15].copy_from_slice(&frames.to_le_bytes());
    h[15..17].copy_from_slice(&duration_ms.to_le_bytes());
    h[17..19].copy_from_slice(&index.to_le_bytes());
    for (i, c) in id.bytes().enumerate() {
        h[20 + i] = c;
    }
    let c = sum16(&h[..62]);
    h[62..64].copy_from_slice(&c.to_le_bytes());
    h
}

// header plus payload in one buffer. as separate bulk writes, libusb pads every
// full 64-byte transfer with a zero-length packet, which desyncs the firmware
// byte framing; the genuine client always sends them as one combined transfer
pub fn upload_packet(id: &str, data: &[u8], ftype: u8, frames: u16, duration_ms: u16, index: u16) -> Vec<u8> {
    let mut p = upload_header(id, data, ftype, frames, duration_ms, index);
    p.extend_from_slice(data);
    p
}

pub fn finish_marker() -> Vec<u8> {
    let mut m = b"dcldfinish".to_vec();
    m.resize(64, 0);
    m
}

fn is_jpeg(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8
}

// one handle at a time on the bus, so the engine loop and the ui never fight over the device
pub fn with<R>(f: impl FnOnce(&Mystique) -> R) -> Result<R, DeviceError> {
    let _g = BUS.lock().map_err(|e| DeviceError::Io(e.to_string()))?;
    let mut dev = Mystique::open()?;
    let r = f(&dev);
    dev.close();
    Ok(r)
}

pub struct Mystique {
    handle: DeviceHandle<Context>,
}

impl Mystique {
    pub fn open() -> Result<Mystique, DeviceError> {
        let ctx = Context::new().map_err(|e| DeviceError::Io(e.to_string()))?;
        let list = ctx.devices().map_err(|e| DeviceError::Io(e.to_string()))?;
        let dev = match list.iter().find(|d| is_mystique(d)) {
            Some(d) => d,
            None => return Err(DeviceError::NotFound),
        };
        let handle = dev.open().map_err(|e| DeviceError::Io(e.to_string()))?;
        // the winusb driver already owns the interface, so a claim can fail while the official app runs
        handle
            .claim_interface(0)
            .map_err(|e| DeviceError::Busy(e.to_string()))?;
        Ok(Mystique { handle })
    }

    fn write(&self, ep: u8, bytes: &[u8]) -> Result<(), DeviceError> {
        let n = self
            .handle
            .write_bulk(ep, bytes, TIMEOUT)
            .map_err(|e| DeviceError::Io(e.to_string()))?;
        if n != bytes.len() {
            return Err(DeviceError::Io(format!("short write {n}/{}", bytes.len())));
        }
        Ok(())
    }

    fn read(&self, ep: u8) -> Result<Vec<u8>, DeviceError> {
        let mut buf = vec![0u8; 64];
        let n = self
            .handle
            .read_bulk(ep, &mut buf, TIMEOUT)
            .map_err(|e| DeviceError::Io(e.to_string()))?;
        buf.truncate(n);
        Ok(buf)
    }

    // the mystique answers with 0x55 and the status in payload[0]; for commands it does not know
    // the command byte comes back as 0, so only the frame shape is checked here
    fn reply(&self, ep: u8) -> Result<Vec<u8>, DeviceError> {
        let r = self.read(in_ep(ep))?;
        if r.len() != 48 || r[0] != 0x55 {
            return Err(DeviceError::BadReply(hex(&r)));
        }
        if sum16(&r[..46]) != u16::from_le_bytes([r[46], r[47]]) {
            return Err(DeviceError::BadReply(format!(
                "checksum on {}",
                hex(&r[..3])
            )));
        }
        Ok(r[3..42].to_vec())
    }

    pub fn send(&self, cmd: u8, payload: &[u8]) -> Result<Vec<u8>, DeviceError> {
        self.send_ep(OUT1, cmd, payload)
    }

    pub fn send_ep(&self, ep: u8, cmd: u8, payload: &[u8]) -> Result<Vec<u8>, DeviceError> {
        self.write(ep, &frame(cmd, payload))?;
        self.reply(ep)
    }

    // ask for an impossible frame: a patched firmware refuses and reports its version,
    // the stock one answers ok like it does to anything unknown
    pub fn draw_version(&self) -> Result<u8, DeviceError> {
        let payload = self.send(CMD_DIRECT, &0u32.to_le_bytes())?;
        if payload[0] == DIRECT_REFUSED {
            Ok(payload[1].max(1))
        } else {
            Ok(0)
        }
    }

    pub fn ask_direct(&self, size: u32, sum: u16, box_: [u16; 4]) -> Result<Vec<u8>, DeviceError> {
        let mut payload = size.to_le_bytes().to_vec();
        payload.extend_from_slice(&sum.to_le_bytes());
        for v in box_ {
            payload.extend_from_slice(&v.to_le_bytes());
        }
        self.send(CMD_DIRECT, &payload)
    }

    pub fn state(&self) -> Result<Vec<u8>, DeviceError> {
        self.send(CMD_STATE, b"")
    }

    pub fn uuid(&self) -> Result<String, DeviceError> {
        let r = self.send(CMD_GET_UUID, b"")?;
        Ok(String::from_utf8_lossy(&r[1..33]).replace('\0', ""))
    }

    pub fn set_mode(&self, mode: u8) -> Result<(), DeviceError> {
        self.send(CMD_MODE, &[mode])?;
        Ok(())
    }

    pub fn set_options(&self, brightness: u8, source: u8) -> Result<(), DeviceError> {
        self.send(CMD_OPTIONS, &[1, 1, 0, source, brightness])?;
        Ok(())
    }

    pub fn show_slot(&self, index: u8, ftype: u8) -> Result<(), DeviceError> {
        self.send(CMD_SHOW_SLOT, &[ftype, index])?;
        Ok(())
    }

    pub fn delete_slot(&self, index: u8, ftype: u8) -> Result<(), DeviceError> {
        self.send(CMD_DELETE_SLOT, &[ftype, index])?;
        Ok(())
    }

    pub fn delete_all(&self) -> Result<(), DeviceError> {
        self.send(CMD_DELETE_ALL, b"")?;
        std::thread::sleep(Duration::from_millis(400));
        Ok(())
    }

    // reboots the cooler mcu and clears its flash/heap when stuck on "no image"
    pub fn factory_reset(&self) -> Result<(), DeviceError> {
        let _ = self.write(OUT1, &frame(CMD_FACTORY_RESET, b""));
        let _ = self.reply(OUT1);
        Ok(())
    }

    pub fn set_slideshow(&self, enabled: bool) -> Result<(), DeviceError> {
        self.send(CMD_MOTION_MODE, &[0, if enabled { 2 } else { 0 }])?;
        Ok(())
    }

    // main: 0=freq, 1=time, 2=pump, 3=fan, 4=fan+pump, 5=temp; strip: 0=volt, 1=system, 2=core
    pub fn set_dashboard(&self, main: u8, style: u8, strip: u8) -> Result<(), DeviceError> {
        self.send(CMD_SITUATION_MODE, &[main, style, 0, strip])?;
        Ok(())
    }

    pub fn set_recorder(&self, freq_only: bool) -> Result<(), DeviceError> {
        self.send(CMD_RECORDER_MODE, &[if freq_only { 1 } else { 0 }])?;
        Ok(())
    }

    pub fn set_time_local(&self, year: u16, month: u8, day: u8, hour: u8, min: u8, sec: u8) -> Result<(), DeviceError> {
        let mut p = [0u8; 7];
        p[0..2].copy_from_slice(&year.to_le_bytes());
        p[2] = month;
        p[3] = day;
        p[4] = hour;
        p[5] = min;
        p[6] = sec;
        self.send_ep(OUT2, CMD_SET_TIME, &p)?;
        Ok(())
    }

    // store one 480x640 jpeg in flash under a 32 char id, then show it
    // erase runs before every upload: without it the firmware keeps the stale
    // flash index and later uploads silently no-op, which is how the panel was
    // stuck on white text-only screens after hours of streaming
    pub fn upload(&self, jpeg: &[u8], id: &str, slot: u8) -> Result<(), DeviceError> {
        if !is_jpeg(jpeg) {
            return Err(DeviceError::BadReply("not a jpeg".into()));
        }
        if slot as usize >= MAX_STILLS {
            return Err(DeviceError::BadReply(format!("slot {slot} is over {MAX_STILLS}")));
        }
        self.delete_all()?;
        self.send(CMD_START_DOWNLOAD, b"")?;
        self.write(OUT1, &upload_packet(id, jpeg, FILE_JPG, 0, 0, 0))?;
        self.finish()?;
        std::thread::sleep(Duration::from_secs(1));
        self.activate(slot, TYPE_JPG)
    }

    // an animation is a sequence of jpegs with frame fields in each header; the panel loops it
    pub fn upload_animation(
        &self,
        frames: &[Vec<u8>],
        id: &str,
        slot: u8,
        total_ms: u16,
    ) -> Result<(), DeviceError> {
        if frames.is_empty() || total_ms == 0 {
            return Err(DeviceError::BadReply("empty animation".into()));
        }
        if slot as usize >= MAX_STILLS {
            return Err(DeviceError::BadReply(format!("slot {slot} is over {MAX_STILLS}")));
        }
        for jpeg in frames {
            if !is_jpeg(jpeg) {
                return Err(DeviceError::BadReply("frame is not a jpeg".into()));
            }
        }
        let packets: Vec<Vec<u8>> = frames
            .iter()
            .enumerate()
            .map(|(i, jpeg)| upload_packet(id, jpeg, FILE_GIF, frames.len() as u16, total_ms, i as u16))
            .collect();
        self.delete_all()?;
        self.send(CMD_START_DOWNLOAD, b"")?;
        for p in &packets {
            self.write(OUT1, p)?;
        }
        self.finish()?;
        let wait_ms = if frames.len() > 2 { 1800 } else { 1000 };
        std::thread::sleep(Duration::from_millis(wait_ms));
        self.activate(slot, TYPE_GIF)
    }

    fn finish(&self) -> Result<(), DeviceError> {
        self.write(OUT1, &finish_marker())
    }

    // bounce mode so stock firmware reloads the slot even when already selected
    fn activate(&self, slot: u8, ftype: u8) -> Result<(), DeviceError> {
        let _ = self.set_mode(MODE_SITUATIONAL);
        std::thread::sleep(Duration::from_millis(150));
        self.set_mode(MODE_MOTION)?;
        let _ = self.set_slideshow(false);
        self.show_slot(slot, ftype)
    }

    pub fn send_direct_frame(&self, jpeg: &[u8], box_: [u16; 4]) -> Result<u8, DeviceError> {
        let r = self.ask_direct(jpeg.len() as u32, sum16(jpeg), box_)?;
        if r[0] != DIRECT_GO {
            return Ok(r[0]);
        }
        let mut offset = 0;
        while offset < jpeg.len() {
            let end = (offset + 64).min(jpeg.len());
            self.write(OUT1, &jpeg[offset..end])?;
            offset = end;
        }
        Ok(DIRECT_GO)
    }

    pub fn light_packet(colours: &[(u8, u8, u8)], pace: u8, on: bool) -> Vec<u8> {
        let mut flat = Vec::with_capacity(LIGHTS * 3);
        for c in colours {
            flat.push(c.0);
            flat.push(c.1);
            flat.push(c.2);
        }
        let mut packet = frame(CMD_LIGHT, &flat[..39]);
        packet.extend_from_slice(&flat[39..]);
        packet.push(on as u8);
        packet.push(pace);
        packet.extend(std::iter::repeat(0).take(11));
        packet
    }

    // the light packet is 64 bytes and the stock firmware answers it like an unknown command,
    // so a patched firmware is needed for this to do anything
    pub fn send_lights(&self, colours: &[(u8, u8, u8)], pace: u8, on: bool) -> Result<(), DeviceError> {
        self.send_raw(&Mystique::light_packet(colours, pace, on))
    }

    fn send_raw(&self, packet: &[u8]) -> Result<(), DeviceError> {
        self.write(OUT1, packet)?;
        self.reply(OUT1)?;
        Ok(())
    }

    pub fn close(&mut self) {
        let _ = self.handle.release_interface(0);
    }
}

fn is_mystique(dev: &rusb::Device<Context>) -> bool {
    match dev.device_descriptor() {
        Ok(d) => d.vendor_id() == VID && d.product_id() == PID,
        Err(_) => false,
    }
}
