# PulsarFab regain

![PulsarFab regain — Regain control of your equipment.](assets/regain-wordmark.svg)

[![Build and test](https://github.com/pulsarfab/regain/actions/workflows/build.yml/badge.svg)](https://github.com/pulsarfab/regain/actions/workflows/build.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

**Recover failed camera downloads. Control your equipment without vendor SDKs. Run your rig through one Alpaca server.**

PulsarFab regain brings Rust device drivers to **NINA**, **native Windows ASCOM**,
and **Alpaca**. Supported ZWO direct camera drivers can reread an image after a
failed USB download, saving the exposure. QHY600M adds SDK-free capture, cooling,
video and filter-wheel control; its recovery uses replacement exposures. SDK
backends isolate the vendor libraries in separate processes.

[Documentation](https://pulsarfab.com/docs/regain/) ·
[Downloads](https://github.com/pulsarfab/regain/releases/latest) ·
[Install & upgrade](https://pulsarfab.com/docs/regain/install.html) ·
[Supported hardware](#supported-hardware)

**0.6 includes the Regain Hub preview.** The hub features below are implemented
and remain under acceptance testing. The 0.5 packages contain standalone
integrations only. See the
[setup guide](docs/hub-setup.md) and [remaining gates](docs/hub-plan.md).

## What do you want to do?

### Recover an ASCOM mount that stops tracking

The NINA mount provider wraps your installed ASCOM driver and
adds an opt-in recovery action and trigger. It can detect tracking loss while
the driver remains connected, then home, return to the active target, restore
tracking and settle guiding. Failed recovery stops the sequence and requires
inspection before another attempt. A durable recovery journal prevents an older
sequence or a NINA restart from replaying an uncertain move. Available from
v0.6.1.6; physical AM7 and live-guiding acceptance remain outstanding.
Version 0.6.1.7 adds sensor AutoHome through Green Swamp Server's existing server
API, with configurable search limits and no coordinate-home fallback. Recovery
failures abort motion, disable tracking and stop the sequence; Regain never parks
as a failure response. The failure latch survives wrapper recreation and blocks
further movement until inspection is cleared. GSS 1.2.2.7's unreadable completion
status prevents automatic target return; see the setup guide for its limits.
[Mount recovery setup and limits](docs/ascom-mount-recovery.md).

### Save an exposure after a failed download

Choose **Direct USB (experimental)** with an ASI2600MM Pro/Duo main sensor,
ASI6200MM Pro, ASI676MC, ASI662MC, or ASI585MM Pro. Regain talks to the camera
without the ZWO SDK and can reread the image still in camera memory. A download
retry does not repeat the exposure—even a
long one. The transport bounds stalled reads, drains cancelled transfers safely,
and rejects incomplete images. ASI585MM Pro and ASI662MC have each recovered an
interrupted download after a 600-second exposure without another exposure.

Use **PulsarFab regain Retryable Camera** in NINA, a native ASCOM camera entry,
or an Alpaca camera slot. All three use the same recovery engine.
[Choose a camera mode](https://pulsarfab.com/docs/regain/cameras.html#backend).

**Direct USB read size** optionally limits each host request, from 1 KiB to the
default 1 MiB. Smaller requests add overhead; this is separate from the SDK's
USB Traffic percentage and does not change USB speed.
[USB read sizing and measurements](docs/transfer-recovery.md#limit-the-size-of-direct-usb-reads).

NINA FITS files record the camera model in `INSTRUME`; connection labels and
slot names stay separate. [Camera metadata and verification](docs/nina-camera-fits.md).

An explicit camera disconnect disables the cooler and any supported dew heater.
A clean exposure abort preserves cooling and the camera worker.

### Keep using your camera in SDK mode

The default **ZWO SDK** mode supports cameras covered by the bundled SDK. Regain
can retry a download while the SDK still reports an image ready, reconnect and
restore camera and cooler settings, or restart a stuck SDK worker. Taking a
replacement exposure is a separate, configurable option.

<a id="how-retries-work"></a>

By default, regain allows **two download retries** and **three replacement
exposures for captures up to 30 seconds**. Download retries on direct cameras
with reread support also apply to longer exposures. Recovery requires the image
to remain available; it cannot restore a frame lost when camera power is removed.
[Configure recovery](https://pulsarfab.com/docs/regain/cameras.html#recovery).

In NINA and ASCOM, **Driver Info** shows recovery state, retry count and the last
failure. NINA uses a compact summary; full errors and counts by retry type remain
in diagnostics. A new capture resets the counts; the last failure stays visible
until disconnect, even after recovery. During reconnection, NINA keeps the last
temperature and cooler-power readings and labels them **telemetry held**, so
the cooling chart keeps its axes. Regain records failures and recovery in NINA's
logs under `%LOCALAPPDATA%\NINA\Logs`; search for `PulsarFab regain`.

### Use a QHY600M and filter wheel

From **0.6.2**, choose QHY **Direct USB** or **SDK** in the NINA camera setup,
an ASCOM camera slot, or the Alpaca server. Both capture full-resolution
9600 × 6422 RAW16 stills in photographic mode 0, with bin 1, software ROI,
gain, offset, USB traffic and cooling. Direct USB is validated for the QHY600M
U3G20 revision and firmware dated 2024-10-18 on Windows. SDK mode uses your
installed QHY SDK; Regain does not bundle it.

QHY downloads consume the image. A failed download needs an explicitly enabled
replacement exposure; it cannot reread the previous frame. Direct USB still uses
the installed QHY USB driver, but loads no vendor SDK.
[QHY600 setup, recovery and limits](docs/qhy600.md).

The **QHYCFW3 XL nine-position wheel** works through either its camera 4-pin cable
or standalone USB serial, in NINA, native ASCOM and Alpaca. The 4-pin wheel shares
the selected camera connection in Direct USB and SDK modes. Standalone USB needs
neither a camera connection nor an SDK and requires the wheel's USB control mode.
Regain verifies filter position, supports names and offsets, and does not replay
uncertain moves. [Wheel setup and connection sharing](docs/qhycfw3.md).

### Run the whole rig from a small headless computer

One **regain Alpaca server** exposes supported cameras, rotators, filter wheels,
focusers, and a flat panel over your LAN. Configure devices in a browser and
connect from Alpaca clients. The Rust server runs without .NET or a desktop UI
on Windows, Linux, and macOS, with ARM64 builds for small hosts.
Add camera, focuser, and rotator slots as needed; device numbers stay stable
when a selected device changes. Multiple focusers or rotators can use different
supported vendors on the same server.
[Set up a headless rig](https://pulsarfab.com/docs/regain/alpaca.html#headless).

### Connect more than two ASCOM cameras

Assign your main camera, guider, and second imaging train to separate
**Retryable Camera 1–4** entries. Each keeps its own camera serial, mode, and
recovery settings. Both 32-bit and 64-bit ASCOM clients are supported.
[Configure camera slots](https://pulsarfab.com/docs/regain/ascom.html#multiple-cameras).

### Match calibration data to a physical camera

To distinguish calibration data from cameras of the same model, enable **Save camera
serial number in image metadata** in Regain's NINA camera setup. It defaults off.
FITS and XISF images then include `CAMSER` with the connected camera's hardware
serial, while the model remains in `INSTRUME`. Reconnect after changing the option.
See [camera identity metadata](docs/nina-camera-fits.md).

### Use a lightweight local ASCOM driver

The native ASCOM adapter handles the connection to your application; Rust
workers handle device control and camera recovery. Matching setup dialogs cover
cameras and accessories. An Alpaca server is optional.
[Install native ASCOM](https://pulsarfab.com/docs/regain/ascom.html).

### Recover a camera that needs a USB reset

Enable **Automatic USB reset** in NINA or native ASCOM camera recovery settings. NINA,
ASCOM, and Alpaca can escalate to a device-scoped reset on Windows or Linux,
then reconnect the same camera and restore its settings. This is opt-in and
preserves the replacement-exposure limits: resetting loses the retained image.
On Windows, turn the option on while disconnected and approve its elevated
helper before imaging. The helper survives camera, supervisor and application
restarts for the Windows session; NINA stays unelevated and recovery never
prompts for UAC. Cycling camera USB can also disconnect
peripherals on its internal hub. Linux offers an explicit port-cycle option.
Neither switches a camera's external power supply. [USB recovery setup](docs/usb-recovery.md).

### Build a live preview or camera application

The [continuous acquisition API](docs/continuous-acquisition.md) drains the
camera independently of a slow consumer and delivers only the latest frame.
SDK video and Direct USB video on ASI585MM Pro, ASI662MC, and ASI676MC support
live exposure/gain edits, settings generations, and marked transition frames.
Other direct cameras use repeated still captures. Native direct video is
limited to 30-second exposures and cannot reread an earlier video frame.

**QHY600 Direct USB video** supports full-frame native RAW8 and RAW16 in
photographic, high-gain, extended-full-well and their 2CMS variants
(read modes **0, 1, 2, 3, 8, 9**). It uses the same continuous acquisition API,
with bounded latest-frame buffering and fractional delivery FPS limits. Changing
exposure, gain, bit depth or read mode restarts and settles the stream; faults
require an explicit stop/restart. QHY video is Windows-only and limited to
30-second exposures. [Video API, modes and measured throughput](docs/qhy600-video.md).

Color-camera clients can also use [shared software white balance and AWB](docs/white-balance.md)
across SDK and Direct USB, with raw output preserved by default. These are
Rust/worker APIs; NINA, ASCOM, and Alpaca use still capture and do not expose
new video or AWB controls.

## Integration points

### Combine equipment with Regain Hub (0.6 preview)

Choose the sources once, then publish the outputs you need through native NINA,
Windows ASCOM, Alpaca, or several of those frontends together:

- **Build one switch panel:** combine writable switches and read-only gauges
  from several drivers, with explicit channel mappings and units.
- **Combine safety monitors:** require fresh safe observations from selected
  monitors, with confirmations and a recovery hold before returning safe.
  Missing or expired evidence returns unsafe.
- **Combine weather instruments:** choose sources and fallbacks per metric;
  unavailable readings stay unavailable rather than becoming zero.
- **Bring an installed ASCOM driver to Alpaca:** run the hub on Windows and
  import it through an isolated 32-bit or 64-bit helper.
- **Share a device across applications:** several virtual outputs can use one
  source connection. Camera captures and motion commands have explicit ownership;
  coordinated multi-camera captures and focuser moves use configured groups.

| Hub input | Hub outputs | Frontends |
| --- | --- | --- |
| Supported native Regain devices, Alpaca devices, Windows ASCOM drivers, another hub output, or explicit simulation | Camera, Focuser, Rotator, FilterWheel, CoverCalibrator, Switch, SafetyMonitor and ObservingConditions | Native NINA providers, native Windows ASCOM entries and Alpaca |

Each source must implement its selected device class. Native hardware support
is listed below; arbitrary mounts and domes are outside this hub's scope.
Republishing a camera does not add SDK-free rereads to an upstream SDK or proxy.
Only native Regain camera sources use Regain's camera recovery engine.

Native NINA and ASCOM attach to the same local host over private IPC; HTTP is
optional. They share one configuration, parameter descriptions and validation
with the web editor. Discovery and configuration edits do not acquire equipment
leases. Saved UUIDs and device numbers preserve output identity across renaming
and reordering.

Create an empty configuration with a development build:

```text
regain-alpaca --hub-init --hub-config ABSOLUTE_NEW_FILE_PATH
```

In NINA, open a hub **configure** choice, select that file and choose **Load hub
outputs**, then **Edit shared configuration**. For browser setup, run
`regain-alpaca --hub-config ABSOLUTE_FILE_PATH --port 11111` and open
`http://127.0.0.1:11111/setup/hub`. Sources connect only when explicitly leased.
For a hardware-free walkthrough and source-specific setup, see
[Hub setup](docs/hub-setup.md).

![Shared hub editor with explicit simulated equipment](docs/images/hub-setup-simulation.jpg)

This browser capture uses simulated equipment. Installed-client, physical-device
and external conformance acceptance remain tracked in the hub plan.

### Standalone integrations (0.5 and 0.6)

| Integration | Where it runs | Equipment |
| --- | --- | --- |
| **Native NINA plugin** | Windows x64, NINA ≥3.2.0.9001 | ZWO/QHY cameras, QHYCFW3 (4-pin or USB), CAA, EFW, EAF, FocusCube3, Falcon V2, ETA M54 |
| **Native ASCOM drivers** | Windows x64; 32/64-bit clients | Four ZWO/QHY camera entries, paired QHY wheels and standalone USB wheel, CAA, EFW, EAF, FocusCube3, Falcon V2, OFP2 and ETA M54 |
| **Universal Alpaca server** | Windows, Linux, macOS | Camera slots and all supported accessories, including OFP2 |
| **[Rust crates](https://crates.io/search?q=regain-) and worker CLIs** | Windows, Linux, macOS | Embed USB, HID, and serial device control in another application |

OFP2 connects through native ASCOM or Alpaca; NINA can use either connection.
QHY camera and wheel integrations are new in 0.6.2. QHY camera backends require
Windows; the standalone USB wheel also works through the cross-platform serial worker.
ETA physical
identity/position reads are verified; movement validation remains pending. [ETA guide](docs/eta.md).
OFP2, FocusCube3, Falcon V2 and ETA share their device connection among
ASCOM clients; other frontends need exclusive access to the device. See [connection options](https://pulsarfab.com/docs/regain/#choose).

## Supported hardware

<a id="supported-cameras"></a>

### Camera modes

**Direct USB** uses regain's Rust drivers without the vendor SDK. **Vendor SDK** is the
default mode and supports a broader range of ZWO cameras. Both work in NINA, native
ASCOM, and Alpaca.

| Camera | SDK-free capture | Reread the same image after a failed download | SDK mode |
| --- | --- | --- | --- |
| **ZWO ASI2600MM Pro / Duo main sensor** | Yes, experimental | Yes, in Direct USB mode | Yes |
| **ZWO ASI6200MM Pro** | Yes, experimental | Yes, in Direct USB mode | Yes |
| **ZWO ASI676MC** | Yes, experimental | Yes, in Direct USB mode | Yes |
| **[ZWO ASI662MC](docs/asi662mc.md)** | Yes, experimental; RAW16 bin 1 | Yes; short captures use a ~100 ms frame interval | Yes |
| **[ZWO ASI585MM Pro](docs/asi585mm-pro.md)** | Yes, experimental; RAW16 bins 1–4 and cooling | Yes; short captures use a ~100 ms frame interval | Yes |
| **ZWO ASI220MM Mini / Duo guide sensor** | Yes, experimental | No direct reread support | Yes |
| **[QHY600M](docs/qhy600.md)** | Windows, experimental; U3G20 revision, mode 0 RAW16 stills and cooling; RAW8/RAW16 worker video in modes 0/1/2/3/8/9 | No; failed reads require an explicit replacement exposure | Yes, with the installed QHY SDK; mode 0 stills |
| **Other ZWO ASI cameras** | No | Depends on the SDK keeping the image available | If supported by the bundled SDK |

SDK download retries depend on the SDK's ready-frame state; they do not use
regain's direct memory reread. NINA, ASCOM and Alpaca still captures use RAW16, with
model-specific exposure and binning limits. Cooler, heater, fan, and LED controls
appear only when supported; ASI585MM Pro exposes cooling but no controllable heater.
ASI585MC variants are not covered by the ASI585MM Pro direct driver.
See the [camera support table](https://pulsarfab.com/docs/regain/hardware.html#cameras).

Direct cameras accept USB 2 high-speed and USB 3 connections where supported
by their hardware. USB 2 validation varies by model; ASI585MM Pro has been
tested on Windows USB 3 only. See [USB 2 support and validation](docs/usb2-cameras.md).

### Accessories

<a id="caa-rotator"></a>
<a id="efw-filter-wheel-and-eaf-focuser"></a>
<a id="pegasus-astro-focuscube3"></a>
<a id="ofp2-flat-panel"></a>

| Hardware | Connection | Controls |
| --- | --- | --- |
| **ZWO CAA** | USB HID | Rotation, sync, reverse, limits |
| **[QHYCFW3 XL, 9 positions](docs/qhycfw3.md)** | QHY600M 4-pin bridge (Direct USB or SDK); standalone USB serial | Filter selection, position verification, names and offsets |
| **ZWO EFW** | USB HID | Filter selection, names, offsets, direction, calibration |
| **ZWO EAF** | USB HID | Focus, halt, reverse, backlash, travel limit, temperature |
| **Pegasus Astro FocusCube3** | USB serial | Focus, halt, temperature, reverse, backlash, speed |
| **[Pegasus Astro Falcon V2](docs/falcon-v2.md)** | USB serial | Rotation, sync, reverse, origin reset and explicit multi-turn; hardware tested on Windows through NINA, ASCOM and Alpaca |
| **Deep Sky Dad OFP2** | USB serial | Cover open/close/halt and panel brightness |
| **Wanderer Astro ETA M54** | USB serial | Back focus preserving tilt, three point targets; no hardware halt. Physical movement validation pending. |
| **[Mounts (preview)](docs/mounts.md)**: ZWO AM3/AM5/AM5N, iOptron CEM/GEM/HEM, Sky-Watcher EQ family, 10Micron GM | USB serial; 10Micron TCP | Slew, sync, abort, tracking, pulse guiding, guide rate, park, home and site. Each mount reports whether its position is known, assumed or unknown after a crash or power cut, and refuses to move while it is unknown; iOptron home-sensor search. Served as Alpaca telescopes by `regain-alpaca`, so NINA, ASCOM Platform 7 clients and Alpaca clients can use them. Tested against protocol simulators; physical acceptance pending. |

See [hardware support](https://pulsarfab.com/docs/regain/hardware.html) for supported
accessory variants and setup requirements. SDK-free cameras still need the OS
USB driver. Linux/macOS physical-device validation is incomplete; platform builds
alone do not establish hardware compatibility.

## Get started

Windows builds in 0.6 and the 0.5 maintenance train link the Visual
C++ runtime statically. Downloads from 0.5.11.0 and earlier
still need the Visual C++ runtime. NINA, ASCOM and camera-driver
requirements below still apply. See [Windows runtime details](docs/windows-runtime.md).

### Install in NINA

Add `https://nina-plugins.pulsarfab.com/` as a plugin source, install
**PulsarFab regain**, and restart NINA. Select your device, open its setup gear,
and save the physical camera or accessory serial before connecting.
Camera SDK mode is the default. To use retained-frame recovery, select
**Direct USB (experimental)** for a supported model; SDK fallback is a separate
option. Close other applications that own the device before connecting.
[NINA walkthrough](https://pulsarfab.com/docs/regain/nina.html).

### Windows ASCOM setup

Download `Regain-ASCOM-<version>-win-x64-setup.exe` from
[Releases](https://github.com/pulsarfab/regain/releases/latest). Requires Windows
10 or later x64, .NET Framework 4.8, and ASCOM Platform; cameras also need the ZWO
Windows camera driver. Close device-control apps, run setup as administrator,
and choose a regain device in the ASCOM Chooser.
[Installation and portable registration](https://pulsarfab.com/docs/regain/ascom.html) ·
[Build the installer](#build-from-source).

### Alpaca setup

Extract the complete Windows ASCOM ZIP and run:

```powershell
.\regain-alpaca.exe --port 11111
```

Open `http://127.0.0.1:11111/setup`, select devices, and save. On Linux/macOS use
the matching `regain-rust-*` CI artifact, a source build, or
`cargo install regain-alpaca regain-device`, then run
`regain-alpaca --port 11111`. Keep the server, workers, and any required SDK
library together. For LAN access, add `--listen <host-LAN-IPv4>` and allow the
HTTP port plus UDP 32227 for discovery.
Cargo installation does not bundle the ZWO SDK: direct cameras and accessories
can run without it, while SDK camera mode needs the matching vendor library.
[Full Alpaca setup](https://pulsarfab.com/docs/regain/alpaca.html).

<a id="settings-and-logs"></a>

For profile locations, port ownership, and logs, see
[settings & troubleshooting](https://pulsarfab.com/docs/regain/troubleshooting.html).
Manual upgrades from ZWOgain should remove the old NINA plugin folder before
extracting the new package; keep saved equipment profiles.

## Screenshots

| Retryable camera settings | Native accessory setup |
| --- | --- |
| [![Alpaca camera recovery settings](docs/images/alpaca-recovery.png)](docs/images/alpaca-recovery.png) | [![Native EFW calibration controls](docs/images/native-efw-calibration.png)](docs/images/native-efw-calibration.png) |
| Actual Alpaca UI using simulation. | Actual WPF controls rendered with a simulated wheel. |
| **Native FocusCube3 setup** | **Alpaca FocusCube3 setup** |
| [![Physical FocusCube3 native settings](docs/images/native-fc3.png)](docs/images/native-fc3.png) | [![Physical FocusCube3 Alpaca setup](docs/images/alpaca-fc3.png)](docs/images/alpaca-fc3.png) |
| Physical FocusCube3, firmware 1.8.2. | Physical FocusCube3, firmware 1.8.2. |

[![ETA M54 back-focus controls](docs/images/native-eta.png)](docs/eta.md)

ETA M54 setup with live, read-only encoder readings from the attached device.

Falcon V2 connected to physical hardware, using the shared native rotator dialog:

[![Physical Falcon V2 native motion controls](docs/images/native-falcon.png)](docs/falcon-v2.md)

Native captures use the standalone ASCOM theme; NINA supplies its own theme.
Device guides include more screenshots and distinguish physical hardware from
simulation. EFW hardware validation included calibration and full slot sweeps.

## Build from source

Windows builds need .NET 8, stable Rust with the MSVC toolchain, and Visual Studio
C++ build tools. From the checkout:

```powershell
./scripts/test.ps1
./scripts/build.ps1                  # NINA ZIP
./scripts/build-ascom.ps1            # Portable ASCOM ZIP and Alpaca server
./scripts/install-inno.ps1           # Once: installer compiler
./scripts/build-ascom-installer.ps1  # Windows setup EXE
```

Outputs are in `artifacts`. Local and ordinary CI builds are unsigned; Windows
release binaries are signed by **StackFoundry LLC**. Linux/macOS server and
workers build with `cargo build --workspace --release --locked`;
[portable build instructions](docs/portable-rust.md) cover SDK libraries and USB
permissions. Native CI artifacts cover x86-64 and ARM64; they are not macOS-notarized.

Hardware code is grouped by vendor: `regain-zwo`, `regain-pegasus`,
`regain-deepskydad`, `regain-wanderer`, `regain-ioptron`, `regain-skywatcher`
and `regain-10micron`. They share `regain-transport` for serial I/O,
`regain-worker` for accessory IPC and `regain-mount` for mount types, framing
and simulation. Packages use one
hardware executable, `regain-device`, with vendor/device subcommands:

```sh
regain-device zwo camera-sdk --list --simulate
regain-device pegasus fc3 status --serial SIMULATION --simulate
regain-device wanderer eta status --serial SIMULATION --simulate
regain-device zwo mount status --simulate
```

NINA, ASCOM and Alpaca select these modes automatically, keeping separate
processes for device isolation. See [crate boundaries and CLI
migration](docs/architecture.md#crate-boundaries).

<a id="help-add-a-camera"></a>

To help add a camera, use the separate [CameraKit](scripts/camera-kit/README.md)
release ZIP to collect local diagnostics and SDK USB traces. No compiler is
needed and nothing uploads automatically.

NINA and native ASCOM camera setup offer live transfer logging controls:
**circular** (default), **verbose**, or **off**. Circular mode keeps recent
command, USB and SDK API metadata in separate rotating files and emits it to
the host log on a fault. Images are never logged. See
[camera timing diagnostics](docs/camera-timed-diagnostics.md) for file locations,
coverage and how to compare successive captures. The live direct
cooler limit defaults to **25 percentage points per five seconds**; SDK mode
uses the vendor cooler controller.

[Opt-in USB reset recovery](docs/usb-recovery.md) ·
[Multiple Alpaca focusers](docs/focusers.md) ·
[Architecture and worker protocols](docs/architecture.md) ·
[Regain Hub implementation plan](docs/hub-plan.md) ·
[Camera bring-up](docs/camera-bringup.md) ·
[Accessory tracing](docs/accessories.md) ·
[Release process](docs/releasing.md).

PulsarFab regain is independent and is not affiliated with or supported by ZWO.
Code and artwork are [Apache-2.0](LICENSE); bundled components retain their own
licenses. See [third-party notices](THIRD_PARTY_NOTICES.md).
