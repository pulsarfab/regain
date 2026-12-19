//! Each mount worker, run as the real process over its JSON-line protocol
//! against its vendor simulator.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

struct Worker {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<std::process::ChildStdout>,
}
impl Worker {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_regain-device"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input: Some(input),
            output,
        }
    }
    fn ask(&mut self, request: Value) -> Value {
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn ok(&mut self, request: Value) -> Value {
        let r = self.ask(request.clone());
        assert_eq!(r["ok"], true, "{request} -> {r}");
        r["result"].clone()
    }
    fn finish(mut self) {
        self.input = None;
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            assert!(Instant::now() < end, "worker did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn exercise(args: &[&str], model: &str) {
    let mut w = Worker::start(args);
    assert_eq!(w.ok(json!({"command": "identity"}))["model"], model);
    let caps = w.ok(json!({"command": "capabilities"}));
    assert_eq!(caps["pulse_guide"], true);
    let status = w.ok(json!({"command": "status"}));
    let dec = status["position"]["dec_degrees"].as_f64().unwrap();
    assert!(dec.abs() > 89.0, "starts at the pole: {status}");
    // a target an hour west of the meridian, from the mount's own reading
    let ra = (status["position"]["ra_hours"].as_f64().unwrap() - 1.0).rem_euclid(24.0);
    w.ok(json!({"command": "slew", "ra_hours": ra, "dec_degrees": 25.0}));
    let end = Instant::now() + Duration::from_secs(15);
    let status = loop {
        let s = w.ok(json!({"command": "status"}));
        if s["slewing"] == false {
            break s;
        }
        assert!(Instant::now() < end, "slew did not end: {s}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(status["tracking"], true, "{status}");
    assert!((status["position"]["dec_degrees"].as_f64().unwrap() - 25.0).abs() < 0.01);
    w.ok(json!({"command": "pulse", "direction": "north", "ms": 200}));
    assert_eq!(
        w.ask(json!({"command": "pulse", "direction": "up", "ms": 200}))["ok"],
        false
    );
    assert_eq!(
        w.ask(json!({"command": "pulse", "direction": "north", "ms": 0}))["ok"],
        false
    );
    assert_eq!(
        w.ask(json!({"command": "slew", "ra_hours": 25, "dec_degrees": 0}))["ok"],
        false
    );
    assert_eq!(
        w.ask(json!({"command": "slew", "ra_hours": 1, "dec_degrees": 0, "x": 1}))["ok"],
        false
    );
    assert_eq!(w.ask(json!({"command": "fly"}))["ok"], false);
    w.ok(json!({"command": "tracking", "enabled": false}));
    assert_eq!(w.ok(json!({"command": "status"}))["tracking"], false);
    w.ok(json!({"command": "park"}));
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let s = w.ok(json!({"command": "status"}));
        if s["parked"] == true {
            break;
        }
        assert!(Instant::now() < end, "park did not end: {s}");
        std::thread::sleep(Duration::from_millis(100));
    }
    w.ok(json!({"command": "unpark"}));
    w.finish();
}

#[test]
fn zwo_mount_worker() {
    exercise(&["zwo", "mount", "serve", "--simulate"], "ZWO AM5");
}

#[test]
fn ioptron_mount_worker() {
    exercise(
        &["ioptron", "mount", "serve", "--simulate"],
        "iOptron CEM40",
    );
}

#[test]
fn skywatcher_mount_worker() {
    exercise(
        &[
            "skywatcher",
            "mount",
            "serve",
            "--simulate",
            "--site",
            "40,-75",
        ],
        "Sky-Watcher EQ6-R Pro",
    );
}

#[test]
fn tenmicron_mount_worker() {
    exercise(
        &["10micron", "mount", "serve", "--simulate"],
        "10micron GM1000HPS",
    );
}

#[test]
fn mount_workers_explain_bad_arguments() {
    for args in [
        &["zwo", "mount", "serve"][..],
        &["skywatcher", "mount", "serve", "--simulate"],
        &["ioptron", "mount", "list"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_regain-device"))
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args:?}");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_regain-device"))
        .args(["10micron", "mount", "status", "--simulate"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["identity"]["firmware"], "3.1.16");
}
