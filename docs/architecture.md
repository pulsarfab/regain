# Architecture and protocol

The 0.6 development branch adds a shared hub alongside the standalone device
integrations. The [Regain Hub plan](hub-plan.md) tracks remaining acceptance;
[hub contracts](hub-contract.md) define its configuration and IPC.

## Shared hub (0.6 preview)

```text
Native Regain workers / Alpaca / Windows ASCOM / virtual outputs
                              |
                    regain-hub source actors
              shared leases, caches and command ownership
                              |
           configured virtual devices and explicit groups
                              |
           native NINA / native ASCOM / Alpaca HTTP
```

`regain-hub` owns configuration, source lifetimes, freshness, recovery fences and
output identities. `regain-alpaca` hosts it; `--hub-host` runs the shared local
host without an HTTP listener. NINA and ASCOM attach over private IPC. HTTP
publication attaches to that same host, so multiple frontends reuse one source
actor rather than opening competing device connections.

The eight output classes are Camera, Focuser, Rotator, FilterWheel,
CoverCalibrator, Switch, SafetyMonitor and ObservingConditions. Switch channels,
safety policies and weather metrics can combine sources; typed device proxies
preserve their source's capabilities. Focuser and camera groups coordinate
explicit operations and report per-member results rather than promising atomic
hardware action. Camera outputs share acquisition ownership and immutable images.

Native sources reuse the existing vendor workers and camera core. Windows COM
sources run in bounded, isolated x86/x64 helpers. Alpaca sources use bounded
network transport. Source generations and suspend/resume fences withdraw old
observations; uncertain commands require reconciliation and are never replayed.
Republishing an upstream camera does not add native same-frame reread support.

One generated parameter contract supplies labels, defaults, limits and descriptions
to the native and browser editors. Discovery creates reviewed drafts; saving a
configuration does not connect equipment. See [Hub setup](hub-setup.md).

## Standalone devices

```text
NINA / ASCOM / Alpaca
        |
        +-- regain-core: camera recovery and session ownership
        |
        +-- regain-device VENDOR DEVICE: one process per device session
                    |
                    +-- regain-zwo: ASI direct/SDK, CAA, EFW, EAF
                    +-- regain-pegasus: FocusCube3, Falcon V2
                    +-- regain-deepskydad: OFP2
                    +-- regain-wanderer: ETA M54
                    +-- regain-zwo, regain-ioptron, regain-skywatcher,
                        regain-10micron: mounts, on regain-mount
```

## Crate boundaries

| Crate | Responsibility |
| --- | --- |
| `regain-zwo` | ZWO protocols, camera processing, ZWO HID report transport and AM mounts (`mount` feature) |
| `regain-pegasus` | Pegasus protocols; `fc3` and `falcon` modules; shared serial framing |
| `regain-deepskydad` | DeepSkyDad protocols; `ofp2` module |
| `regain-wanderer` | Wanderer Astro protocols; `eta` module |
| `regain-mount` | Mount trait and types, serial/TCP links, LX200 framing, simulated mount and mount worker |
| `regain-ioptron` | iOptron command language V3 mounts |
| `regain-skywatcher` | Sky-Watcher motor controller protocol, axis geometry and slew/guide timing |
| `regain-10micron` | 10Micron GM-series mounts |
| `regain-transport` | Serial candidate enumeration, explicit port settings and bounded frame reads |
| `regain-worker` | Bounded accessory JSON-line input, reply envelopes and polling loop |
| `regain-core` | Camera sessions, capture recovery and child-process ownership |
| `regain-hub` | Shared sources, virtual devices, coordination, configuration and local IPC |
| `regain-device` | One hardware worker executable; dispatch only |
| `regain-alpaca` | Universal Alpaca server and native camera supervisor frontends |

Add another product to its vendor module. Extract cross-vendor code when two
implementations share behavior, rather than inventing a universal device trait.
Serial framing validation, identity checks, pacing, uncertain-write handling,
and motion limits belong to the device protocol. The common transport never
retries writes. ETA streaming telemetry and its lack of a physical halt remain
explicit. ZWO's HID report IDs and descriptor rules stay inside `regain-zwo::hid`.
Camera USB transfer recovery remains in `regain-zwo::asi::direct`.

