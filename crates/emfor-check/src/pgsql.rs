//! The `pgsql` plugin: log in, `SELECT 1`, and with `role = "primary"`
//! check that the server is not in recovery (a standby); with
//! `role = "replica"` check that it is a standby receiving WAL and, with
//! `max_lag`, how far its replay is behind.

use std::error::Error as _;
use std::io;

use emfor_plugin::{CheckOutcome, CheckRequest};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, Error, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::net::{self, io_failure};
use crate::options::{Role, Settings, nul_free, read_password};
use crate::replica::lag_outcome;

/// Recovery state, WAL receiver and replay lag in one query, so that the
/// three values come from the same moment. The lag is 0 when all received
/// WAL has been replayed: an idle primary would otherwise make it grow.
const REPLICA_QUERY: &str = "SELECT pg_is_in_recovery(), \
     EXISTS (SELECT 1 FROM pg_stat_wal_receiver), \
     CASE WHEN pg_last_wal_receive_lsn() = pg_last_wal_replay_lsn() THEN 0 \
     ELSE EXTRACT(EPOCH FROM now() - pg_last_xact_replay_timestamp()) END::float8";

/// Which step failed, for the reason prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Login,
    Query,
}

/// Check one PostgreSQL backend with validated settings.
pub async fn check(req: &CheckRequest, settings: &Settings) -> CheckOutcome {
    let mut config = Config::new();
    config
        .hostaddr(req.ip)
        .port(req.port)
        .application_name("emfor-check")
        .connect_timeout(req.timeout);
    if let Some(user) = &settings.user {
        config.user(user);
    }
    if let Some(db) = &settings.database {
        config.dbname(db);
    }
    if let Some(path) = &settings.password_file {
        // PostgreSQL cannot store a password holding a NUL, and the driver
        // refuses to send one; validation checked the file, which can
        // have changed since.
        match read_password(path) {
            Ok(p) => match nul_free(&p) {
                Ok(()) => {
                    config.password(p);
                }
                Err(message) => return CheckOutcome::Error(format!("password_file: {message}")),
            },
            Err(reason) => return CheckOutcome::Error(reason),
        }
    }

    let connected = match &settings.tls {
        Some(tls) => {
            // TLS name and SNI come from `host`; the address from `hostaddr`.
            config
                .host(
                    tls.server_name
                        .clone()
                        .unwrap_or_else(|| req.ip.to_string()),
                )
                .ssl_mode(SslMode::Require);
            let client_config =
                match net::client_config_with_client(tls, settings.client_certificate.as_ref()) {
                    Ok(c) => c,
                    Err(outcome) => return outcome,
                };
            let connector = MakeRustlsConnect::new((*client_config).clone());
            config
                .connect(connector)
                .await
                .map(|(client, conn)| (client, tokio::spawn(conn)))
        }
        None => {
            config.host(req.ip.to_string()).ssl_mode(SslMode::Disable);
            config
                .connect(NoTls)
                .await
                .map(|(client, conn)| (client, tokio::spawn(conn)))
        }
    };
    let (client, connection) = match connected {
        Ok(c) => c,
        Err(e) => return failure(Step::Login, &e),
    };
    let outcome = session(&client, settings).await;
    // Dropping the client makes the connection task send Terminate and
    // close; wait briefly so the connection is closed before answering.
    drop(client);
    let _ = tokio::time::timeout(CLOSE_WAIT, connection).await;
    outcome
}

/// How long a check waits for the connection to close before answering.
const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

async fn session(client: &Client, settings: &Settings) -> CheckOutcome {
    match client.query_one("SELECT 1", &[]).await {
        Ok(row) => match row.try_get::<_, i32>(0) {
            Ok(1) => {}
            Ok(n) => return CheckOutcome::Down(format!("query: SELECT 1 answered {n}")),
            Err(e) => return failure(Step::Query, &e),
        },
        Err(e) => return failure(Step::Query, &e),
    }
    match settings.role {
        Some(Role::Primary) => {}
        Some(Role::Replica) => return replica(client, settings.max_lag).await,
        Some(Role::Master) | None => return CheckOutcome::Up,
    }
    match client.query_one("SELECT pg_is_in_recovery()", &[]).await {
        Ok(row) => match row.try_get::<_, bool>(0) {
            Ok(false) => CheckOutcome::Up,
            Ok(true) => CheckOutcome::Down("role is standby, want primary".into()),
            Err(e) => failure(Step::Query, &e),
        },
        Err(e) => failure(Step::Query, &e),
    }
}

