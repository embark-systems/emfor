//! Spec example "EMFOR_MAX_STALENESS parsing", row `unset → 3000 ms`: with the
//! variable unset, a heartbeat 2.5s old is fresh and one over 3s old is stale.
mod support;

use emfor_client::{ErrorCode, lookup};

// spectra-scenario: client-lookup / Staleness values
// spectra-scenario: client-lookup / Staleness values / EMFOR_MAX_STALENESS parsing
#[test]
fn unset_staleness_is_three_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let path = support::tempdir_path(&dir);
    // The service is `closed`, so a stale store gives ALL_DOWN.
    let written = emfor_fixture::now_ms();
    emfor_fixture::write_store(&support::store_json(), 3000, written, &path).unwrap();
    support::set_env(&path, None);
    // Sleep until the heartbeat is `age` ms old.
    let wait_until = |age: u64| {
        let left = (written + age).saturating_sub(emfor_fixture::now_ms());
        std::thread::sleep(std::time::Duration::from_millis(left));
    };
    // The first lookup opens the store. On a busy machine writing and opening
    // it can take long, so both happen before the heartbeat is 2.5 s old.
    lookup("api.svc.emfor", None).unwrap();
    wait_until(2500);
    let fresh = lookup("api.svc.emfor", None);
    let age = emfor_fixture::now_ms() - written;
    assert!(age < 3000, "too slow to test the fresh side: {age} ms");
    assert!(support::API.contains(&fresh.unwrap().as_str()));
    wait_until(3200);
    let e = lookup("api.svc.emfor", None).unwrap_err();
    assert_eq!(e.code, ErrorCode::AllDown, "{e}");
}