## One hardware executable

`regain-device` replaces the separate per-product workers from release 0.5.0.0.
NINA, ASCOM and Alpaca launch it with an explicit selector:

| Selector | Device/backend |
| --- | --- |
| `zwo camera-direct` | SDK-free ASI USB camera backend |
| `zwo camera-sdk` | ASI vendor SDK backend |
| `zwo caa` | CAA rotator |
| `zwo efw` / `zwo eaf` | Filter wheel / focuser |
| `pegasus fc3` / `pegasus falcon` | FocusCube3 / Falcon V2 |
| `deepskydad ofp2` | OFP2 flat panel |
| `wanderer eta` | ETA M54 tilter/back-focus control |

```sh
cargo build --workspace --release --locked
./target/release/regain-device zwo camera-sdk --list --simulate
./target/release/regain-device pegasus fc3 status --serial SIMULATION --simulate
./target/release/regain-device wanderer eta serve --serial SIMULATION --simulate
```

Each standalone device session still has its own process and private pipes.
Standalone native ASCOM retains its per-device connection leases; direct NINA
and standalone Alpaca sessions need exclusive access. The hub shares sources
across its frontends through the common host described above.
Camera recovery can replace a failed
worker without restarting other devices. `regain-alpaca` remains the network
server; `regain-camera` remains the local ASCOM camera supervisor.

We ship one full hardware executable per platform. Vendor crates can still be
embedded independently. Rust applications can select `regain-zwo` library
features (`asi-direct`, `asi-sdk`, `caa`, `accessories`) to include only what they
use. There are no separate per-product CLI downloads. The SDK backend loads a
vendor library at runtime; its presence in the executable does not require an
SDK installation to use another backend.

For Rust consumers, the former product crates become vendor modules:
`regain_caa` → `regain_zwo::caa`, `regain_accessories` → `regain_zwo::accessories`,
`regain_hid` → `regain_zwo::hid`, `regain_fc3` → `regain_pegasus::fc3`,
`regain_ofp2` → `regain_deepskydad::ofp2`, and `regain_eta` → `regain_wanderer::eta`.
Camera source is under `regain_zwo::asi::{direct,sdk}`. Update scripts to use the
selectors above and deploy matching frontend/worker builds together. Existing
NINA IDs, ASCOM registrations, profiles and pipe payloads remain unchanged.

## Camera sessions

`regain-core` owns the recovery policy and remembered controls. The NINA pipe
adapter and standalone Alpaca server use that same controller. Each camera has
its own worker, so a failed SDK process can be replaced without losing its
settings. The old .NET recovery implementation remains for low-level diagnostics
and regression fixtures; production NINA sessions use the Rust controller.

Every Windows worker is placed in a job with kill-on-close. NINA also owns its
Rust supervisor through a job. Cancellation can terminate a hung worker without
terminating its supervisor. One session serializes capture and idle telemetry.
Discovery uses a separate process and does not open devices.

During exposure, the session refreshes temperature and cooler power every two
seconds. SDK workers read those controls directly. Native workers return a
shared copy of the readings already collected by their cooler controller, so
status requests never queue USB work behind a long capture. NINA receives these
readings in its capture-status replies; Alpaca reads the same shared state.

Alpaca serves ICameraV4, IRotatorV3, management, discovery, and setup over a loopback listener
by default. Each camera slot has a stable UUID and device number. Captures run
asynchronously, and ImageBytes streams unsigned RAW16 in ASCOM X/Y order. The
Windows .NET Framework COM driver exposes four official ICameraV4 interfaces
and calls `regain-camera` over a private binary pipe; it contains no camera
recovery logic and never connects to an HTTP server. Camera and CAA native setup
share WPF theme resources. The network CAA frontend owns the same HID worker
as native ASCOM, with per-client connections and a separate persisted serial
and logical offset.

