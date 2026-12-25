//! `check_options` shared by the redis, mysql, pgsql and ldap plugins, and
//! small option helpers the network plugins use too.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use emfor_plugin::{OptionError, Options};
use serde_json::Value;

use crate::Kind;

/// Options every plugin accepts (`role` and `max_lag` are not ldap's).
const COMMON: &[&str] = &[
    "user",
    "password_file",
    "role",
    "max_lag",
    "tls",
    "tls_verify",
    "server_name",
    "ca_file",
    "tls_cert_file",
    "tls_key_file",
];

/// The largest `max_lag`, in seconds (one day).
const MAX_LAG_LIMIT: u64 = 86_400;

/// Role a backend has to have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// redis `master`.
    Master,
    /// A replica that is replicating: redis (`ROLE` says `slave`), a mysql
    /// replica or a pgsql standby.
    Replica,
    /// mysql or pgsql primary (writable, not in recovery).
    Primary,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Master => "master",
            Role::Replica => "replica",
            Role::Primary => "primary",
        }
    }
}

/// TLS settings; present only with `tls = true` (or, for ldap,
/// `starttls = true`).
pub use emfor_tls::{ClientCertificate, TlsSettings};

/// Validated `check_options`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    pub user: Option<String>,
    pub password_file: Option<PathBuf>,
    pub role: Option<Role>,
    /// Seconds a replica may lag; set only with `role = "replica"`.
    pub max_lag: Option<u64>,
    pub tls: Option<TlsSettings>,
    /// Optional mutual-TLS client certificate; present only when `tls` is set.
    pub client_certificate: Option<ClientCertificate>,
    /// ldap: upgrade a plaintext connection with StartTLS (`tls` then holds
    /// the TLS settings).
    pub starttls: bool,
    pub database: Option<String>,
}

/// Parse and validate a service's `check_options` for one plugin, as the
/// daemon's `validate` request asks.
///
/// Reads `password_file` and `ca_file` to check that they are usable.
pub fn parse(kind: Kind, options: &Options) -> Result<Settings, Vec<OptionError>> {
    parse_with(kind, options, true)
}

/// Turn options that already passed [`parse`] into settings for one check,
/// without reading any file: the check reads `password_file` and `ca_file`
/// itself and reports an unreadable file with its own reason.
pub fn settings(kind: Kind, options: &Options) -> Result<Settings, Vec<OptionError>> {
    parse_with(kind, options, false)
}

