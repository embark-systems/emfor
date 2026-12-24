## ADDED Requirements

### Requirement: Offline store check command

`emfor store-check` SHALL perform a read-only structural page check of an LMDB state store file, without taking the daemon's writer lock, modifying, creating or moving any file, starting the async runtime, or starting plugins. It SHALL walk the reachable pages with the same page rules as the daemon's check at start (see "Damaged store is replaced at start"), and SHALL be stricter than that check about the two meta pages, as stated below. This command SHALL NOT change which stores the daemon keeps, moves aside or refuses at start.

The target path SHALL be determined as follows:
- When `--path <PATH>` is given, `emfor store-check` SHALL check `<PATH>` without reading or validating the config file, even if `--config` points to a missing or invalid file.
- When `--path` is omitted, `emfor store-check` SHALL read only the `[store]` table from `--config` (or the build-time default config path when `--config` is absent) and check `[store] path` (or `/var/lib/emfor/state.mdb` when absent).

**Meta pages.** A meta page is valid when its page header has the meta page flag (`P_META`), its magic and data format version are those of the supported LMDB format, and the page size it records is a power of two from 512 to 65536. The command SHALL decide in this order:

1. When meta page 0 is valid, and meta page 1, read at the page size that page 0 records, is valid and records the same page size, both meta pages are valid.
2. Otherwise the command SHALL look for meta page 1 at every offset that is a power of two from 512 to 65536 and at which a whole page of that size is inside the file. A valid meta page that records a page size equal to its offset is meta page 1: the file SHALL be reported as damaged (status 1), naming meta page 0. This includes a meta page 0 that is valid in itself but records the wrong page size.
3. Otherwise, when meta page 0 is valid, a file shorter than two pages of the size it records SHALL be reported as truncated (status 1), and any other file as damaged (status 1), naming meta page 1.
4. Otherwise the file SHALL be reported as not recognized (status 2). This includes an empty file, a file too short to hold a meta page, a file that is not LMDB, zeroed meta pages, and a file whose two meta pages both have another format version or an unsupported page size.

A file with one valid meta page and one of another format version is therefore damaged (status 1): LMDB writes the same version to both.

With both meta pages valid, a file shorter than the newer one records SHALL be reported as truncated (status 1), and every page reachable from the newer one SHALL be checked. The end of the file reached while reading a page SHALL be damage (status 1); any other read error SHALL be a read error (status 2), never a passed check.

**Files that change.** One attempt SHALL open the path once, following symlinks, not blocking on a FIFO and refusing anything that is not a regular file; read only the file it opened; and then compare the device, inode, length and modification time that the opened file had before the read with those of the file now at the path. When they differ, or there is no file at the path any more, the file changed: the result of the attempt SHALL be discarded, and the command SHALL pause briefly and make a new attempt, which opens the path again. It SHALL make at most 3 such retries in one run; when the file changes in the attempt after the third, it SHALL report that the file changed during the check and exit 2. A failure to open the path SHALL end the check with status 2 without a retry.

The first attempt that saw no change SHALL decide the status, except when it found damage. Then the command SHALL wait approximately 200 ms and make a new attempt, because a running daemon commits before it extends the file to the recorded length. This second check SHALL NOT count as a retry, but SHALL be retried as above, from the same 3, when the file changes during it. Its result SHALL be final: damage gives status 1, a passed check status 0, and a file not recognized or a read error status 2.

**Results.** The command SHALL end with one of three statuses:
- Status `0` and a line on standard output naming the path and stating that the page check passed, and that this does not say that the daemon accepts the schema version or the values.
- Status `1` and a line on standard error naming the path and the damage found by the second check (such as a truncated store with both lengths, the bad meta page, or the tree and page number).
- Status `2` and a message on standard error when the command line is invalid, the config file cannot be read or is not a regular file, the target does not exist, is not a regular file or cannot be opened, a read error occurred, the file is not recognized, or it kept changing.

A closed standard output (such as `| head`) SHALL NOT change the status, as for `emfor status` and `emfor lookup`. Any other failure to write standard output SHALL be reported on standard error and exit 2.

#### Scenario: Intact store passes offline check

- **WHEN** an operator runs `emfor store-check --path /tmp/t/state.mdb` on an intact store file with both meta pages valid
- **THEN** the command prints a line containing `/tmp/t/state.mdb` to standard output noting that the page check passed, exits 0, and leaves `/tmp/t/state.mdb` and any sibling files unchanged

#### Scenario: Damaged or truncated store fails offline check

- **WHEN** an operator runs `emfor store-check --path /tmp/t/state.mdb.corrupt` on a truncated store (including a file shorter than two pages whose meta page 0 is valid) or a store with a damaged reachable page
- **THEN** the command prints the path and failure reason to standard error, exits 1, and does not move or delete `/tmp/t/state.mdb.corrupt`

