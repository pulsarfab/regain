//! `regain-device 10micron mount status|serve`.
use super::{BAUD, GmMount, TIMEOUT, simulation};
use anyhow::Result;
use regain_mount::link;
use regain_mount::lx200::Lx200;
use regain_mount::worker::{self, Address};
use std::time::Duration;

const USAGE: &str = "regain-device 10micron mount status|serve (--tcp HOST[:3490] | --port PATH [--baud 9600] | --simulate) [--state PATH]";

pub fn run(args: Vec<String>) -> Result<()> {
    let args = worker::parse_args(&args, USAGE)?;
    let mount: Box<dyn regain_mount::Mount> = match &args.address {
        Address::Simulation => Box::new(GmMount::new(simulation::new())?),
        Address::Serial(port) => Box::new(GmMount::new(Lx200::new(
            link::serial(port, args.baud.unwrap_or(BAUD), true)?,
            TIMEOUT,
            Duration::ZERO,
        ))?),
        Address::Tcp(address) => {
            let address = if address.contains(':') {
                address.clone()
            } else {
                format!("{address}:{}", super::TCP_PORT)
            };
            Box::new(GmMount::new(Lx200::new(
                link::tcp(&address)?,
                TIMEOUT,
                Duration::ZERO,
            ))?)
        }
    };
    worker::run(&args.action, mount, args.state)
}