The Rust host never accepts network connections. Its inherited anonymous pipe
handles are private to the parent/child pair. DLL loading uses an explicit
absolute path beside the plugin. SDK C enums are represented as integers and
all buffer geometry is checked, including reading ROI/format/origin back from
the SDK before exposure. The vendor header's `long` matches Windows' 32-bit
`c_long`, even in an x64 process. On 64-bit Linux and macOS, `c_long` is 64-bit;
the same FFI declarations follow the native C ABI. Each platform's CI checks
camera and control structures against a fixture built from the vendor C header.

## Portable Rust transport

Continuous frame downloads include optional `exposureTiming` metadata, fixed
when the acquisition owner receives the raw frame rather than when IPC delivers
it. Its `basis` is `host-receipt-estimate`, not a sensor timestamp.
`estimatedStartUnixMilliseconds` subtracts the configured exposure (rounded up
to milliseconds) from `receivedUnixMilliseconds`. The additional
`freshnessMarginMilliseconds` is the greater of a full exposure and the observed
raw-frame interval, rounded conservatively. Consumers can subtract that margin
when selecting a post-event frame. Transition frames carry null timing.

This estimate does not bound undocumented native buffering, readout delays or
wall-clock adjustments. It supports conservative image sharing, not scientific
exposure-time certification. It changes no camera commands: in-flight exposures
continue, and NINA, ASCOM and Alpaca single-exposure behavior is unchanged.

The Rust workers also run on Linux and macOS, with the same pipe protocol.
Only the NINA/COM adapters and Windows job objects are Windows-specific.
Linux/macOS camera operation still needs hardware testing.

`transport.rs` owns shared frame reads and environment controls. Its Windows
module contains SetupAPI enumeration, ZWO/Cypress IOCTLs, and overlapped I/O.
Only Windows builds depend on `windows-sys`. The native module uses `nusb`
with Linux usbfs or macOS IOKit, exclusive interface claims, vendor control
requests, and bulk-IN transfers. It never loads the camera SDK.

The [direct camera register reference](camera-usb-registers.md) maps USB
commands, shared flag masks, model-specific timing, thermal calibration and
trace-pinned presets. Inline comments distinguish observed SDK sequences from
register meanings that remain unknown.

Each bulk transfer must finish or drain cancellation before its buffer can be
released. An undrained cancellation terminates the worker. A short or failed
chunk invalidates the whole read; existing camera-specific retained-frame
recovery decides whether to reread from byte zero. Camera timing, calibration,
image processing, and cooling logic are shared. See
[portable build and hardware testing](portable-rust.md).

The Windows ASI2600 P25 path may reopen the handle after two failed reads when
completed pixel chunks provide continuity evidence. It verifies the original
interface and serial, restores environment controls, and checks chunk hashes on
reread. This consumes the existing retry budget; it never starts another exposure.
Calibration and frame context stay in the same worker. Cross-worker adoption and
automatic OS device resets are not implemented. See [USB lifecycle](usb-lifecycle.md).

## Wire version 1

The worker protocol below is distinct from the supervisor's `--stdio` adapter.
The supervisor adds recovery options to `open`, returns a status object with
phase/backend details, and attaches final capture metadata to `download`.

Each request is a 4-byte little-endian JSON length followed by UTF-8 JSON:

```json
{"version":1,"id":42,"method":"status","params":null}
```

Each response has the same framing, immediately followed by `binaryLength`
bytes of image data if present:

```json
{"version":1,"id":42,"ok":true,"result":2,"binaryLength":0}
```

Errors carry `error`, `sdkCode`, and `sdkOperation`; error responses never
contain pixels. Requests/responses are bounded to 64 KiB of JSON. Frames are
bounded to 512 MiB and must match width × height × 2 exactly. A download response
contains `{width,height,bytes}` and contiguous little-endian unsigned RAW16
pixels. No JSON pixel arrays, base64, per-pixel RPC, or temporary image files are
used. This trades a few bulk memory copies for simpler frame ownership than
shared memory, and accommodates the ASI6200's 122,342,976-byte frame (exact size
is computed from dimensions, never a fixed camera-specific allocation).

