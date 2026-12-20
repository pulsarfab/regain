//! `regain-device ioptron mount status|serve`.
use super::{BAUD, IoptronMount, TIMEOUT, simulation};
use anyhow::Result;
use regain_mount::link;
use regain_mount::lx200::Lx200;
use regain_mount::worker::{self, Address};
use std::time::Duration;

const USAGE: &str = "regain-device ioptron mount status|serve (--port PATH [--baud 115200] | --tcp HOST:PORT | --simulate) [--state PATH]";

pub fn run(args: Vec<String>) -> Result<()> {
    let args = worker::parse_args(&args, USAGE)?;
    let mount: Box<dyn regain_mount::Mount> = match &args.address {
        Address::Simulation => Box::new(IoptronMount::new(simulation::new())?),
        Address::Serial(port) => Box::new(IoptronMount::new(Lx200::new(
            link::serial(port, args.baud.unwrap_or(BAUD), true)?,
            TIMEOUT,
            Duration::ZERO,
        ))?),
        Address::Tcp(address) => Box::new(IoptronMount::new(Lx200::new(
            link::tcp(address)?,
            TIMEOUT,
            Duration::ZERO,
        ))?),
    };
    worker::run(&args.action, mount, args.state)
}
