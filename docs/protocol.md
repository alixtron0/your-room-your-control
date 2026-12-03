# protocol notes

- device: usb vendor device 3633:0009, two bulk pipe pairs (0x01/0x81 commands, 0x02/0x82 sensor feed)
- command frame: `AA 2E <cmd> <payload zero padded to 39> 'H' 'I' 'D' 'C' <sum16 le of bytes 0..45>`
- reply: starts with 0x55, payload[0] is status, same checksum
- commands: 0x01 sensors, 0x02 options, 0x03 mode, 0x04 situation, 0x07 motion, 0x08 show slot,
- options payload: 1 1 0 <source> <brightness>, brightness is percent and 0 turns the screen off,
  the official app sends 1 1 0 1 70
  0x09 delete slot, 0x0A set time, 0x0F start download, 0x12 uuid, 0x20 direct draw, 0x21 peek,
  0x23 release, 0x24 lights
- draw version trick: a direct frame with size 0 — patched firmware answers REFUSED (0x12) with its
  version in the next byte, stock answers 0
- direct statuses: GO 0x10, LATER 0x11, REFUSED 0x12, NO_PAGE 0x13
- image upload: "DCLd" header (type, size, sum16, file id), jpeg in 64-byte packets, "dcldfinish"
- light packet (cmd 0x24, patched v16): 14 ws2812 colours, order left bottom 0 → left top 6 → right
  top 7 → right bottom 13, plus on flag and pace in 256ths, 64 bytes
- sensors: 3-byte fields (u16 integer + u8 fraction), cpu_temp at 0, cpu_load at 3, ram at 6,
  fan_rpm at 21, pump_rpm at 24
- never send 0x13 or 0x14: factory reset and delete all
