# regain-skywatcher

Independent Rust driver for Sky-Watcher equatorial mounts (EQ6-R, HEQ5, EQ8,
AZ-EQ6 in EQ mode and the rest of the family) through the motor controller
protocol that EQMOD cables and the mounts' USB ports carry. No vendor SDK or
ASCOM dependency.

The controller knows only encoder steps. This driver turns them into sky
coordinates with the computer's clock and the site it is given. It also runs
slews and then tracking, and times guide pulses by changing axis rates. Axes
start at the power-on home position, with the counterweight down and the
telescope at the pole. Sync is an offset held by the driver, and park returns to
the home position.

```no_run
use regain_skywatcher::{SkyWatcher, wire::Wire};
use regain_mount::{Mount, Site, link};
let link = link::serial("COM3", regain_skywatcher::BAUD, false)?;
let mut mount = SkyWatcher::new(Wire::new(link), Site::new(40.0, -75.0)?)?;
println!("{:?}", mount.status()?);
# Ok::<(), anyhow::Error>(())
```

Tested against its controller simulator only; physical acceptance is pending.
See the [mount guide](https://github.com/pulsarfab/regain/blob/main/docs/mounts.md).

Part of [PulsarFab regain](https://github.com/pulsarfab/regain). Apache-2.0.
This project is not affiliated with Sky-Watcher or Synta.
