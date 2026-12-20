//! `regain-device skywatcher mount status|serve`.
use super::{BAUD, SkyWatcher, simulation, site_or_default, wire::Wire};
use anyhow::Result;
use regain_mount::link;
use regain_mount::worker::{self, Address};

const USAGE: &str = "regain-device skywatcher mount status|serve --site LAT,LON (--port PATH [--baud 9600] | --tcp HOST:PORT | --simulate) [--state PATH]";

pub fn run(args: Vec<String>) -> Result<()> {
    let args = worker::parse_args(&args, USAGE)?;
    let site = site_or_default(args.site)?;
    let mount: Box<dyn regain_mount::Mount> = match &args.address {
        Address::Simulation => Box::new(SkyWatcher::new(simulation::new(), site)?),
        // the EQMOD cable and USB ports need DTR off
        Address::Serial(port) => Box::new(SkyWatcher::new(
            Wire::new(link::serial(port, args.baud.unwrap_or(BAUD), false)?),
            site,
        )?),
        Address::Tcp(address) => Box::new(SkyWatcher::new(Wire::new(link::tcp(address)?), site)?),
    };
    worker::run(&args.action, mount, args.state)
}
