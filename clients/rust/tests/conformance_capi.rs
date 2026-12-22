//! Runs the conformance cases through the C API (`emfor_lookup` and friends,
//! called as `extern "C"` functions), and checks the C status mapping.
#![cfg(all(feature = "capi", feature = "testing"))]

mod support;

use std::ffi::{CStr, CString, c_char};
use std::ptr;

use emfor_client::capi::{
    EMFOR_ADDR_MAX, emfor_last_error, emfor_lookup, emfor_status, emfor_status_name,
};
use emfor_client::testing::use_store;
use serde_json::{Value, json};
use support::{case_max_staleness, check, data, write_case_store};

fn cstr(p: *const c_char) -> String {
    // SAFETY: the C API returns valid NUL-terminated strings.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string()
}

/// Call `emfor_lookup` with a buffer of `len` bytes filled with `'#'`.
fn c_lookup(name: Option<&str>, key: Option<&str>, len: usize) -> (emfor_status, Vec<u8>) {
    let name = name.map(|n| CString::new(n).unwrap());
    let key = key.map(|k| CString::new(k).unwrap());
    let mut out = vec![b'#'; len];
    // SAFETY: valid C strings or NULL; `out` holds `len` bytes.
    let st = unsafe {
        emfor_lookup(
            name.as_ref().map_or(ptr::null(), |n| n.as_ptr()),
            key.as_ref().map_or(ptr::null(), |k| k.as_ptr()),
            out.as_mut_ptr() as *mut c_char,
            len,
        )
    };
    (st, out)
}

/// Lookup through the C API, shaped for [`check`].
fn call(name: &str, key: Option<&str>) -> Result<String, (String, String)> {
    let (st, out) = c_lookup(Some(name), key, EMFOR_ADDR_MAX);
    if st == emfor_status::EMFOR_OK {
        let n = out.iter().position(|&b| b == 0).expect("NUL-terminated");
        Ok(String::from_utf8(out[..n].to_vec()).unwrap())
    } else {
        Err((cstr(emfor_status_name(st as i32)), cstr(emfor_last_error())))
    }
}

