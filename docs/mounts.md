# Native mount drivers

Preview. These drivers are tested only against protocol simulators. Before
anyone relies on them, each needs physical acceptance: slews, limits, meridian
behaviour, park and guiding on a real mount, watched by someone who can cut its
power. Clients that move the mount unattended keep their own horizon, meridian
and safety checks. These drivers add none beyond what the mount firmware enforces.

| Mount | Crate | Connection | Notes |
| --- | --- | --- | --- |
| ZWO AM3, AM5, AM5N | `regain-zwo` (`mount` feature) | USB serial, 9600 baud | Park goes to the home position with tracking off, as INDI does. The parked state is held by the driver and kept between sessions. No home search. |
| iOptron CEM26, GEM28, CEM40, GEM45, CEM60, CEM70, CEM120 and EC versions, HEM series | `regain-ioptron` | USB serial, 115200 baud (older mounts 9600) | Command language V3. Home is the zero position: `:MH#` goes there, `:SZP#` sets it, and `:MSH#` searches for it with the zero position sensors of the CEM40, GEM45, CEM60, CEM70, CEM120, HEM and HAE series. The CEM26 and GEM28 have none, by iOptron's manuals. |
| Sky-Watcher EQ6-R, HEQ5, EQ8, AZ-EQ6 (EQ mode) and family | `regain-skywatcher` | EQMOD cable or USB, 9600 baud (USB mounts 115200) | The driver converts encoder steps to sky coordinates, runs slews and times guide pulses. It needs `--site`. It tells when the controller has lost power. Controllers that report home sensors (EQ8, AZ-EQ6, AZ-EQ5) search for home with them; those with auxiliary encoders show a move by hand. |
| 10Micron GM1000HPS to GM4000HPS | `regain-10micron` | TCP port 3490, or serial | Firmware 2.14.9 or newer; older firmware is refused on connect. Absolute encoders: the position is always known. The mount's clock, limits and model are its own. The driver sets the site. To run beside another program that holds port 3490, connect to the second command port: `--tcp HOST:3492`. |

## Knowing where the mount is

Only the 10Micron measures its position. The others count motor steps from
where they stood when they powered on, and take that place as home. If a mount
powers on anywhere else, after a power cut during a slew, say, every position
it reports is wrong, and a slew goes to the wrong place: possibly into the
pier. A capture program that resumes after a crash or a power cut must know
which case it is in before it moves the mount.

Each status therefore carries `position_state`:

| `position_state` | Meaning |
| --- | --- |
| `known` | Measured: absolute encoders (10Micron), or a home-sensor search since power-on (iOptron, Sky-Watcher EQ8 and AZ-EQ) |
| `assumed` | Counted from the power-on position, taken as home. Right if the mount was at home when it powered on. |
| `unknown` | The count is wrong: lost away from home, an axis moved by hand, or a sync far off. Slews, syncs, park, going home and starting tracking are refused. Aborting, stopping tracking and guide pulses still work. |

The worker keeps, in its `--state` file, the position state, whether the mount
was last seen at home or on its way there, and what the driver itself must keep
(the Sky-Watcher sync offset, the parked state of the Sky-Watcher and ZWO). The
Alpaca server gives each mount slot its own file beside its slots file. When a
worker starts:

- **Sky-Watcher**: the controller says whether it has been initialized since it
  powered on. If it has, it kept its count: tracking is taken up, a goto the
  previous driver left running is stopped, and the sync offset comes back. If
  not, it lost power: the position is assumed if the mount was last seen at
  home (parked, for instance), and unknown if not. The sync offset is dropped.
- **iOptron, ZWO**: a mount that now says it is at home, though it was last
  seen elsewhere and not on its way home, has powered on away from home. Its
  position is unknown.
- Otherwise the saved state stands, so an unknown position stays unknown
  across restarts until it is dealt with.

While the mount runs, the position also becomes unknown:

- **Moved by hand**: Sky-Watcher controllers with auxiliary encoders (EQ8,
  AZ-EQ6, AZ-EQ5) have encoders on the axes themselves, which turn when an
  axis is turned with its clutch open; the motor count does not. The driver
  compares the two at every status read, and more than 2 degrees of
  disagreement is a move by hand. The encoders' scale is learned from the
  first move of 5 degrees or more, and kept. The last readings are kept in
  the state file, so a move while no driver ran is seen at the next start.
- **A sync far off**: a sync, from a plate solve say, more than 10 degrees
  from where the mount says it points is refused. Either the mount moved
  without its count or the solve is wrong; regain cannot tell which, so the
  position becomes unknown. 10Micron syncs are not checked: they correct its
  pointing model, not a count.

To recover from `unknown`:

- **Search for home** where the mount has home sensors (iOptron, Sky-Watcher
  EQ8 and AZ-EQ): the position becomes `known`. ASCOM's FindHome does this.
  - The iOptron runs its own search (`:MSH#`), about 20 seconds. The driver
    waits for it to move and stop at zero; it allows for the reply coming
    only at the end, as one field report has it.
  - The Sky-Watcher driver runs the search, one axis then the other, as
    Green Swamp Server's auto-home does: it reads from the indexer which side
    of the sensor the axis is on, moves toward it 5 degrees at a time until
    it trips (at most 100 degrees), backs off 3 degrees and crosses it again
    the same way, and if the two trips agree within 0.2 degrees, counts the
    axis from there. Then both axes go home. The sensors must be at the home
    position: counterweight down, telescope at the pole.
  - A search that fails (no sensor in range, the mount not moving, or too
    long) stops the mount, leaves the position as it was, and reports why in
    the status `fault` for 30 seconds, or until the next command. Over
    Alpaca, FindHome fails with that reason.
- **Set home by hand**: put the mount at its home position (counterweight
  down, telescope at the pole), then send `set_home` (Alpaca: the
  `Regain.Mount.SetHome` action). The position becomes `assumed`. Sky-Watcher
  and iOptron support it.
- **Confirm the position** after the mount's own homing (ZWO has neither of
  the above in its protocol, but its hand controller and app can home it),
  or after a plate solve shows the reported position is right: send
  `confirm_position` (Alpaca: the `Regain.Mount.ConfirmPosition` action).
  The position becomes `assumed`. Every mount supports it.

What the checks cannot see: a mount without auxiliary encoders moved by hand
while it stayed powered, until a sync shows it, and a power cut before the
state was saved. The worker saves the state at every status read and every
command that moves the mount, so it is at most one status read behind.

## Use them from NINA, ASCOM and Alpaca clients

`regain-alpaca` serves each configured mount as an Alpaca Telescope
(ITelescopeV3). Start the server, open `http://127.0.0.1:11111/setup/mounts`,
add a mount, and give it a serial port (with an optional baud rate) or a
network address, plus the site. Each slot keeps its device number and UUID.
The setup page refuses changes while a client is connected.

- **NINA**: in Equipment → Telescope, choose the regain mount from the Alpaca
  devices NINA discovers. NINA can send the site and time on connect.
- **Other ASCOM clients** (PHD2, SGP, Voyager, TheSkyX and so on): the ASCOM
  Platform 7 Chooser lists discovered Alpaca devices and creates the COM
  driver for them. Pick the regain telescope there.
- **Alpaca clients** connect to `/api/v1/telescope/N/...` directly.

Discovery answers on UDP 32227 and lists only slots with an address set. The
listener and the absence of authentication are the same as for regain's
cameras, described in [ASCOM cameras](ascom.md#run-alpaca).

What the telescope does:

| ASCOM | regain |
| --- | --- |
| RightAscension, Declination, Slewing, Tracking, AtPark, AtHome, SideOfPier, IsPulseGuiding | The worker's `status`, read at most four times a second |
| SlewToCoordinates, SlewToTarget | Return when the mount stops, with the device lock released so AbortSlew gets through. They give up and abort after five minutes. |
| SlewToCoordinatesAsync, SlewToTargetAsync, SyncToCoordinates, SyncToTarget, AbortSlew | Passed to the worker. A slew needs tracking on, as ASCOM requires. |
| PulseGuide, GuideRateRightAscension/Declination | 1 to 9999 ms. Both guide rates set the mount's single rate, 0.1 to 1.0 × sidereal. |
| Park, Unpark, FindHome | Park and FindHome wait for the mount to arrive. FindHome searches with home sensors where the mount has them (iOptron), and otherwise slews to the home the mount knows. Motion while parked is refused with ASCOM's parked error. Motion while the position is unknown is refused with InvalidOperation (0x40B). |
| SiteLatitude, SiteLongitude, SiteElevation | Saved in the slot. Latitude and longitude are also sent to mounts that take a site. |
| UTCDate | Reads this computer's clock. Setting it sends the time to ZWO and iOptron mounts. |
| SiderealTime, Altitude, Azimuth | Computed from this computer's clock and the slot's site |
| EquatorialSystem, AlignmentMode | JNow, German polar |
| MoveAxis, SetPark, SideOfPier (set), alt-az slews, tracking rates other than sidereal, refraction | Not implemented |

The `Regain.Mount.Status` action returns the worker's status (with
`position_state`), identity and capabilities as JSON. The
`Regain.Mount.SetHome` action takes the present position as home; mounts that
cannot answer ActionNotImplemented (0x40C). The `Regain.Mount.ConfirmPosition`
action accepts the reported position after the mount's own homing or a plate
solve. Disconnecting the last client
closes the worker. That stops any slew and leaves tracking as it was.

## Worker

Each mount runs in its own `regain-device` process:

```sh
regain-device zwo mount serve --port COM4 --state zwo.state.json
regain-device ioptron mount serve --port /dev/ttyUSB0 --baud 115200
regain-device skywatcher mount serve --port COM3 --site 40.0,-75.0
regain-device 10micron mount serve --tcp 192.168.1.50
regain-device zwo mount status --simulate
```

