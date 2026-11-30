//! `http` checks of a daemon that has no system CA certificates, end to end:
//! `SSL_CERT_FILE` and `SSL_CERT_DIR` name nothing, which is what a host
//! without the `ca-certificates` package looks like to the daemon. Plain
//! `http` must work there; `https` with verification must say what is
//! missing.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;

use common::{Daemon, Reader, WAIT, listener, wait_within};
use emfor_format::HealthState;

/// A server that answers every request with `status` and an empty body.
fn server(status: &'static str) -> String {
    let (l, addr): (TcpListener, String) = listener();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut s) = conn else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                );
            });
        }
    });
    addr
}

fn service(name: &str, backend: &str, options: &str) -> String {
    format!(
        "[services.\"{name}\"]\ncheck = \"http\"\nbackends = [\"{backend}\"]\ninterval = \"1s\"\ntimeout = \"1s\"\nrise = 1\nfall = 1\njitter = \"0%\"\n\n[services.\"{name}\".check_options]\npath = \"/\"\n{options}\n"
    )
}

// spectra-scenario: health-checking / Plain http without CA certificates
// spectra-scenario: health-checking / https without CA certificates
#[test]
fn http_works_and_verified_https_names_the_missing_certificates() {
    let ok = server("200 OK");
    let unavailable = server("503 Service Unavailable");
    let tls = server("200 OK");
    let none = Path::new("/nonexistent-ca-certificates");
    let d = Daemon::spawn_with(
        |dir| {
            format!(
                "{}{}{}{}",
                common::store_header(dir),
                service("ok.svc.emfor", &ok, "scheme = \"http\"\n"),
                service("busy.svc.emfor", &unavailable, "scheme = \"http\"\n"),
                service("tls.svc.emfor", &tls, "scheme = \"https\"\n"),
            )
        },
        &[("SSL_CERT_FILE", none), ("SSL_CERT_DIR", none)],
    );
    d.wait_log("emfor started");
    let r = Reader::open(&d.store());
    wait_within("every backend has a result", WAIT, || {
        ["ok", "busy", "tls"].iter().all(|n| {
            r.backend(&format!("{n}.svc.emfor"))
                .is_some_and(|b| b.checked_at.is_some())
        })
    });
    let ok = r.backend("ok.svc.emfor").unwrap();
    assert_eq!(ok.state, HealthState::Healthy, "{:?}", ok.reason);
    let busy = r.backend("busy.svc.emfor").unwrap();
    assert_eq!(busy.state, HealthState::Unhealthy);
    assert!(
        busy.reason.as_deref().is_some_and(|m| m.contains("503")),
        "{:?}",
        busy.reason
    );
    // Not on macOS: certificates are verified with the keychain there, which
    // these variables do not hide, so the daemon is not without CA
    // certificates and the check fails for another reason.
    if !cfg!(target_os = "macos") {
        let tls = r.backend("tls.svc.emfor").unwrap();
        let reason = tls.reason.unwrap_or_default();
        assert!(reason.contains("system CA certificates"), "{reason}");
        assert!(reason.contains("tls_verify = false"), "{reason}");
    }
    let (code, log) = d.stop();
    assert_eq!(code, 0, "{log}");
}

/// A TLS server whose certificate is for `ca.test`, run on its own thread
/// and runtime; returns its address and the PEM of the CA that signed it.
fn https_server() -> (String, String) {
    let pki = emfor_tls::testing::pki("ca.test");
    let (tx, rx) = std::sync::mpsc::channel();
    let config = pki.server_config.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let addr = emfor_tls::testing::https_server(config).await;
            tx.send(addr.to_string()).unwrap();
            std::future::pending::<()>().await;
        });
    });
    (rx.recv().unwrap(), pki.ca_pem)
}

// spectra-scenario: health-checking / Private CA through ca_file
#[test]
fn ca_file_makes_verified_https_work_without_system_ca_certificates() {
    let (addr, ca_pem) = https_server();
    let none = Path::new("/nonexistent-ca-certificates");
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("private-ca.pem");
    std::fs::write(&ca, ca_pem).unwrap();
    let d = Daemon::spawn_with(
        |dir| {
            format!(
                "{}{}",
                common::store_header(dir),
                service(
                    "private.svc.emfor",
                    &addr,
                    &format!(
                        "scheme = \"https\"\nhost_header = \"ca.test\"\nca_file = \"{}\"\n",
                        ca.display()
                    ),
                ),
            )
        },
        &[("SSL_CERT_FILE", none), ("SSL_CERT_DIR", none)],
    );
    d.wait_log("emfor started");
    let r = Reader::open(&d.store());
    wait_within("the backend has a result", WAIT, || {
        r.backend("private.svc.emfor")
            .is_some_and(|b| b.checked_at.is_some())
    });
    let b = r.backend("private.svc.emfor").unwrap();
    assert_eq!(b.state, HealthState::Healthy, "{:?}", b.reason);
    let (code, log) = d.stop();
    assert_eq!(code, 0, "{log}");
}
