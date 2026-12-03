// reads never block on a probe: cache-backed, a dead host fails fast then backs off

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use roomctl::config::Config;
use roomctl::engine::Engine;

fn cfg(url: &str) -> Config {
    let mut c = Config::default();
    c.sensors.lhm_url = url.to_string();
    c
}

// 192.0.2.1 is TEST-NET, nothing answers, so the connect timeout is the path tested
#[test]
fn dead_host_fails_fast_then_backs_off() {
    let engine = Engine::new(cfg("http://192.0.2.1:8085"));

    let start = Instant::now();
    engine.poll(true);
    assert!(start.elapsed() < Duration::from_secs(4), "first attempt must fail fast");

    let start = Instant::now();
    engine.poll(true);
    assert!(start.elapsed() < Duration::from_secs(3), "backoff path, no network");

    let j = engine.monitor_json();
    assert!(j.contains("offline"), "offline state kept between retries");
}

#[test]
fn read_while_polling_returns_cache() {
    let engine = Arc::new(Engine::new(cfg("http://192.0.2.1:8085")));
    engine.set_monitoring(true);
    let e = engine.clone();
    let poller = thread::spawn(move || e.poll(true));

    // wait briefly so fast probes (sysinfo) publish while lhm is still timing out
    thread::sleep(Duration::from_millis(250));
    let start = Instant::now();
    let j = engine.monitor_json();
    assert!(start.elapsed() < Duration::from_millis(200), "read must not wait on the poll");
    assert!(j.contains("sys.load"), "fast probes must be cached before lhm times out");

    poller.join().unwrap();
    let j = engine.monitor_json();
    assert!(j.contains("offline"));
}