`--state PATH` keeps the position state between sessions (see above). Without
it, every session starts with the position assumed. `status` prints the
identity and one status reading, then exits. `serve` takes
one JSON request per line on stdin and answers each with
`{"ok":true,"result":...}` or `{"ok":false,"error":"..."}`:

| Request | Result |
| --- | --- |
| `{"command":"identity"}` | `{"model","firmware"}` |
| `{"command":"capabilities"}` | Which of park, unpark, home, home_search, set_home, sync, pulse_guide, set_guide_rate, set_site, set_time this mount supports, and absolute_encoders |
| `{"command":"status"}` | `position {ra_hours, dec_degrees}`, `position_state` (known, assumed or unknown), `pier_side` (ASCOM's east or west), `tracking`, `slewing`, `parked`, `at_home`, `pulse_guiding`, `guide_rate`, `fault` |
| `{"command":"slew","ra_hours":5.5,"dec_degrees":22}` | Starts a slew; poll `status` for `slewing: false`. Mounts start tracking when the slew ends. |
| `{"command":"sync","ra_hours":5.5,"dec_degrees":22}` | |
| `{"command":"abort"}` | Stops slews and motion; sent even after a fault |
| `{"command":"tracking","enabled":true}` | |
| `{"command":"pulse","direction":"north","ms":500}` | 1 to 9999 ms. Sky-Watcher returns when the pulse ends; the others return as it starts. |
| `{"command":"guide_rate","rate":0.5}` | A fraction of sidereal |
| `{"command":"park"}`, `{"command":"unpark"}`, `{"command":"home"}` | `home` slews to the home the mount knows |
| `{"command":"home_search"}` | Searches for home with home sensors; poll `status` for `at_home`. The position becomes known. |
| `{"command":"set_home"}` | Takes the present position as home, for a mount put there by hand. The position becomes assumed. |
| `{"command":"confirm_position"}` | Accepts the reported position after the mount's own homing or a plate solve. An unknown position becomes assumed. |
| `{"command":"site","latitude":40,"longitude":-75}` | Degrees, east longitude positive |
| `{"command":"time","unix_seconds":1766102400,"utc_offset_hours":-8}` | ZWO and iOptron only |

Unknown fields are refused. When stdin closes, the worker stops any slew and
exits. It leaves tracking as it was. Coordinates are as the mount reports
them: JNow for every mount here.

## Faults

Writes are never retried. A failed exchange, a reply that does not frame, or an
unexpected acknowledgement latches a session fault. After that the worker sends
nothing but stops until it is restarted. A refusal the protocol defines, such
as a slew below the horizon or outside limits, is reported as an error but is
not a fault. 10Micron conditions that stop the mount appear in `fault` without
latching: motors too cold, needing confirmation at the hand pad, or a mount
error.

## Sky-Watcher geometry

The motor controller reports encoder steps, with 0x800000 at power-on. The
driver takes the power-on position as home, with the counterweight down and the
telescope at the pole. It computes hour angle and declination from axis angles,
the computer's clock and the given site. Slews pick the side that keeps the
counterweight below the RA axis: the normal side, ASCOM's pier East, for
positive hour angles. When a slew arrives, RA starts tracking at the
sidereal rate, and the pointing is checked at the next poll; a slew more than
an arcsecond off is corrected with a short goto, waited for so that tracking
starts as it ends. Guide pulses change the RA rate by
the guide rate, or run the Dec axis at it, for the pulse's length. Sync is an
offset in the driver. Park returns to the power-on position. Both are kept in
the worker's state file; the offset is dropped when the controller has lost
power. Setting home writes the power-on count back into both axes, and a
home search writes it at the sensors. The southern hemisphere mirrors the
tracking direction and the declination. Older controllers refuse the feature
inquiry (`q`); the driver takes that as no sensors and no auxiliary encoders.

## Sources

The protocols were read from INDI's `lx200am5`, `ioptronv3`, `lx200_10micron` and
`skywatcherAPI` drivers, with Green Swamp Server read for Sky-Watcher
behaviour. The 10Micron driver was also checked against MountMonitor's
protocol module (MIT, written against 10Micron's protocol 2.15.8 and tested
on firmware 3.2.5 and 3.4); it agrees on every command both use, and its
Gstat tables were not used because they disagree with each other. They were read for behaviour only: no code is taken from them.
Behaviour that differs between firmware versions follows INDI's current
drivers. Which iOptron models have zero position sensors follows iOptron's
instruction manuals and quick start guides (the "Search Zero Position"
menu); the late `:MSH#` reply was reported in AlpacaBridge issue 2420. The
Sky-Watcher feature inquiry, home indexer and auxiliary encoder commands, and
the home search's steps, follow Green Swamp Server (GPL-3, read for
behaviour only).