Direct responses additionally report `readRecoveries`. A successfully validated
frame may include `cleanupError` if stopping/resetting the camera afterward
failed. The frame remains usable; the direct server rejects another `start`
until the connection is reopened. Environment controls remain available while
the supervisor replaces the worker. Research CLI runs emit the valid frame and
then stop on this condition.

Direct cancellation also requires successful hardware cleanup. The common
completion boundary and server never acknowledge a clean abort when stopping
or verifying the device failed; that session requires reconnection. Cleanup
must run even when cancellation or a USB error interrupts setup or exposure.
Model-specific clock, standby and DDR commands remain inside the direct
backend. ASI2600/6200 share the host-timed synchronization and gate-restoration
logic with explicit timing/register profiles; Bayer cameras share their own
wake-before-stop sequence.

Cooled cameras reapply acknowledged actuator settings after sensor
initialization, including initialization errors, and verify their hardware
state. This preserves the target, current power and regulator history.
Per-frame reapplication also preserves the one-second feedback deadline so
rapid short captures cannot starve cooling; reconnect restoration resets the
deadline. Exposure abort retains thermal settings, while disconnect disables
the cooler and supported heater. See the [abort investigation and hardware
acceptance](asi6200-abort-cleanup.md).

Direct USB errors may also carry `transportFailure`, with category, chunk,
completed bytes, frame bytes, deadline flag, and available OS status. The same
object is included in the `details` field of `transfer.failed` diagnostics.
Optional fields preserve compatibility with version-1 clients.

Methods: `list`, `open` (name and optional serial), `get`, `set`, `start`
(width, height, bin, x, y, microseconds, dark), `status`, `download`, `stop`,
`close`. `fault` and `simulation` exist only with `--simulate`; a real SDK host
rejects both. Responses echo request IDs; mismatches, truncated payloads or
bad bounds invalidate the worker. Standard error is diagnostics only.

