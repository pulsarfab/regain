# regain-ioptron

Independent Rust driver for iOptron equatorial mounts that speak the RS-232
command language V3: CEM26, GEM28, CEM40, GEM45, CEM60, CEM70, CEM120 and their
EC versions, and the HEM series. No vendor SDK or ASCOM dependency.

```no_run
use regain_ioptron::IoptronMount;
use regain_mount::{Equatorial, Mount, link, lx200::Lx200};
let link = link::serial("COM5", regain_ioptron::BAUD, true)?;
let mut mount = IoptronMount::new(Lx200::new(link, regain_ioptron::TIMEOUT, Default::default()))?;
println!("{:?}", mount.status()?);
mount.slew(Equatorial::new(5.5, 22.0)?)?; // only with the sky and pier clear
# Ok::<(), anyhow::Error>(())
```

Tested against its protocol simulator only; physical acceptance is pending.
See the [mount guide](https://github.com/pulsarfab/regain/blob/main/docs/mounts.md).

Part of [PulsarFab regain](https://github.com/pulsarfab/regain). Apache-2.0.
This project is not affiliated with iOptron.
