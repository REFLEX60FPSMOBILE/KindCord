//! Tests of the Unix datagram input bridge used by `kindcord-inject`.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use kindcord_core::input;
use kindcord_proxy::inject::start_input_bridge;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The Shift state is process-wide, so the bridge tests run one at a time.
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_socket(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "kindcord-bridge-{tag}-{}-{}.sock",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

async fn wait_for(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridge_forwards_shift_reports_and_state_expires() {
    let _guard = TEST_LOCK.lock().await;
    input::clear_shift();
    let path = temp_socket("shift");
    let _ = std::fs::remove_file(&path);
    let bridge = start_input_bridge(&path).unwrap();
    assert_eq!(bridge.path(), path.as_path());
    assert!(path.exists());
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "socket must only be accessible by the user");

    let sender = UnixDatagram::unbound().unwrap();
    // Unknown lines and other plugins' state are ignored.
    sender.send_to(b"BOGUS 1\n", &path).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!input::shift_held());

    sender.send_to(b"SHIFT 1\n", &path).unwrap();
    assert!(
        wait_for(|| input::shift_held(), Duration::from_secs(1)).await,
        "SHIFT 1 must set the Shift state"
    );

    sender.send_to(b"SHIFT 0\n", &path).unwrap();
    assert!(
        wait_for(|| !input::shift_held(), Duration::from_secs(1)).await,
        "SHIFT 0 must release the Shift state"
    );

    // A single old report without heartbeat expires (freshness window).
    sender.send_to(b"SHIFT 1\n", &path).unwrap();
    assert!(wait_for(|| input::shift_held(), Duration::from_secs(1)).await);
    tokio::time::sleep(Duration::from_millis(1_700)).await;
    assert!(
        !input::shift_held(),
        "stale Shift state must count as released"
    );

    bridge.shutdown().await;
    assert!(!path.exists(), "shutdown must remove the socket file");
    input::clear_shift();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_bridge_on_same_path_fails_and_leaves_first_alive() {
    let _guard = TEST_LOCK.lock().await;
    input::clear_shift();
    let path = temp_socket("busy");
    let _ = std::fs::remove_file(&path);
    let first = start_input_bridge(&path).unwrap();
    // While the first bridge runs, binding the same path must fail: the existing
    // socket belongs to a live instance.
    let second = start_input_bridge(&path);
    assert!(second.is_err(), "binding an active socket path must fail");
    // The failed attempt must not have removed the first bridge's socket.
    let sender = UnixDatagram::unbound().unwrap();
    sender.send_to(b"SHIFT 1\n", &path).unwrap();
    assert!(wait_for(|| input::shift_held(), Duration::from_secs(1)).await);
    first.shutdown().await;
    assert!(!path.exists());
    input::clear_shift();
}
