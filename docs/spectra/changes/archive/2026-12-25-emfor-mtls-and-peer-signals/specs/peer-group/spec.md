## ADDED Requirements

### Requirement: Graceful peer leave message

The peer wire protocol SHALL define a `leave` message kind (`Kind::Leave`). On clean shutdown, a daemon with `[peers]` SHALL send one `leave` message to each configured member using its usual message encoding and authentication. A receiver that accepts a valid `leave` message (passing format, auth, sender, site, timestamp, and replay checks) SHALL immediately mark the sender as not live instead of waiting for `LIVE_WINDOW` to expire. Older peers that do not recognize `leave` treat it as an unknown kind without error.

#### Scenario: Clean shutdown marks peer offline immediately

- **WHEN** member B shuts down cleanly and sends a valid `leave` message to member A
- **THEN** member A marks B as not live immediately rather than waiting 3 seconds for `LIVE_WINDOW` to expire
