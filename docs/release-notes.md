# PulsarFab regain 0.6.4.0

Fixes a false fault after stopping an iOptron mount.

- **iOptron stop:** the mount answers a stop, but the driver did not read the
  answer. It joined the next status reply, and the driver latched a fault that
  refused everything but further stops until the client reconnected. The mount
  itself had stopped. The driver now sends the stop at once, as before, and then
  reads the answer; one that comes late is taken off the next status reply.
- A stop can take up to 3 seconds to return on a mount that does not answer it.
  That alone is not a fault: the next status read shows whether the mount is
  still there.

This affects aborted slews and aborted or overdue home searches on iOptron
mounts in the native driver, whether used through `regain-alpaca` or
`regain-device`. The other mount families, cameras and accessories are
unchanged.

The fix is tested against protocol simulators only, as are all the native mount
drivers, which remain a preview. Before anyone relies on one, it needs physical
acceptance on its mount (slews, limits, meridian behaviour, park, homing and
guiding), watched by someone who can cut its power. Clients that move the mount
unattended keep their own horizon, meridian and safety checks.

See [native mount drivers](https://github.com/pulsarfab/regain/blob/v0.6.4.0/docs/mounts.md).
Use `Regain-0.6.4.0.zip` for NINA or
`Regain-ASCOM-0.6.4.0-win-x64-setup.exe` for Windows ASCOM and Alpaca.
Rust workspace crates advance to **0.6.4**. Existing camera, QHY, filter wheel,
accessory, mount, recovery and Hub features remain included.
