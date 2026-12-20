//! The Alpaca Telescope endpoint, end to end: the real regain-alpaca router
//! starting real `regain-device VENDOR mount serve --simulate` workers.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use regain_alpaca::{profile::Profiles, server::Server};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tower::ServiceExt;

fn router(dir: &std::path::Path) -> (Arc<Server>, Router) {
    let worker = PathBuf::from(env!("CARGO_BIN_EXE_regain-device"));
    let runtime = regain_core::Runtime {
        directory: worker.parent().unwrap().to_path_buf(),
        sdk: "unused".into(),
        simulate: true,
        sdk_simulation: None,
    };
    let profiles = Arc::new(Profiles::new(Some(dir.join("cameras.json"))).unwrap());
    let server = Server::new(profiles, runtime, regain_alpaca::server::Log::new(None));
    let router = server.router();
    (server, router)
}

async fn call(router: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn setup(router: &Router, path: &str, body: Value) -> Value {
    let (status, value) = call(
        router,
        Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{path}: {value}");
    value
}

async fn get(router: &Router, slot: usize, member: &str) -> Value {
    let (status, value) = call(
        router,
        Request::get(format!(
            "/api/v1/telescope/{slot}/{member}?ClientID=7&ClientTransactionID=3"
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{member}");
    assert_eq!(value["ClientTransactionID"], 3);
    value
}

async fn value(router: &Router, slot: usize, member: &str) -> Value {
    let v = get(router, slot, member).await;
    assert_eq!(v["ErrorNumber"], 0, "{member}: {v}");
    v["Value"].clone()
}

async fn put(router: &Router, slot: usize, member: &str, form: &str) -> Value {
    let (status, value) = call(
        router,
        Request::put(format!("/api/v1/telescope/{slot}/{member}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("ClientID=7&{form}")))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{member}");
    value
}

async fn ok(router: &Router, slot: usize, member: &str, form: &str) {
    let v = put(router, slot, member, form).await;
    assert_eq!(v["ErrorNumber"], 0, "{member} {form}: {v}");
}

async fn wait_still(router: &Router, slot: usize) {
    let started = Instant::now();
    while value(router, slot, "slewing").await == true {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "slew never ended"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn ra_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(24.0);
    d.min(24.0 - d)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_vendor_works_as_an_alpaca_telescope() {
    let dir = tempfile::tempdir().unwrap();
    let (server, router) = router(dir.path());
    let site = json!({"latitude": 37.0, "longitude": -122.0, "elevation": 30.0});
    for (slot, vendor) in ["zwo", "ioptron", "skywatcher", "10micron"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            setup(&router, "/setup/api/mounts", json!({"vendor": vendor})).await["slot"],
            slot
        );
        setup(
            &router,
            &format!("/setup/api/mounts/{slot}"),
            json!({"port": null, "tcp": null, "baud": null, "site": site}),
        )
        .await;
    }
    let (_, devices) = call(
        &router,
        Request::get("/management/v1/configureddevices")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let telescopes: Vec<_> = devices["Value"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["DeviceType"] == "Telescope")
        .collect();
    assert_eq!(telescopes.len(), 4, "{devices}");

    for slot in 0..4 {
        let name = value(&router, slot, "name").await;
        // Not connected yet: motion is refused with NotConnected.
        assert_eq!(
            get(&router, slot, "rightascension").await["ErrorNumber"],
            0x407
        );
        ok(&router, slot, "connected", "Connected=true").await;
        assert_eq!(value(&router, slot, "connected").await, true, "{name}");
        assert_eq!(value(&router, slot, "interfaceversion").await, 3);
        assert_eq!(value(&router, slot, "alignmentmode").await, 2);
        assert_eq!(value(&router, slot, "sitelatitude").await, 37.0);
        assert_eq!(value(&router, slot, "canpulseguide").await, true, "{name}");
        assert!(value(&router, slot, "sideofpier").await.as_i64().is_some());
        let lst = value(&router, slot, "siderealtime").await.as_f64().unwrap();
        assert!((0.0..24.0).contains(&lst));

        if value(&router, slot, "atpark").await == true {
            ok(&router, slot, "unpark", "").await;
        }
        ok(&router, slot, "tracking", "Tracking=true").await;
        assert_eq!(value(&router, slot, "tracking").await, true, "{name}");

        // An asynchronous slew an hour east of the meridian, high in the sky.
        let ra = (lst + 1.0).rem_euclid(24.0);
        ok(
            &router,
            slot,
            "slewtocoordinatesasync",
            &format!("RightAscension={ra}&Declination=45"),
        )
        .await;
        wait_still(&router, slot).await;
        let got = value(&router, slot, "rightascension")
            .await
            .as_f64()
            .unwrap();
        let dec = value(&router, slot, "declination").await.as_f64().unwrap();
        assert!(ra_distance(got, ra) < 0.02, "{name}: RA {got} vs {ra}");
        assert!((dec - 45.0).abs() < 0.3, "{name}: Dec {dec}");
        assert_eq!(value(&router, slot, "targetrightascension").await, ra);
        let alt = value(&router, slot, "altitude").await.as_f64().unwrap();
        assert!(alt > 30.0, "{name}: altitude {alt}");

        // A synchronous slew returns only once the mount has stopped.
        let ra2 = (lst - 1.0).rem_euclid(24.0);
        ok(
            &router,
            slot,
            "targetrightascension",
            &format!("TargetRightAscension={ra2}"),
        )
        .await;
        ok(&router, slot, "targetdeclination", "TargetDeclination=30").await;
        ok(&router, slot, "slewtotarget", "").await;
        assert_eq!(value(&router, slot, "slewing").await, false, "{name}");
        let got = value(&router, slot, "rightascension")
            .await
            .as_f64()
            .unwrap();
        assert!(ra_distance(got, ra2) < 0.02, "{name}: RA {got} vs {ra2}");

        // Guiding.
        ok(&router, slot, "pulseguide", "Direction=0&Duration=200").await;
        ok(&router, slot, "pulseguide", "Direction=3&Duration=150").await;
        let bad = put(&router, slot, "pulseguide", "Direction=9&Duration=100").await;
        assert_eq!(bad["ErrorNumber"], 0x401);
        if value(&router, slot, "cansetguiderates").await == true {
            let rate = 0.5 * 15.041067 / 3600.0;
            ok(
                &router,
                slot,
                "guideraterightascension",
                &format!("GuideRateRightAscension={rate}"),
            )
            .await;
            let got = value(&router, slot, "guideraterightascension")
                .await
                .as_f64()
                .unwrap();
            assert!((got - rate).abs() < 1e-5, "{name}: guide rate {got}");
        }

        // Tracking off refuses a slew, as ASCOM requires.
        ok(&router, slot, "tracking", "Tracking=false").await;
        let refused = put(
            &router,
            slot,
            "slewtocoordinatesasync",
            "RightAscension=1&Declination=10",
        )
        .await;
        assert_eq!(refused["ErrorNumber"], 0x40B, "{name}");

        if value(&router, slot, "canpark").await == true {
            ok(&router, slot, "park", "").await;
            assert_eq!(value(&router, slot, "atpark").await, true, "{name}");
            let refused = put(&router, slot, "pulseguide", "Direction=0&Duration=100").await;
            assert_eq!(refused["ErrorNumber"], 0x408, "{name}");
            if value(&router, slot, "canunpark").await == true {
                ok(&router, slot, "unpark", "").await;
                assert_eq!(value(&router, slot, "atpark").await, false, "{name}");
            }
        }

        // Where the mount is: its position state, homing and setting home.
        let vendor = ["zwo", "ioptron", "skywatcher", "10micron"][slot];
        let state = async |router: &Router| -> Value {
            let v = put(
                router,
                slot,
                "action",
                "Action=Regain.Mount.Status&Parameters=",
            )
            .await;
            let status: Value = serde_json::from_str(v["Value"].as_str().unwrap()).unwrap();
            status["position_state"].clone()
        };
        let absolute = vendor == "10micron";
        assert_eq!(
            state(&router).await,
            if absolute { "known" } else { "assumed" },
            "{name}"
        );
        let actions = value(&router, slot, "supportedactions").await;
        assert!(
            actions
                .as_array()
                .unwrap()
                .contains(&json!("Regain.Mount.SetHome")),
            "{actions}"
        );
        assert_eq!(
            value(&router, slot, "canfindhome").await,
            !absolute,
            "{name}"
        );
        if !absolute {
            ok(&router, slot, "findhome", "").await;
            assert_eq!(value(&router, slot, "athome").await, true, "{name}");
            assert_eq!(value(&router, slot, "slewing").await, false, "{name}");
            // only the iOptron searches with home sensors, which proves the position
            let after = if vendor == "ioptron" {
                "known"
            } else {
                "assumed"
            };
            assert_eq!(state(&router).await, after, "{name}");
        }
        let set = put(
            &router,
            slot,
            "action",
            "Action=Regain.Mount.SetHome&Parameters=",
        )
        .await;
        if matches!(vendor, "ioptron" | "skywatcher") {
            assert_eq!(set["ErrorNumber"], 0, "{name}: {set}");
            assert_eq!(value(&router, slot, "athome").await, true, "{name}");
            assert_eq!(state(&router).await, "assumed", "{name}");
        } else {
            assert_eq!(set["ErrorNumber"], 0x40C, "{name}: {set}");
        }
        ok(
            &router,
            slot,
            "action",
            "Action=Regain.Mount.ConfirmPosition&Parameters=",
        )
        .await;
        assert_eq!(
            state(&router).await,
            if absolute { "known" } else { "assumed" },
            "{name}"
        );

        // Unsupported members say so; malformed requests are refused by syntax.
        assert_eq!(
            put(&router, slot, "moveaxis", "Axis=0&Rate=1").await["ErrorNumber"],
            0x400
        );
        let (status, _) = call(
            &router,
            Request::put(format!("/api/v1/telescope/{slot}/slewtocoordinates"))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("RightAscension=1"))
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(
            &router,
            Request::get(format!("/api/v1/telescope/{slot}/warpdrive"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        ok(&router, slot, "connected", "Connected=false").await;
        assert_eq!(value(&router, slot, "connected").await, false);
    }
    let (status, _) = call(
        &router,
        Request::get("/api/v1/telescope/9/name")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "unknown slot");
    server.shutdown().await;
}
