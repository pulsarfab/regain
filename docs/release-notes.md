# PulsarFab regain 0.6.3.0

Native mount drivers, preview: ZWO AM, iOptron, Sky-Watcher and 10Micron
mounts without vendor drivers, served to NINA, ASCOM and Alpaca clients as
Alpaca telescopes.

- **Four mount families:** ZWO AM3, AM5 and AM5N; iOptron CEM, GEM, HEM and HAE
  mounts that speak command language V3; Sky-Watcher EQ6-R, HEQ5, EQ8, AZ-EQ6
  (EQ mode) and their family, over the motor controller protocol; 10Micron
  GM1000HPS to GM4000HPS, firmware 2.14.9 or newer, by TCP or serial. Each runs
  in its own `regain-device` worker. Writes are never retried, a failed
  exchange latches a fault, and stops still go out after one.
- **Alpaca telescopes:** `regain-alpaca` serves each configured mount as an
  ITelescopeV3 device. Add a mount at `/setup/mounts`, give it a port or network
  address and the site. NINA discovers it; the ASCOM Platform 7 Chooser lists it
  for other ASCOM clients. Slews, sync, abort, tracking, pulse guiding, guide
  rates, park, home, site and time are supported.
- **Knowing where the mount is:** every status says whether the position is
  known (absolute encoders, or a home-sensor search since power-on), assumed
  (counted from power-on) or unknown. A worker given `--state` remembers between
  sessions whether the mount was home. After a crash or power cut away from home,
  or a sync more than 10 degrees off, the position is unknown and slews, syncs,
  park, going home and starting tracking are refused until it is re-established.
- **Homing:** FindHome searches with home sensors on iOptron CEM40, GEM45, CEM60,
  CEM70, CEM120, HEM and HAE mounts, and on Sky-Watcher controllers that report
  index sensors (EQ8, AZ-EQ6, AZ-EQ5); a successful search makes the position
  known. The `Regain.Mount.SetHome` action takes the present position as home
  (iOptron, Sky-Watcher), and `Regain.Mount.ConfirmPosition` accepts it after the
  mount's own homing or a plate solve. Sky-Watcher mounts with auxiliary encoders
  notice an axis turned by hand with its clutch open.
- **Security:** System.Text.Json is updated to 10.0.16 for two .NET advisories.

These drivers are tested against protocol simulators only. Before anyone
relies on one, it needs physical acceptance on its mount (slews, limits,
meridian behaviour, park, homing and guiding), watched by someone who can cut
its power. Clients that move the mount unattended keep their own horizon,
meridian and safety checks.

See [native mount drivers](https://github.com/pulsarfab/regain/blob/v0.6.3.0/docs/mounts.md).
Use `Regain-0.6.3.0.zip` for NINA or
`Regain-ASCOM-0.6.3.0-win-x64-setup.exe` for Windows ASCOM and Alpaca.
Rust workspace crates advance to **0.6.3**, including the new `regain-mount`,
`regain-ioptron`, `regain-skywatcher` and `regain-10micron` crates. Existing
camera, QHY, filter wheel, accessory, recovery and Hub features remain included.