// One test function: the C API uses the process's single client, so the
// cases run one after another, each pointing it at its own store.
// spectra-scenario: client-lookup / C status values
// spectra-scenario: client-lookup / C status values / C status mapping
// spectra-scenario: client-lookup / Client passes the shared cases
// spectra-scenario: client-lookup / Truncated store fails instead of crashing
#[test]
fn conformance_and_status_mapping_through_the_c_api() {
    let dir = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();

    let cases = data("cases.json");
    let cases = cases.as_array().unwrap();
    for (i, case) in cases.iter().enumerate() {
        let path = dir.path().join(format!("case-{i}.mdb"));
        write_case_store(case, &path);
        use_store(&path, &case_max_staleness(case));
        let name = case["case"].as_str().unwrap();
        for l in case["lookups"].as_array().unwrap() {
            let key = l.get("affinity_key").and_then(Value::as_str);
            let svc = l["name"].as_str().unwrap();
            failures.extend(check(name, l, || call(svc, key)));
        }
    }

    // Sticky pick vectors, as lookups of a sticky service.
    let v = data("sticky-v1.json");
    let picks = v["picks"].as_array().unwrap();
    for (i, p) in picks.iter().enumerate() {
        let backends: Vec<Value> = p["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| {
                let id = id.as_str().unwrap();
                let (ip, port) = id.rsplit_once(':').unwrap();
                json!({"id": id, "ip": ip, "port": port.parse::<u16>().unwrap(),
                       "state": "healthy", "checked_at": 1, "reason": null})
            })
            .collect();
        let store = json!({"schema_version": "1", "heartbeat": "fresh", "services": [
            {"name": "s.svc.emfor", "on_all_down": "closed", "balance": "sticky",
             "all_down": false, "backends": backends}]});
        let path = dir.path().join(format!("pick-{i}.mdb"));
        emfor_fixture::write_store(&store, 3000, emfor_fixture::now_ms(), &path).unwrap();
        use_store(&path, "3s");
        let lookup =
            json!({"name": "s.svc.emfor", "affinity_key": p["key"], "expect": p["expect"]});
        failures.extend(check("sticky pick", &lookup, || {
            call("s.svc.emfor", p["key"].as_str())
        }));
    }

    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(cases.len() >= 30 && picks.len() >= 4);

    // Spec example "C status mapping": every row, through the C API.
    let path = dir.path().join("mapping.mdb");
    support::write_store(&path);
    use_store(&path, "3s");
    let (st, out) = c_lookup(Some("api.svc.emfor"), None, EMFOR_ADDR_MAX);
    assert_eq!(st, emfor_status::EMFOR_OK);
    assert!(
        support::API
            .iter()
            .any(|a| out.starts_with(a.as_bytes()) && out[a.len()] == 0)
    );
    for (status, want) in [
        (emfor_status::EMFOR_OK, "OK"),
        (emfor_status::EMFOR_UNAVAILABLE, "UNAVAILABLE"),
        (emfor_status::EMFOR_INCOMPATIBLE, "INCOMPATIBLE"),
        (emfor_status::EMFOR_NOT_FOUND, "NOT_FOUND"),
        (emfor_status::EMFOR_ALL_DOWN, "ALL_DOWN"),
        (emfor_status::EMFOR_INVALID_ARGUMENT, "INVALID_ARGUMENT"),
    ] {
        assert_eq!(cstr(emfor_status_name(status as i32)), want);
    }
    assert_eq!(cstr(emfor_status_name(99)), "UNKNOWN");
    assert_eq!(cstr(emfor_status_name(-1)), "UNKNOWN");

    assert_eq!(
        c_lookup(Some("nope.svc.emfor"), None, EMFOR_ADDR_MAX).0,
        emfor_status::EMFOR_NOT_FOUND
    );

    // NULL name.
    let (st, out) = c_lookup(None, None, EMFOR_ADDR_MAX);
    assert_eq!(st, emfor_status::EMFOR_INVALID_ARGUMENT);
    assert!(cstr(emfor_last_error()).contains("name is NULL"));
    assert!(out.iter().all(|&b| b == b'#'), "out unchanged on failure");

    // An 8-byte buffer for a 14-byte address: rejected, `out` untouched, and
    // the round-robin counter does not advance.
    let (st, first) = c_lookup(Some("api.svc.emfor"), None, 15);
    assert_eq!(st, emfor_status::EMFOR_OK);
    let (st, out) = c_lookup(Some("api.svc.emfor"), None, 8);
    assert_eq!(st, emfor_status::EMFOR_INVALID_ARGUMENT);
    assert!(
        cstr(emfor_last_error()).contains("needs 15 bytes"),
        "{}",
        cstr(emfor_last_error())
    );
    assert!(out.iter().all(|&b| b == b'#'));
    // Exactly long enough (address plus NUL) succeeds, gets the next backend
    // in rotation (proving the failed call did not advance it), and clears the
    // last error.
    let (st, second) = c_lookup(Some("api.svc.emfor"), None, 15);
    assert_eq!(st, emfor_status::EMFOR_OK);
    assert_ne!(first, second, "too-small out_len must not advance rotation");
    assert_eq!(cstr(emfor_last_error()), "");

    // Threads that look up at the same time each take one step of the
    // rotation, whatever calls with a small buffer run between them.
    let picks: Vec<Vec<u8>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    (0..500)
                        .map(|_| {
                            c_lookup(Some("api.svc.emfor"), None, 8);
                            let (st, out) = c_lookup(Some("api.svc.emfor"), None, 15);
                            assert_eq!(st, emfor_status::EMFOR_OK);
                            out
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect()
    });
    let mut counts = std::collections::HashMap::new();
    for pick in &picks {
        *counts.entry(pick).or_insert(0usize) += 1;
    }
    assert!(counts.len() > 1, "{counts:?}");
    let (min, max) = (counts.values().min(), counts.values().max());
    assert!(max.unwrap() - min.unwrap() <= 1, "{counts:?}");

    // Zero-length buffer is rejected before lookup.
    let (st, out) = c_lookup(Some("api.svc.emfor"), None, 0);
    assert_eq!(st, emfor_status::EMFOR_INVALID_ARGUMENT);
    assert!(cstr(emfor_last_error()).contains("out_len is 0"));
    assert!(out.is_empty());

    // Stored backend address containing an interior NUL byte is rejected with
    // EMFOR_INCOMPATIBLE and leaves `out` untouched.
    let nul_store = json!({
        "schema_version": "1",
        "heartbeat": "fresh",
        "services": [{
            "name": "nul.svc.emfor",
            "on_all_down": "closed",
            "balance": "round-robin",
            "all_down": false,
            "backends": [{
                "id": "10.0.0.1\0x:8080",
                "ip": "10.0.0.1",
                "port": 8080,
                "state": "healthy",
                "checked_at": 1,
                "reason": null
            }]
        }]
    });
    let path = dir.path().join("nul.mdb");
    emfor_fixture::write_store(&nul_store, 3000, emfor_fixture::now_ms(), &path).unwrap();
    use_store(&path, "3s");
    let (st, out) = c_lookup(Some("nul.svc.emfor"), None, EMFOR_ADDR_MAX);
    assert_eq!(st, emfor_status::EMFOR_INCOMPATIBLE);
    assert!(
        cstr(emfor_last_error()).contains("NUL byte"),
        "{}",
        cstr(emfor_last_error())
    );
    assert!(out.iter().all(|&b| b == b'#'));
    let path = dir.path().join("mapping.mdb");
    use_store(&path, "3s");

    // NULL out.
    let name = CString::new("api.svc.emfor").unwrap();
    // SAFETY: `out` NULL is the case under test.
    let st = unsafe { emfor_lookup(name.as_ptr(), ptr::null(), ptr::null_mut(), 64) };
    assert_eq!(st, emfor_status::EMFOR_INVALID_ARGUMENT);

    // Not UTF-8.
    let bad = [0xffu8, 0];
    // SAFETY: NUL-terminated bytes.
    let st = unsafe {
        emfor_lookup(
            bad.as_ptr() as *const c_char,
            ptr::null(),
            ptr::null_mut(),
            0,
        )
    };
    assert_eq!(st, emfor_status::EMFOR_INVALID_ARGUMENT);
    assert!(cstr(emfor_last_error()).contains("UTF-8"));

    // The message is per thread: a failure here is not seen by another thread.
    let other = std::thread::spawn(|| cstr(emfor_last_error()))
        .join()
        .unwrap();
    assert_eq!(other, "");

    // Store cannot be opened, and schema version 3.
    use_store(dir.path().join("missing.mdb"), "3s");
    assert_eq!(
        c_lookup(Some("api.svc.emfor"), None, 64).0,
        emfor_status::EMFOR_UNAVAILABLE
    );
    let mut store = support::store_json();
    store["schema_version"] = json!("3");
    let path = dir.path().join("v3.mdb");
    emfor_fixture::write_store(&store, 3000, emfor_fixture::now_ms(), &path).unwrap();
    use_store(&path, "3s");
    assert_eq!(
        c_lookup(Some("api.svc.emfor"), None, 64).0,
        emfor_status::EMFOR_INCOMPATIBLE
    );

    // A store cut short by its last page, and a file that is not LMDB: the C
    // status is UNAVAILABLE and the message says why, as through the Rust API.
    let path = dir.path().join("short.mdb");
    emfor_fixture::write_store(&support::store_json(), 3000, emfor_fixture::now_ms(), &path)
        .unwrap();
    // LMDB's page size is the system's.
    // SAFETY: sysconf has no preconditions.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    assert!(len >= 3 * page, "a data page after the two meta pages");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - page)
        .unwrap();
    use_store(&path, "3s");
    assert_eq!(
        c_lookup(Some("api.svc.emfor"), None, 64).0,
        emfor_status::EMFOR_UNAVAILABLE
    );
    assert!(cstr(emfor_last_error()).contains("truncated"));
    let path = dir.path().join("garbage.mdb");
    std::fs::write(&path, vec![0x5a_u8; 4 * 16384]).unwrap();
    use_store(&path, "3s");
    assert_eq!(
        c_lookup(Some("api.svc.emfor"), None, 64).0,
        emfor_status::EMFOR_UNAVAILABLE
    );
    assert!(cstr(emfor_last_error()).contains("same emfor release"));

    // Closed service, all down.
    let mut store = support::store_json();
    for b in store["services"][0]["backends"].as_array_mut().unwrap() {
        b["state"] = json!("unhealthy");
    }
    store["services"][0]["all_down"] = json!(true);
    let path = dir.path().join("down.mdb");
    emfor_fixture::write_store(&store, 3000, emfor_fixture::now_ms(), &path).unwrap();
    use_store(&path, "3s");
    assert_eq!(
        c_lookup(Some("api.svc.emfor"), None, 64).0,
        emfor_status::EMFOR_ALL_DOWN
    );
}
