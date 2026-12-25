## ADDED Requirements

### Requirement: Client certificate mTLS across TLS-capable checks

All TLS-capable built-in checkers (`tcp`, `http`) and `emfor-check` plugins (`grpc`, `quic`, `redis`, `mysql`, `pgsql`, `ldap`, `sip`, `smtp`, `amqp`, `mongodb`, and existing `diameter`) SHALL accept optional `tls_cert_file` and `tls_key_file` options, reusing `emfor-tls` client certificate validation and hot-reload caching. Both options SHALL be set together; setting only one SHALL fail config validation. The `http` checker SHALL include both files in its client rebuild version check so rotated certificates take effect without restarting the daemon.

#### Scenario: Incomplete mTLS configuration is rejected

- **WHEN** a TLS-capable service sets `tls_cert_file` without `tls_key_file` (or vice versa)
- **THEN** config validation fails naming the missing paired option

#### Scenario: TCP and HTTP checks present a client certificate

- **WHEN** a service with `check = "tcp"` (with TLS) or `check = "http"` (HTTPS) sets valid `tls_cert_file` and `tls_key_file` against a backend requiring mutual TLS
- **THEN** the handshake succeeds and the backend is reported `up`