fn parse_with(
    kind: Kind,
    options: &Options,
    read_files: bool,
) -> Result<Settings, Vec<OptionError>> {
    let mut errors = Vec::new();
    for key in options.keys() {
        let ldap_only_lacks = key == "role" || key == "max_lag";
        let known = (COMMON.contains(&key.as_str()) && !(kind == Kind::Ldap && ldap_only_lacks))
            || (kind == Kind::Pgsql && key == "database")
            || (kind == Kind::Ldap && key == "starttls");
        if !known {
            errors.push(OptionError::new(key, "unknown key"));
        }
    }

    let user = non_empty_string(options, "user", &mut errors);
    let database = if kind == Kind::Pgsql {
        non_empty_string(options, "database", &mut errors)
    } else {
        None
    };
    let required: &[(&str, &Option<String>)] = match kind {
        // The network plugins have their own options and never get here.
        Kind::Redis
        | Kind::Ldap
        | Kind::Dns
        | Kind::Radius
        | Kind::Sip
        | Kind::Diameter
        | Kind::Smtp
        | Kind::Amqp
        | Kind::Mongodb
        | Kind::Grpc
        | Kind::Quic => &[],
        Kind::Mysql => &[("user", &user)],
        Kind::Pgsql => &[("user", &user), ("database", &database)],
    };
    for (key, value) in required {
        if value.is_none() && !options.contains_key(*key) {
            errors.push(OptionError::new(*key, "missing required key"));
        }
    }
    // mysql and pgsql send these as NUL-terminated strings: the PostgreSQL
    // driver refuses one with a NUL inside, and MySQL would read the name
    // only up to it.
    if matches!(kind, Kind::Mysql | Kind::Pgsql) {
        for (key, value) in [("user", &user), ("database", &database)] {
            if value.as_deref().is_some_and(|s| s.contains('\0')) {
                errors.push(OptionError::new(key, "must not contain NUL"));
            }
        }
    }

    let check_password: fn(&Path) -> Result<(), String> = match kind {
        Kind::Pgsql => check_nul_free_password_file,
        _ => check_password_file,
    };
    let password_file = match options.get("password_file") {
        None => None,
        Some(Value::String(p)) => match check_file(Path::new(p), read_files, check_password) {
            Ok(()) => Some(PathBuf::from(p)),
            Err(message) => {
                errors.push(OptionError::new("password_file", message));
                None
            }
        },
        Some(_) => {
            errors.push(OptionError::new("password_file", "must be a string"));
            None
        }
    };
    if kind == Kind::Redis && user.is_some() && !options.contains_key("password_file") {
        errors.push(OptionError::new("user", "requires password_file"));
    }
    // An ldap bind with a DN and no password is an "unauthenticated bind",
    // which servers often accept like an anonymous one.
    if kind == Kind::Ldap {
        if options.contains_key("user") && !options.contains_key("password_file") {
            errors.push(OptionError::new("user", "requires password_file"));
        }
        if options.contains_key("password_file") && !options.contains_key("user") {
            errors.push(OptionError::new("password_file", "requires user"));
        }
    }

    let role = match options.get("role") {
        // ldap has no role; the key was reported as unknown.
        None => None,
        Some(_) if kind == Kind::Ldap => None,
        Some(v) => {
            let role = match (kind, v.as_str()) {
                (Kind::Redis, Some("master")) => Some(Role::Master),
                (Kind::Redis, Some("replica")) => Some(Role::Replica),
                (Kind::Mysql | Kind::Pgsql, Some("primary")) => Some(Role::Primary),
                (Kind::Mysql | Kind::Pgsql, Some("replica")) => Some(Role::Replica),
                _ => None,
            };
            if role.is_none() {
                let message = match kind {
                    Kind::Redis => "must be one of master, replica",
                    Kind::Mysql | Kind::Pgsql => "must be one of primary, replica",
                    // ldap is skipped above; the network plugins never get here.
                    Kind::Ldap
                    | Kind::Dns
                    | Kind::Radius
                    | Kind::Sip
                    | Kind::Diameter
                    | Kind::Smtp
                    | Kind::Amqp
                    | Kind::Mongodb
                    | Kind::Grpc
                    | Kind::Quic => "unknown key",
                };
                errors.push(OptionError::new("role", message));
            }
            role
        }
    };

    let max_lag = match options.get("max_lag") {
        // ldap has no max_lag; the key was reported as unknown.
        None => None,
        Some(_) if kind == Kind::Ldap => None,
        Some(v) => match v.as_u64() {
            Some(n) if (1..=MAX_LAG_LIMIT).contains(&n) => {
                if role != Some(Role::Replica) {
                    errors.push(OptionError::new("max_lag", "requires role = \"replica\""));
                }
                Some(n)
            }
            _ => {
                errors.push(OptionError::new(
                    "max_lag",
                    format!("must be an integer from 1 to {MAX_LAG_LIMIT}"),
                ));
                None
            }
        },
    };

    let tls_on = boolean(options, "tls", false, &mut errors);
    let starttls = kind == Kind::Ldap && boolean(options, "starttls", false, &mut errors);
    if tls_on && starttls {
        errors.push(OptionError::new("starttls", "conflicts with tls"));
    }
    let requires = if kind == Kind::Ldap {
        "requires tls = true or starttls = true"
    } else {
        "requires tls = true"
    };
    let tls = tls_settings(
        options,
        tls_on || starttls,
        requires,
        read_files,
        &mut errors,
    );
    let client_certificate = client_certificate(
        options,
        tls_on || starttls,
        requires,
        read_files,
        &mut errors,
    );

    if errors.is_empty() {
        Ok(Settings {
            user,
            password_file,
            role,
            max_lag,
            starttls,
            tls,
            client_certificate,
            database,
        })
    } else {
        Err(errors)
    }
}

