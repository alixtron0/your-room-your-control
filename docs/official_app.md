# the official app, as read from the install on this machine

`C:\DeepCool` is an Electron app. Nothing here is guessed: it is what the files contain.

## device layer

`resources\app.asar.unpacked\resources\L111\L111.node` is a Rust napi module built with
rusb 0.9.4 (libusb). Its exported calls are `refreshDevice`, `sendGeneralCommand`,
`sendImageData`, `closeDevice`. Its error set is `Io, InvalidParam, Access, NoDevice, NotFound,
Busy, Timeout, Overflow, Pipe, Interrupted, NoMem, NotSupported, BadDescriptor, Other`.

rusb on Windows reaches a WinUSB device through its device interface, so the same path our
`device.rs` uses. `Busy` is what the official app holds the device with, which is why
`conflict.rs` exists.

Call shapes, read by calling the module: `sendGeneralCommand(path, buffer)` takes a device path as a
string and the whole 48-byte frame as a Buffer. Given the path this machine's interface store reports,
the module answers `device not found` in a normal (non-elevated) terminal while the helper service is
running, so it cannot be used to reach the device here.

The path itself is not in question: `CM_Get_Device_Interface_List` for the mystique devnode returns

```
\\?\USB#VID_3633&PID_0009#00710060343832325031364C#{a5dcbf10-6530-11d2-901f-00c04fb951ed}
```

and `CreateFileW` on it succeeds. `WinUsb_Initialize` on that handle answers error 6 even with nothing
else holding the device, and the same happens for another winusb device on this machine, so the hand
built call is not the way in. libusb on the same device opens it and reads replies, which is how
`device.rs` works now.

Read from the device through libusb: uuid `198AEE2A5EAFC95A77B860CF845F7992`, and the impossible frame
trick answers status 0, not the refusal a patched firmware gives, so this unit is stock. A reply to a
command the stock firmware does not know comes back with the command byte as 0, so the reader checks
the frame shape and the checksum and takes payload[0] as the status.

`resources\service\x64\deep_service.exe` calls `SetupDiGetClassDevsW`, `SetupDiEnumDeviceInfo`,
`CM_Get_Device_IDW` and `CreateFileW`, and formats the id as `USB\VID_%04X&PID_%04X`. That is the
device interface symbolic link, reached by class rather than by libusb.

There is also a hidapi copy in the archive, so the app has a second path for devices that show up
as HID.

## sensor layer

The service links `HWiNFO64.dll`, cJSON and libczmq. It writes `port.json` in the user data folder
and serves ZeroMQ on it:

```json
{ "pubUrl": "tcp://127.0.0.1:49152", "repUrl": "tcp://127.0.0.1:49153" }
```

So the CPU temperature in the official app is not read from the device at all. It comes from
HWiNFO, published over ZeroMQ, and the device only displays what the app sends it. `sensors.rs`
needs a real source for the same reason.

The service is a running Windows service on this machine right now, and the ports answer, but it
speaks an older framing than ZMTP 3.0, so a plain subscriber does not read it. Left as an
experimental source, not the default.

## render layer

The app renders its own ui in Electron and accepts `jpg, jpeg, jfif, png` from a picture list with
a `pictureId` and a `rotate` value, which matches the slot based storage on stock firmware.

## firmware

`resources\app.asar.unpacked\resources\fw\MYSTIQUE_2.70.bin` (451096 bytes) is the official
firmware image the app can flash. There is no patched image in the install.

## tooling

`rea` (morluto/rea) runs here as a command line tool, but `rea doctor` reports a missing analysis
engine, so it cannot decompile `L111.node`, and its asar pass fails on an integrity mismatch because
the archive's files are unpacked. The archive was extracted with `@electron/asar` for plain text search
instead.