/// Check a standby with [`REPLICA_QUERY`].
async fn replica(client: &Client, max_lag: Option<u64>) -> CheckOutcome {
    let row = match client.query_one(REPLICA_QUERY, &[]).await {
        Ok(row) => row,
        Err(e) => return failure(Step::Query, &e),
    };
    let status = (|| {
        Ok::<_, Error>(ReplicaStatus {
            in_recovery: row.try_get(0)?,
            receiving: row.try_get(1)?,
            lag: row.try_get(2)?,
        })
    })();
    match status {
        Ok(status) => replica_outcome(&status, max_lag),
        Err(e) => failure(Step::Query, &e),
    }
}

/// What [`REPLICA_QUERY`] returns.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ReplicaStatus {
    in_recovery: bool,
    /// `pg_stat_wal_receiver` has a row.
    receiving: bool,
    /// Replay lag in seconds; `None` when it cannot be told.
    lag: Option<f64>,
}

fn replica_outcome(status: &ReplicaStatus, max_lag: Option<u64>) -> CheckOutcome {
    if !status.in_recovery {
        return CheckOutcome::Down("role is primary, want replica".into());
    }
    if !status.receiving {
        return CheckOutcome::Down("replication: no WAL receiver".into());
    }
    match max_lag {
        Some(max_lag) => lag_outcome(status.lag, max_lag),
        None => CheckOutcome::Up,
    }
}