The ASI585MM Pro/ASI662MC/ASI676MC Direct USB worker additionally accepts opt-in `mode: "video"` and
`maxFps` on `start`/`validate`; omitted mode remains `still`. Video is limited to
30-second exposures with retained replay disabled (`readRetries` omitted/zero).
Its acquisition pacing and exposure waits are cancellable. See
[ASI662MC video semantics and hardware evidence](asi662mc.md#experimental-continuous-video-source-builds).
The [ASI676MC validation](asi676-video.md) uses the shared video engine with its
own sensor profile and limits.
The [ASI585MM Pro](asi585mm-pro.md) uses the same engine with mono processing,
bins 1–4, and cooling serviced during exposure and delivery waits.
This low-level option does not automatically change the higher-level clients.

Worker stderr may contain `REGAIN_DIAGNOSTIC ` followed by a JSON record with
`version: 1`, `level`, `event`, `message`, and `pid`. These records never appear
on stdout or change a command result. NINA sends retry/failure events to its
Warning log, recovery events to Info, and routine frame delivery to Debug.
Plain stderr, including SDK loader errors, is kept at Info. No diagnostic path
uses NINA notifications or error dialogs. Logger failures are ignored so they
cannot interrupt capture. Terminal capture failures still follow the normal
error contract when recovery is exhausted.

USB read failures are logged as they occur, including the retry count, cause,
and whether recovery rereads a retained frame or advances the guide stream.
The supervisor logs fallback decisions, replacement exposures, restored
controls/cooling, successful recovery, and final failure without an image.

## Time bounds and recovery

The parent independently bounds each command (15 seconds), download (60
seconds), SDK exposure readiness (requested duration + 30 seconds), USB delay (5
seconds), cooling settle (300 seconds), and total retry count (3 by default).
Retries apply only when the requested exposure is no longer than
`MaximumRetryExposureSeconds` (30 seconds by default, inclusive). Longer
exposures are permitted. Ready-frame rereads are independent of this cutoff;
setting it to zero disables replacement exposures. Direct guide stream
resynchronization is subject to the cutoff because it reads a subsequent frame.

Direct readiness includes USB readout and processing, so its budget is exposure
duration + exposure grace + `(readRetries + 1) * DownloadTimeoutSeconds`.
The parent sends `captureTimeoutSeconds` with one additional command-timeout
margin for the worker watchdog. NINA's outer timeout includes the same allowance.
The supervisor still separately bounds the final image transfer over IPC.
The direct worker also receives `transferTimeoutSeconds` (default 60), set to
`DownloadTimeoutSeconds`. This bounds each complete USB read attempt; each replay
gets a fresh budget. The five-second chunk deadline is capped by the remaining
whole-read budget. Cancellation drain and control calls retain their own bounds.
The SDK call does not have to cooperate with cancellation. Polling is 25 ms;
the SDK itself reports its internal capture/transfer failure as an exposure
state in many cases, before the application calls `ASIGetDataAfterExp`.

Control snapshots explicitly exclude auto-exposure controllers, USB hub reset,
GPS and other action-like controls. Requested changes are retained separately
from observed temperature/power. Applied values are cached per host to avoid
rewriting unchanged controls on each short exposure, but all are replayed and
read back after a host replacement. Cooler enablement is restored after the
target. Cooling only gates recovery if it was enabled before failure. The
original temperature reference is retained across all attempts.

Permanent SDK size/format/parameter errors are surfaced immediately; camera
removal, closed/invalid ID, timeout, failed state and generic SDK errors use
the bounded recovery path. Cancellation never spends retry budget or starts a
replacement exposure. After cancellation or exhaustion, the supervisor makes a
bounded background attempt to reconnect and restore controls, without an
exposure. Idle telemetry can retry a failed control connection later. The
original thermal reference survives this idle reconnect and gates the next
capture. Unavailable control connections expose an error state and unknown
temperature/power rather than stale telemetry. Disconnect also attempts cooler
shutdown by serial when the direct worker has already died. At retry exhaustion
the final capture exception includes the last failure and attempt count.
No failed/partial frame reaches NINA.

## Native USB accessories

`regain-zwo::hid` owns the Windows HID, Linux hidraw, and macOS IOKit control-report
transports. The `caa` and `accessories` modules share this layer. EFW/EAF
protocol parsing and motion bounds live in Rust; `AccessorySession` in the shared
Windows UI assembly provides serialized local IPC for NINA and native ASCOM.
The Alpaca accessory coordinator launches the same worker and tracks ClientIDs.
No SDK DLL or HTTP bridge is used in the native accessory drivers. See
[accessory protocol and tracing](accessories.md).

## Serial accessories

`regain-pegasus`, `regain-deepskydad`, and `regain-wanderer` implement device protocols.
NINA and native ASCOM use the shared `AccessorySession` JSON worker client and
setup theme. Their ASCOM local servers compile the same `src/Shared/SerialServer.cs`
host and use `SharedAccessoryDevice` connection leases. The host owns one worker;
32/64-bit clients receive independent connection leases. Alpaca uses the same
workers through its asynchronous worker client. These frontend owners remain
mutually exclusive at the physical serial port.

ETA reuses the focuser routes/provider for common back focus, and exposes
individual tilt points through actions and setup. Its streaming telemetry and
sequential point movement stay inside `regain-wanderer::eta`. Unlike the other serial
accessories, selection uses a port path because the tested CH340 adapter has no
unique hardware serial. See [ETA protocol and limits](eta.md).

## Dynamic Alpaca focusers

Focuser numbers identify configured instances, independent of model. The persisted
slot registry creates separate workers and profiles for each EAF, FocusCube3, or
ETA, including repeated models. Connection/configuration changes share a gate to
reject duplicate physical selections. Existing profile IDs migrate without
renumbering. See [multiple focusers](focusers.md).

Rotators use the same persisted slot registry as focusers, with separate profiles
and device-number namespaces. Native Falcon and CAA share `CaaSession` and the
rotator setup window. FocusCube3 and Falcon share `Regain.Pegasus.ASCOM.exe`,
which registers both classes under one AppID and owns one worker per device.