/// `tls_cert_file` and `tls_key_file`: both or neither, only when TLS is on.
pub(crate) fn client_certificate(
    options: &Options,
    tls_on: bool,
    requires: &str,
    read_files: bool,
    errors: &mut Vec<OptionError>,
) -> Option<ClientCertificate> {
    let file =
        |key: &str, check: fn(&Path) -> Result<(), String>, errors: &mut Vec<OptionError>| {
            let path = Path::new(string(options, key, errors)?);
            match check_file(path, read_files, check) {
                Ok(()) => Some(path.to_path_buf()),
                Err(message) => {
                    errors.push(OptionError::new(key, message));
                    None
                }
            }
        };
    let cert_file: Option<PathBuf> = file("tls_cert_file", emfor_tls::check_cert_file, errors);
    let key_file: Option<PathBuf> = file("tls_key_file", emfor_tls::check_key_file, errors);
    let has = |key: &str| options.contains_key(key);
    match (has("tls_cert_file"), has("tls_key_file")) {
        (true, false) => errors.push(OptionError::new("tls_cert_file", "requires tls_key_file")),
        (false, true) => errors.push(OptionError::new("tls_key_file", "requires tls_cert_file")),
        _ => {}
    }
    if !tls_on {
        for key in ["tls_cert_file", "tls_key_file"] {
            if has(key) {
                errors.push(OptionError::new(key, requires));
            }
        }
        return None;
    }
    let client = ClientCertificate {
        cert_file: cert_file?,
        key_file: key_file?,
    };
    if read_files && let Err(message) = emfor_tls::check_client_certificate(&client) {
        errors.push(OptionError::new("tls_key_file", message));
        return None;
    }
    Some(client)
}

pub(crate) fn non_empty_string(
    options: &Options,
    key: &str,
    errors: &mut Vec<OptionError>,
) -> Option<String> {
    match options.get(key) {
        None => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(_) => {
            errors.push(OptionError::new(key, "must be a non-empty string"));
            None
        }
    }
}

/// A string option: `None` when absent, or with the error `must be a
/// string` when it has another type.
pub(crate) fn string<'a>(
    options: &'a Options,
    key: &str,
    errors: &mut Vec<OptionError>,
) -> Option<&'a str> {
    match options.get(key) {
        None => None,
        Some(Value::String(s)) => Some(s),
        Some(_) => {
            errors.push(OptionError::new(key, "must be a string"));
            None
        }
    }
}

pub(crate) fn boolean(
    options: &Options,
    key: &str,
    default: bool,
    errors: &mut Vec<OptionError>,
) -> bool {
    match options.get(key) {
        None => default,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            errors.push(OptionError::new(key, "must be a boolean"));
            default
        }
    }
}

/// The `tls_verify`, `server_name` and `ca_file` options: settings when
/// `enabled` (TLS is on), and otherwise `None`, with the error `requires`
/// on each of these keys that is set.
pub(crate) fn tls_settings(
    options: &Options,
    enabled: bool,
    requires: &str,
    read_files: bool,
    errors: &mut Vec<OptionError>,
) -> Option<TlsSettings> {
    let verify = boolean(options, "tls_verify", true, errors);
    let server_name = non_empty_string(options, "server_name", errors);
    let server_name = match server_name {
        Some(name) if let Err(message) = emfor_tls::check_server_name(&name) => {
            errors.push(OptionError::new("server_name", message));
            None
        }
        other => other,
    };
    let ca_file = match options.get("ca_file") {
        None => None,
        Some(Value::String(p)) => match check_file(Path::new(p), read_files, check_ca_file) {
            Ok(()) => Some(PathBuf::from(p)),
            Err(message) => {
                errors.push(OptionError::new("ca_file", message));
                None
            }
        },
        Some(_) => {
            errors.push(OptionError::new("ca_file", "must be a string"));
            None
        }
    };
    if !enabled {
        for key in ["tls_verify", "server_name", "ca_file"] {
            if options.contains_key(key) {
                errors.push(OptionError::new(key, requires));
            }
        }
    }
    enabled.then_some(TlsSettings {
        verify,
        server_name,
        ca_file,
    })
}

/// A file option, checked with `check_content` when `read_files`.
pub(crate) fn file(
    options: &Options,
    key: &str,
    read_files: bool,
    check_content: fn(&Path) -> Result<(), String>,
    errors: &mut Vec<OptionError>,
) -> Option<PathBuf> {
    match options.get(key) {
        None => None,
        Some(Value::String(p)) => match check_file(Path::new(p), read_files, check_content) {
            Ok(()) => Some(PathBuf::from(p)),
            Err(message) => {
                errors.push(OptionError::new(key, message));
                None
            }
        },
        Some(_) => {
            errors.push(OptionError::new(key, "must be a string"));
            None
        }
    }
}