#### Scenario: Single damaged meta page fails offline check

- **WHEN** only one of the two meta pages of a store is damaged: page 0 or page 1 is zeroed, has its meta page flag cleared, has another format version, or records another page size
- **THEN** `emfor store-check` prints the failing meta page to standard error and exits 1

##### Example: one bad meta page in a store with 4096-byte pages

| Damage | Reported | Exit status |
| --- | --- | --- |
| page 0 all zero | meta page 0 | 1 |
| page 0 page size set to 0 | meta page 0 | 1 |
| page 0 page size 8192 | meta page 0 | 1 |
| page 0 meta page flag cleared | meta page 0 | 1 |
| page 1 all zero | meta page 1 | 1 |
| page 1 meta page flag cleared | meta page 1 | 1 |
| page 1 format version 2 | meta page 1 | 1 |
| page 1 page size 8192 | meta page 1 | 1 |
| page 0 and page 1 all zero | not recognized | 2 |
| page 0 and page 1 format version 2 | not recognized | 2 |

#### Scenario: Start check keeps its own meta page rule

- **WHEN** one meta page of an existing store has another format version, the other is valid, and the daemon starts
- **THEN** the daemon's page check does not call the store damaged, the store file stays at its path, and the start fails with the error of LMDB, as before this command existed

#### Scenario: Empty, non-LMDB, or zeroed-meta store is not reported valid

- **WHEN** an operator runs `emfor store-check --path <file>` on an empty file, a file shorter than two pages whose meta page 0 is not valid, a non-LMDB file, or a store whose meta pages are both zeroed
- **THEN** the command prints a reason to standard error explaining that the file cannot be recognized as a supported LMDB store, exits 2, and leaves the file unchanged

#### Scenario: Symlink to valid store follows symlink

- **WHEN** `/tmp/t/link.mdb` is a symlink to an intact store file `/tmp/t/state.mdb` and an operator runs `emfor store-check --path /tmp/t/link.mdb`
- **THEN** the command checks `/tmp/t/state.mdb` and exits 0

#### Scenario: Missing, directory, FIFO, or unreadable target exits 2

- **WHEN** an operator runs `emfor store-check --path <target>` where `<target>` does not exist, is a directory, is a FIFO, or cannot be read
- **THEN** the command prints an error naming `<target>` to standard error, exits 2, does not block on a FIFO, and does not create any file

#### Scenario: Mid-read I/O error exits 2

- **WHEN** reading the store file fails with an error other than the end of the file after the file has been opened
- **THEN** `emfor store-check` prints the I/O error to standard error and exits 2 instead of exit 0

#### Scenario: Explicit path ignores invalid config

- **WHEN** an operator runs `emfor store-check --config /tmp/t/missing-or-bad.toml --path /tmp/t/state.mdb` on an intact store file
- **THEN** the command ignores the config file, checks `/tmp/t/state.mdb`, and exits 0

#### Scenario: Check beside a running daemon

- **WHEN** an emfor daemon is running with `/tmp/t/state.mdb` and an operator runs `emfor store-check --config <that config>`
- **THEN** the command reads only `[store]` from the config, does not take the writer lock, does not interrupt the daemon, and exits 0 once an attempt sees no change and finds no damage

#### Scenario: File replaced during the check

- **WHEN** another file is renamed over the path while an attempt reads the file it opened
- **THEN** the result of that attempt is discarded and the next attempt opens and checks the file now at the path

#### Scenario: Second check decides after damage

- **WHEN** an attempt that saw no change finds damage
- **THEN** the command checks the path again after about 200 ms, and the result of that check decides the status

##### Example: sequence of attempts

| Results of the attempts, in order | Exit status |
| --- | --- |
| passed | 0 |
| changed, passed | 0 |
| changed, changed, changed, passed | 0 |
| changed, changed, changed, changed | 2 |
| not recognized | 2 |
| read error | 2 |
| damaged, damaged | 1 |
| damaged, passed | 0 |
| damaged, not recognized | 2 |
| damaged, read error | 2 |
| damaged, changed, damaged | 1 |
| changed, changed, damaged, changed, passed | 0 |
| changed, changed, damaged, changed, changed | 2 |
| damaged, path cannot be opened | 2 |

#### Scenario: Closed stdout pipe preserves exit status

- **WHEN** `emfor store-check` checks an intact store and stdout is closed early (broken pipe, such as `| head`)
- **THEN** the command exits 0

#### Scenario: Full disk on standard output

- **WHEN** `emfor store-check` checks an intact store and writing standard output fails because the disk is full (Linux: standard output is `/dev/full`)
- **THEN** the command prints `cannot write the output` with the reason to standard error and exits 2
