# regain-mount

Shared parts of the regain native mount drivers: the `Mount` trait and its
types, bounded serial and TCP links, `#`-terminated LX200 framing with a
session that latches its first fault, sexagesimal codecs, sidereal time, a
real-time simulated equatorial mount, and the JSON-line worker that
`regain-device VENDOR mount` runs.

Vendor protocols live in `regain-zwo` (`mount` feature), `regain-ioptron`,
`regain-skywatcher` and `regain-10micron`. See the [mount guide](https://github.com/pulsarfab/regain/blob/main/docs/mounts.md).

Part of [PulsarFab regain](https://github.com/pulsarfab/regain). Apache-2.0.
This project is not affiliated with the hardware vendors it supports.
