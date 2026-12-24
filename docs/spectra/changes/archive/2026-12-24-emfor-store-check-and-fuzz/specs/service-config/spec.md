## MODIFIED Requirements

### Requirement: Command line subcommands

The `emfor` executable SHALL take one of the subcommands `server`, `check-config`, `status`, `lookup` and `store-check`. `emfor server` SHALL run the daemon. `emfor check-config` SHALL check the config file (see "Check-config command"). `emfor status` SHALL show the published state (see the status-command capability). `emfor lookup` SHALL resolve a backend as an application would (see the lookup-command capability). `emfor store-check` SHALL inspect a state store file offline without modifying it (see the state-store capability). `--config <path>` SHALL be a global option accepted before or after any of the subcommands with the same meaning. Without a subcommand, `emfor` SHALL print its usage, listing the subcommands, to standard error and exit with status 2 without reading the config file, opening or creating the state store, or starting plugins; this SHALL hold also when `--config` is given. `emfor --help` SHALL print the usage to standard output and exit 0. The option `--check-config` SHALL NOT check anything: wherever it appears, `emfor` SHALL print `--check-config was replaced by "emfor check-config"` to standard error and exit with status 2, and `--help` SHALL NOT list it.

#### Scenario: No subcommand

- **WHEN** an operator runs `emfor` on a host where an emfor daemon is already running
- **THEN** it prints a usage listing `server`, `check-config`, `status`, `lookup` and `store-check` to standard error, exits 2, and the running daemon is not affected

##### Example: invocations without a usable subcommand

| Command | Standard error contains | Exit status |
| --- | --- | --- |
| `emfor` | `server`, `check-config`, `status`, `lookup`, `store-check` | 2 |
| `emfor --config /tmp/t/emfor.toml` | `server`, `check-config`, `status`, `lookup`, `store-check` | 2 |
| `emfor --check-config` | `--check-config was replaced by "emfor check-config"` | 2 |
| `emfor --check-config --config /tmp/t/emfor.toml` | `--check-config was replaced by "emfor check-config"` | 2 |
| `emfor server --check-config` | `--check-config was replaced by "emfor check-config"` | 2 |

#### Scenario: No subcommand leaves the store alone

- **WHEN** an operator runs `emfor --config <config>` whose `[store] path` is `/tmp/t/state.mdb` and that file does not exist
- **THEN** it exits 2 and neither `/tmp/t/state.mdb` nor `/tmp/t/state.mdb-lock` nor `/tmp/t/state.mdb.writer` exists afterwards

#### Scenario: Running the daemon

- **WHEN** an operator runs `emfor server --config <config>` with a valid config
- **THEN** the daemon starts, publishes its services to the state store, and on `SIGTERM` exits 0

#### Scenario: Global config option position

- **WHEN** an operator runs `emfor --config examples/emfor.toml check-config` and, separately, `emfor check-config --config examples/emfor.toml`
- **THEN** both print the same `config ok: ...` line and exit 0
