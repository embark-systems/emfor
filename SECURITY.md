# Security policy

## Reporting a vulnerability

Please report security problems privately, through GitHub's private
vulnerability reporting: on the repository page, open **Security**, then
**Report a vulnerability**. Do not open a public issue, pull request or
discussion for a suspected vulnerability.

Include what you can of:

- the emfor version (`emfor --version`, or the release tag) and the
  operating system;
- the component: the daemon, `emfor-check`, `libemfor` or a client
  wrapper, the DNS server, `/metrics`, or the plugin protocol;
- the steps or the input that show the problem, and what an attacker
  needs (network access to a port, a local account, control of a backend
  or of a plugin);
- the config, with passwords, host names and addresses removed or
  replaced.

emfor is maintained by a small team. We aim to acknowledge a report within
7 days and to tell you within 30 days whether we accept it and when a fix
is planned. We will credit you in the advisory and the changelog unless you
ask us not to.

## Supported versions

Until 1.0, security fixes go into the latest release only, as a new patch
release (for example 0.5.1 after 0.5.0). Upgrade every component together:
`libemfor` and the clients must come from the same release as the daemon
(see [docs/compatibility.md](docs/compatibility.md)).

| Version | Security fixes |
| --- | --- |
| The latest release | Yes |
| Earlier releases | No |

## What emfor trusts

Knowing what emfor is designed to trust helps to decide whether something
is a vulnerability.
The [threat model](docs/threat-model.md) goes through who can attack which
boundary and where the defenses are.

- **The config file and the plugin programs** are trusted: they run with
  the daemon's rights, and `exec` checks run the commands the config names.
  Protect `emfor.toml` and the programs it names like any other root- or
  service-owned configuration. From 0.7.0 `emfor server` and `emfor
  check-config` refuse the main file, the files of `include_dir` and that
  directory when group or others can write them, or when a user other than
  root and the daemon's user owns them.
- **Backends are not trusted.** Whatever a backend or a plugin sends is
  bounded and escaped before it reaches the store, the logs, `emfor status`
  and the metrics (reasons are cut at 512 characters, control characters
  are escaped, plugin lines are limited to 65536 bytes). A backend that can
  crash the daemon, make it use memory without bound, or inject terminal
  escape sequences is a vulnerability.
- **Local users and the store.** Applications read the store through its
  lock file, so every application user needs write access to
  `<store>-lock`. Anyone who can write that file can stop the daemon's
  commits or disturb lookups. The default `lock_file_mode = "0660"` limits
  that to the daemon's user and group; with `"0666"` (a choice of the
  operator, which `emfor check-config` and the daemon warn about) it is
  every local user. This is documented (see "Who can use the store" in
  [docs/deploy/daemon.md](docs/deploy/daemon.md)). Reports that only
  restate this are not vulnerabilities; ways around the group restriction
  are.
- **The DNS server and `/metrics`** listen on loopback by default and have
  no authentication. Exposing them to other hosts is the operator's choice;
  firewall them to the clients that need them. Remote crashes, memory
  growth or amplification through either are vulnerabilities.
- **The daemon** checks an existing store before it starts any thread (the
  pages of the file, then a child process that opens it and rewrites it on a
  copy) and moves a damaged one aside. This covers only damage already in the
  file at start; a page damaged while the daemon runs can still end it with
  `SIGSEGV` or `SIGBUS`, and a page whose old content looks valid is not
  found. As with clients, a crash that needs a damaged store file is not a
  vulnerability; one that a user without write access to the store can cause
  is.
- **Clients** must not crash, panic or abort the application on a store
  that LMDB reports as damaged or that is shorter than its meta page
  records: that ends in one of the four error codes. A store whose data
  pages were damaged before the client opened it, in a way LMDB does not
  report (a disk fault, or a file that something other than emfor wrote),
  can end the process with `SIGBUS`: the client checks the file length, not
  the content of every page. With the default modes only the daemon's user
  (and root) can write the store file, so a crash that needs a damaged
  store file is not a vulnerability; one that a user without write access
  to the store can cause is.

## Disclosure

We fix the problem, publish a release, and then publish a GitHub security
advisory that names the affected versions and the fix. If you plan to
publish your own write-up, please wait until the release is out; tell us
your date and we will work towards it.
