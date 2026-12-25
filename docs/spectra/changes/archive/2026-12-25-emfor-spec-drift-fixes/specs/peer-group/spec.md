## ADDED Requirements

### Requirement: Silent checker log distinguishes recovery from going offline

When `update_silent` stops tracking a `(service, member)` pair as a silent checker, the daemon SHALL log `member <member> sends results for service <service> again` only when the member is still live and assigned to that service (that is, it actually resumed sending fresh results). When the member went offline, was removed from `members`, or is no longer assigned to the service, the daemon SHALL log a distinct message indicating that the member is no longer tracked as silent because it left or went offline, rather than claiming that it resumed sending results.

#### Scenario: Silent member goes offline

- **WHEN** member B is marked silent for service `api.svc.emfor` and then goes offline (stops sending heartbeats)
- **THEN** the daemon removes `(api.svc.emfor, B)` from the silent set and does NOT log `sends results for service api.svc.emfor again`

#### Scenario: Silent member resumes sending results

- **WHEN** member B is marked silent for service `api.svc.emfor`, remains live, and resumes sending fresh results for that service
- **THEN** the daemon removes `(api.svc.emfor, B)` from the silent set and logs `member B sends results for service api.svc.emfor again`