/// Sort a driver error into a check outcome.
///
/// tokio-postgres keeps its error kinds private; the kind is the error's
/// text and the detail is its source.
fn failure(step: Step, e: &Error) -> CheckOutcome {
    let prefix = match step {
        Step::Login => "auth: ",
        Step::Query => "query: ",
    };
    if let Some(db) = e.as_db_error() {
        return CheckOutcome::Down(format!("{prefix}{}: {}", db.code().code(), db.message()));
    }
    let kind = e.to_string();
    let detail = e.source().map(|s| s.to_string());
    let text = match &detail {
        Some(d) => format!("{kind}: {d}"),
        None => kind.clone(),
    };
    if let Some(io) = e.source().and_then(|s| s.downcast_ref::<io::Error>()) {
        let io_prefix = match (step, kind.as_str()) {
            (_, "error performing TLS handshake") => "tls: ",
            (Step::Login, _) => "connect: ",
            (Step::Query, _) => "query: ",
        };
        return io_failure(io_prefix, io);
    }
    match kind.as_str() {
        "error performing TLS handshake" => {
            CheckOutcome::Down(format!("tls: {}", detail.unwrap_or(kind)))
        }
        "timeout waiting for server" => CheckOutcome::Down("timeout".into()),
        _ => CheckOutcome::Down(format!("{prefix}{text}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::TlsSettings;
    use std::net::SocketAddr;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const SSL_REQUEST: i32 = 80877103;

    // spectra-scenario: database-checks / Streaming standby
    // spectra-scenario: database-checks / Streaming standby / pgsql replica status
    #[test]
    fn pgsql_replica_status_table() {
        let st = |in_recovery, receiving, lag| ReplicaStatus {
            in_recovery,
            receiving,
            lag,
        };
        let down = |r: &str| CheckOutcome::Down(r.into());
        let rows = [
            (
                None,
                st(false, false, None),
                down("role is primary, want replica"),
            ),
            (
                None,
                st(true, false, Some(0.0)),
                down("replication: no WAL receiver"),
            ),
            (None, st(true, true, Some(500.0)), CheckOutcome::Up),
            (Some(30), st(true, true, Some(0.0)), CheckOutcome::Up),
            (Some(30), st(true, true, Some(30.9)), CheckOutcome::Up),
            (
                Some(30),
                st(true, true, Some(31.0)),
                down("replication: 31s behind, max 30s"),
            ),
            (
                Some(30),
                st(true, true, None),
                down("replication: lag unknown"),
            ),
        ];
        for (max_lag, status, want) in rows {
            assert_eq!(
                replica_outcome(&status, max_lag),
                want,
                "{max_lag:?} {status:?}"
            );
        }
    }

    /// A fake server that refuses TLS (answers `N` to SSLRequest) and then
    /// rejects the login with SQLSTATE 28P01.
    async fn fake_pg() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    loop {
                        let Ok(len) = s.read_i32().await else { return };
                        let mut body = vec![0u8; len as usize - 4];
                        if s.read_exact(&mut body).await.is_err() {
                            return;
                        }
                        if len == 8
                            && i32::from_be_bytes(body[..4].try_into().unwrap()) == SSL_REQUEST
                        {
                            let _ = s.write_all(b"N").await;
                            continue;
                        }
                        let mut fields = Vec::new();
                        for (t, v) in [
                            (b'S', "FATAL"),
                            (b'V', "FATAL"),
                            (b'C', "28P01"),
                            (b'M', "password authentication failed for user \"emfor\""),
                        ] {
                            fields.push(t);
                            fields.extend_from_slice(v.as_bytes());
                            fields.push(0);
                        }
                        fields.push(0);
                        let mut msg = vec![b'E'];
                        msg.extend_from_slice(&((fields.len() + 4) as i32).to_be_bytes());
                        msg.extend_from_slice(&fields);
                        let _ = s.write_all(&msg).await;
                        return;
                    }
                });
            }
        });
        addr
    }

    fn req(addr: SocketAddr) -> CheckRequest {
        CheckRequest {
            service: "db".into(),
            ip: addr.ip(),
            port: addr.port(),
            options: Default::default(),
            timeout: Duration::from_secs(1),
        }
    }

    fn settings(tls: Option<TlsSettings>) -> Settings {
        Settings {
            user: Some("emfor".into()),
            database: Some("app".into()),
            tls,
            ..Settings::default()
        }
    }

    #[tokio::test]
    async fn rejected_login_is_auth() {
        let addr = fake_pg().await;
        assert_eq!(
            check(&req(addr), &settings(None)).await,
            CheckOutcome::Down(
                "auth: 28P01: password authentication failed for user \"emfor\"".into()
            )
        );
    }

    /// A password file that gained a NUL after validation fails the check
    /// as a configuration error, before connecting.
    // spectra-scenario: database-checks / PostgreSQL password file gains a NUL after validation
    #[tokio::test]
    async fn password_with_nul_is_error() {
        let addr = fake_pg().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pg.pass");
        std::fs::write(&path, b"s3\0cret\n").unwrap();
        let settings = Settings {
            password_file: Some(path),
            ..settings(None)
        };
        assert_eq!(
            check(&req(addr), &settings).await,
            CheckOutcome::Error("password_file: password must not contain NUL".into())
        );
    }

    // spectra-scenario: database-checks / Server without TLS
    #[tokio::test]
    async fn tls_to_a_server_without_tls_is_down() {
        let addr = fake_pg().await;
        let tls = TlsSettings {
            verify: false,
            server_name: None,
            ca_file: None,
        };
        match check(&req(addr), &settings(Some(tls))).await {
            CheckOutcome::Down(r) => assert!(r.starts_with("tls: "), "{r}"),
            other => panic!("expected down, got {other:?}"),
        }
    }

    // spectra-scenario: database-checks / Backend stopped
    #[tokio::test]
    async fn nothing_listening_is_connect() {
        let addr = emfor_fixture::refused_addr();
        let outcome = check(&req(addr), &settings(None)).await;
        match outcome {
            CheckOutcome::Down(r) => assert!(r.starts_with("connect: "), "{r}"),
            other => panic!("expected down, got {other:?}"),
        }
    }
}