/// Check a file option: always that the path is absolute, and with
/// `read_files` also its content.
pub(crate) fn check_file(
    path: &Path,
    read_files: bool,
    check_content: fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    if !read_files {
        return if path.is_absolute() {
            Ok(())
        } else {
            Err("not an absolute path".into())
        };
    }
    check_content(path)
}

/// Read a file named by an option, with the option's error messages.
pub(crate) fn read_option_file(path: &Path) -> Result<Vec<u8>, String> {
    if !path.is_absolute() {
        return Err("not an absolute path".into());
    }
    emfor_tls::read_regular(path, emfor_tls::MAX_PASSWORD_FILE).map_err(|e| match e {
        emfor_tls::FileError::Io(e) if e.kind() == ErrorKind::NotFound => "file not found".into(),
        emfor_tls::FileError::Io(e) => format!("cannot read: {}", e.kind()),
        other => other.reason(),
    })
}

pub(crate) fn read_validated_password_file(path: &Path) -> Result<String, String> {
    let bytes = read_option_file(path)?;
    let password = trim_newline(&bytes);
    if password.is_empty() {
        return Err("file is empty".into());
    }
    String::from_utf8(password.to_vec()).map_err(|_| "not valid UTF-8".into())
}

pub(crate) fn check_password_file(path: &Path) -> Result<(), String> {
    read_validated_password_file(path).map(|_| ())
}

/// The common password file rules, and no NUL: for protocols that send
/// the password as a NUL-terminated string or with NUL as a separator.
pub(crate) fn check_nul_free_password_file(path: &Path) -> Result<(), String> {
    nul_free(&read_validated_password_file(path)?)
}

/// `Err` with the option message when `password` holds a NUL.
pub(crate) fn nul_free(password: &str) -> Result<(), String> {
    if password.contains('\0') {
        return Err("password must not contain NUL".into());
    }
    Ok(())
}

fn check_ca_file(path: &Path) -> Result<(), String> {
    emfor_tls::check_ca_file(path)
}

/// Remove one trailing `\n` or `\r\n`.
pub(crate) fn trim_newline(bytes: &[u8]) -> &[u8] {
    bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes)
}

