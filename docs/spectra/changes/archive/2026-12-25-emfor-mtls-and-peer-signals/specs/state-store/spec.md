## ADDED Requirements

### Requirement: Negotiated peer format in meta/peers

Each member entry in `meta/peers` (`members[]`) SHALL include an optional `format` string (`"EMP1"`, `"EMP2"`, `"EMP3"`, or `"EMP4"`) reporting the datagram format last negotiated or accepted for that member, omitted when no message has been exchanged yet. It SHALL NOT include per-heartbeat timestamps (such as `last_seen_ms`) so steady-state heartbeats do not cause extra store commits. `meta/schema_version` SHALL remain unchanged.

#### Scenario: Format recorded without extra heartbeat writes

- **WHEN** member A exchanges encrypted `EMP3` heartbeats with member B
- **THEN** `meta/peers` shows `"format":"EMP3"` for B, and subsequent unchanged heartbeats do not trigger additional `meta/peers` writes
