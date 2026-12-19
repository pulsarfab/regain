# regain-10micron

Independent Rust driver for 10Micron GM-series mounts (GM1000HPS to GM4000HPS)
over their LX200-extended protocol, by TCP (port 3490) or serial. It needs
firmware 2.14.9 or newer for `:Ginfo#`. No vendor SDK or ASCOM dependency.

```no_run
use regain_10micron::GmMount;
use regain_mount::{Mount, link, lx200::Lx200};
let link = link::tcp("192.168.1.50:3490")?;
let mut mount = GmMount::new(Lx200::new(link, regain_10micron::TIMEOUT, Default::default()))?;
println!("{:?}", mount.status()?);
# Ok::<(), anyhow::Error>(())
```

The mount keeps its own clock, site, limits and pointing model. This driver
sets the site, but not the time. Tested against its protocol simulator only;
physical acceptance is pending. See the [mount guide](https://github.com/pulsarfab/regain/blob/main/docs/mounts.md).

Part of [PulsarFab regain](https://github.com/pulsarfab/regain). Apache-2.0.
This project is not affiliated with 10Micron.