/// Read the password for one check. The error is the check's `error`
/// reason; it names the I/O error kind and never the file's content.
pub fn read_password(path: &Path) -> Result<String, String> {
    let bytes = emfor_tls::read_regular(path, emfor_tls::MAX_PASSWORD_FILE)
        .map_err(|e| format!("password_file: {}", e.reason()))?;
    let password = trim_newline(&bytes);
    if password.is_empty() {
        return Err("password_file: file is empty".into());
    }
    String::from_utf8(password.to_vec()).map_err(|_| "password_file: not valid UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Files {
        dir: tempfile::TempDir,
    }

    impl Files {
        fn new() -> Files {
            Files {
                dir: tempfile::tempdir().unwrap(),
            }
        }
        fn write(&self, name: &str, content: &[u8]) -> String {
            let path = self.dir.path().join(name);
            std::fs::write(&path, content).unwrap();
            path.to_str().unwrap().to_owned()
        }
        fn missing(&self) -> String {
            self.dir.path().join("missing").to_str().unwrap().to_owned()
        }
    }

    fn errors(kind: Kind, options: Value) -> Vec<(String, String)> {
        let Value::Object(map) = options else {
            panic!("options must be an object")
        };
        match parse(kind, &map) {
            Ok(_) => Vec::new(),
            Err(errs) => errs.into_iter().map(|e| (e.key, e.message)).collect(),
        }
    }

    type Errors = Vec<(String, String)>;

    fn one(key: &str, message: &str) -> Errors {
        vec![(key.to_owned(), message.to_owned())]
    }

    /// A self-signed certificate in PEM form (any valid certificate works).
    const CERT_PEM: &str = include_str!("../tests/data/test-ca.pem");

    // spectra-scenario: database-checks / Valid replica options
    // spectra-scenario: database-checks / Valid replica options / option validation
    // spectra-scenario: database-checks / PostgreSQL password with NUL
    #[test]
    fn option_validation_table() {
        let f = Files::new();
        let empty = f.write("empty", b"\n");
        let missing = f.missing();
        let not_pem = f.write("not-pem.txt", b"hello\n");
        let pass = f.write("ldap.pass", b"s3cret\n");
        let nul_pass = f.write("nul.pass", b"s3\0cret\n");
        // A certificate PEM block that does not hold a certificate: a
        // check could not use it as a trust anchor.
        let unusable = f.write(
            "unusable.pem",
            b"-----BEGIN CERTIFICATE-----\nAAECAwQFBgcICQ==\n-----END CERTIFICATE-----\n",
        );
        let rows: Vec<(Kind, Value, Errors)> = vec![
            (Kind::Mysql, json!({}), one("user", "missing required key")),
            (
                Kind::Pgsql,
                json!({"user": "emfor"}),
                one("database", "missing required key"),
            ),
            (
                Kind::Redis,
                json!({"database": "0"}),
                one("database", "unknown key"),
            ),
            (
                Kind::Redis,
                json!({"role": "primary"}),
                one("role", "must be one of master, replica"),
            ),
            (
                Kind::Mysql,
                json!({"user": "emfor", "role": "master"}),
                one("role", "must be one of primary, replica"),
            ),
            (
                Kind::Pgsql,
                json!({"user": "emfor", "database": "app", "role": "standby"}),
                one("role", "must be one of primary, replica"),
            ),
            (
                Kind::Redis,
                json!({"role": "replica", "max_lag": 15}),
                vec![],
            ),
            (
                Kind::Pgsql,
                json!({"user": "emfor", "database": "app", "role": "replica", "max_lag": 86400}),
                vec![],
            ),
            (
                Kind::Mysql,
                json!({"user": "emfor", "role": "replica", "max_lag": 30}),
                vec![],
            ),
            (
                Kind::Mysql,
                json!({"user": "emfor", "max_lag": 30}),
                one("max_lag", "requires role = \"replica\""),
            ),
            (
                Kind::Mysql,
                json!({"user": "emfor", "role": "primary", "max_lag": 30}),
                one("max_lag", "requires role = \"replica\""),
            ),
            (
                Kind::Redis,
                json!({"role": "replica", "max_lag": 0}),
                one("max_lag", "must be an integer from 1 to 86400"),
            ),
            (
                Kind::Redis,
                json!({"role": "replica", "max_lag": 86401}),
                one("max_lag", "must be an integer from 1 to 86400"),
            ),
            (
                Kind::Redis,
                json!({"role": "replica", "max_lag": "30s"}),
                one("max_lag", "must be an integer from 1 to 86400"),
            ),
            (
                Kind::Ldap,
                json!({"max_lag": 30}),
                one("max_lag", "unknown key"),
            ),
            (
                Kind::Redis,
                json!({"user": "emfor"}),
                one("user", "requires password_file"),
            ),
            (
                Kind::Redis,
                json!({"password_file": "redis.pass"}),
                one("password_file", "not an absolute path"),
            ),
            (
                Kind::Redis,
                json!({"password_file": missing}),
                one("password_file", "file not found"),
            ),
            (
                Kind::Redis,
                json!({"password_file": empty}),
                one("password_file", "file is empty"),
            ),
            (
                Kind::Redis,
                json!({"server_name": "redis.internal"}),
                one("server_name", "requires tls = true"),
            ),
            (
                Kind::Redis,
                json!({"tls": "yes"}),
                one("tls", "must be a boolean"),
            ),
            (
                Kind::Redis,
                json!({"tls": true, "ca_file": not_pem}),
                one("ca_file", "no certificate found"),
            ),
            (
                Kind::Redis,
                json!({"timeout": 1}),
                one("timeout", "unknown key"),
            ),
            (
                Kind::Redis,
                json!({"starttls": true}),
                one("starttls", "unknown key"),
            ),
            (Kind::Ldap, json!({}), Vec::new()),
            (
                Kind::Ldap,
                json!({"user": "cn=monitor,dc=example,dc=org"}),
                one("user", "requires password_file"),
            ),
            (
                Kind::Ldap,
                json!({"password_file": pass}),
                one("password_file", "requires user"),
            ),
            (
                Kind::Ldap,
                json!({"tls": true, "starttls": true}),
                one("starttls", "conflicts with tls"),
            ),
            (
                Kind::Ldap,
                json!({"server_name": "ldap.internal"}),
                one("server_name", "requires tls = true or starttls = true"),
            ),
            (
                Kind::Ldap,
                json!({"starttls": "yes"}),
                one("starttls", "must be a boolean"),
            ),
            (
                Kind::Ldap,
                json!({"role": "primary"}),
                one("role", "unknown key"),
            ),
            (
                Kind::Ldap,
                json!({"database": "dc=example"}),
                one("database", "unknown key"),
            ),
            // Sent as NUL-terminated strings, which cannot hold a NUL.
            (
                Kind::Mysql,
                json!({"user": "em\u{0}for"}),
                one("user", "must not contain NUL"),
            ),
            (
                Kind::Pgsql,
                json!({"user": "em\u{0}for", "database": "app"}),
                one("user", "must not contain NUL"),
            ),
            (
                Kind::Pgsql,
                json!({"user": "emfor", "database": "a\u{0}pp"}),
                one("database", "must not contain NUL"),
            ),
            // PostgreSQL cannot store a password holding a NUL, and the
            // driver refuses to send one.
            (
                Kind::Pgsql,
                json!({"user": "emfor", "database": "app", "password_file": nul_pass}),
                one("password_file", "password must not contain NUL"),
            ),
            (
                Kind::Redis,
                json!({"tls": true, "ca_file": unusable}),
                one("ca_file", "no usable certificate"),
            ),
        ];
        for (kind, options, want) in rows {
            assert_eq!(errors(kind, options.clone()), want, "{kind:?} {options}");
        }
    }

    // spectra-scenario: database-checks / Valid options
    #[test]
    fn valid_options() {
        let f = Files::new();
        let pass = f.write("pass", b"s3cret\n");
        let ca = f.write("ca.pem", CERT_PEM.as_bytes());
        let Value::Object(map) = json!({
            "user": "emfor", "database": "app", "role": "primary",
            "password_file": pass, "tls": true, "tls_verify": false,
            "server_name": "db.internal", "ca_file": ca,
        }) else {
            unreachable!()
        };
        let s = parse(Kind::Pgsql, &map).unwrap();
        assert_eq!(s.user.as_deref(), Some("emfor"));
        assert_eq!(s.database.as_deref(), Some("app"));
        assert_eq!(s.role, Some(Role::Primary));
        let tls = s.tls.unwrap();
        assert!(!tls.verify);
        assert_eq!(tls.server_name.as_deref(), Some("db.internal"));
        assert!(tls.ca_file.is_some());
        assert_eq!(errors(Kind::Redis, json!({})), vec![]);
        assert_eq!(parse(Kind::Redis, &Options::new()).unwrap().tls, None);
    }

    #[test]
    fn password_key_is_unknown() {
        assert_eq!(
            errors(Kind::Redis, json!({"password": "s3cret"})),
            one("password", "unknown key")
        );
    }

    #[test]
    fn other_type_errors() {
        assert_eq!(
            errors(Kind::Mysql, json!({"user": ""})),
            one("user", "must be a non-empty string")
        );
        assert_eq!(
            errors(Kind::Redis, json!({"password_file": 1})),
            one("password_file", "must be a string")
        );
        assert_eq!(
            errors(Kind::Redis, json!({"tls": true, "ca_file": "ca.pem"})),
            one("ca_file", "not an absolute path")
        );
        assert_eq!(
            errors(
                Kind::Redis,
                json!({"tls": true, "server_name": "bad name!"})
            ),
            one("server_name", "not a valid host name or IP address")
        );
        assert_eq!(
            errors(Kind::Redis, json!({"tls": false, "tls_verify": true})),
            one("tls_verify", "requires tls = true")
        );
    }

    // spectra-scenario: database-checks / Valid replica options / option validation
    #[test]
    fn password_file_must_be_utf8() {
        let f = Files::new();
        let latin1 = f.write("latin1", b"caf\xe9\n");
        assert_eq!(
            errors(Kind::Redis, json!({"password_file": latin1})),
            one("password_file", "not valid UTF-8")
        );
    }

    #[test]
    fn settings_for_a_check_do_not_read_files() {
        let Value::Object(map) = json!({
            "user": "emfor", "password_file": "/nonexistent/pass",
            "tls": true, "ca_file": "/nonexistent/ca.pem",
        }) else {
            unreachable!()
        };
        assert!(parse(Kind::Mysql, &map).is_err());
        let s = settings(Kind::Mysql, &map).unwrap();
        assert_eq!(s.password_file, Some(PathBuf::from("/nonexistent/pass")));
        assert_eq!(
            s.tls.unwrap().ca_file,
            Some(PathBuf::from("/nonexistent/ca.pem"))
        );
        let Value::Object(relative) = json!({"user": "emfor", "password_file": "pass"}) else {
            unreachable!()
        };
        assert_eq!(
            settings(Kind::Mysql, &relative).unwrap_err()[0].message,
            "not an absolute path"
        );
    }

    #[test]
    fn read_password_trims_one_newline() {
        let f = Files::new();
        let crlf = f.write("crlf", b"pa ss\r\n");
        let lf = f.write("lf", b"pass\n\n");
        let bare = f.write("bare", b"pass");
        assert_eq!(read_password(Path::new(&crlf)).unwrap(), "pa ss");
        assert_eq!(read_password(Path::new(&lf)).unwrap(), "pass\n");
        assert_eq!(read_password(Path::new(&bare)).unwrap(), "pass");
    }

    /// Spec database-checks "Passwords from password_file only": at check time
    /// a password that is not valid UTF-8 is an error that hides the content.
    // spectra-scenario: database-checks / Password file not UTF-8 after validation
    #[test]
    fn read_password_refuses_non_utf8() {
        let f = Files::new();
        let latin1 = f.write("latin1", b"caf\xe9\n");
        assert_eq!(
            read_password(Path::new(&latin1)).unwrap_err(),
            "password_file: not valid UTF-8"
        );
    }

    // spectra-scenario: database-checks / Password file emptied after validation
    #[test]
    fn read_password_errors_hide_the_content() {
        let f = Files::new();
        let path = f.write("pass", b"s3cret\n");
        std::fs::remove_file(&path).unwrap();
        let err = read_password(Path::new(&path)).unwrap_err();
        assert!(err.starts_with("password_file: "), "{err}");
        assert!(!err.contains("s3cret"));
        let empty = f.write("empty", b"\r\n");
        assert_eq!(
            read_password(Path::new(&empty)).unwrap_err(),
            "password_file: file is empty"
        );
    }

    /// Spec database-checks "Password and CA files of database checks are
    /// bounded regular files": a FIFO is refused without waiting, and the
    /// error names the option and hides the content.
    // spectra-scenario: database-checks / password_file is a FIFO
    // spectra-scenario: network-checks / RADIUS secret_file is a FIFO
    #[test]
    fn read_password_refuses_a_fifo_without_waiting() {
        use std::os::unix::ffi::OsStrExt;
        let f = Files::new();
        let fifo = f.dir.path().join("fifo");
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let p = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send((read_password(&p), read_option_file(&p)));
        });
        let (password, option) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a FIFO is refused within 5 seconds");
        assert_eq!(password.unwrap_err(), "password_file: not a regular file");
        assert_eq!(option.unwrap_err(), "not a regular file");
    }

    /// Spec network-checks "Credential files of network checks are bounded
    /// regular files": 65536 bytes pass, 65537 do not; a link to a regular
    /// file passes.
    // spectra-scenario: network-checks / Credential file larger than its limit
    // spectra-scenario: network-checks / File of exactly the limit or a link to a regular file
    #[test]
    fn password_file_size_limit_and_links() {
        let f = Files::new();
        let exact = f.write("exact", &[b'a'; 65536]);
        let over = f.write("over", &[b'a'; 65537]);
        assert_eq!(read_password(Path::new(&exact)).unwrap().len(), 65536);
        assert_eq!(
            read_password(Path::new(&over)).unwrap_err(),
            "password_file: file is too large (more than 65536 bytes)"
        );
        assert_eq!(
            read_option_file(Path::new(&over)).unwrap_err(),
            "file is too large (more than 65536 bytes)"
        );
        let link = f.dir.path().join("link");
        let small = f.write("small", b"pass\n");
        std::os::unix::fs::symlink(&small, &link).unwrap();
        assert_eq!(read_password(&link).unwrap(), "pass");
    }
}
