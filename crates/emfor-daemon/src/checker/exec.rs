//! `exec` checker: run a command per check; the exit status is the result
//! (Nagios convention).

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::child::parse_env_pass;

use super::{CheckRequest, CheckResult, Checker, CheckerFactory, OptionError, reject_unknown_keys};

/// Bytes of stdout kept for the reason.
const STDOUT_LIMIT: usize = 4096;
/// How long to keep reading stdout after the command exited.
const STDOUT_GRACE: Duration = Duration::from_millis(100);
/// Longest reason taken from stdout, in characters.
const REASON_CHARS: usize = 200;

/// Validate a `command` value: a non-empty array of strings whose first
/// element is an absolute path to an existing executable file. Used by
/// `exec` and by `[plugins."<name>"] command`.
pub(crate) fn parse_command(value: Option<&toml::Value>) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Err("missing required key".into());
    };
    let Some(items) = value.as_array() else {
        return Err("must be an array of strings".into());
    };
    if items.is_empty() {
        return Err("must not be empty".into());
    }
    let mut argv = Vec::with_capacity(items.len());
    for item in items {
        match item.as_str() {
            // Arguments are passed as C strings: a NUL makes the spawn fail.
            Some(s) if s.contains('\0') => return Err("must not contain NUL".into()),
            Some(s) => argv.push(s.to_string()),
            None => return Err("must be an array of strings".into()),
        }
    }
    let program = Path::new(&argv[0]);
    if !program.is_absolute() {
        return Err(format!("{:?} is not an absolute path", argv[0]));
    }
    match std::fs::metadata(program) {
        Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => Ok(argv),
        Ok(_) => Err(format!("{} is not an executable file", argv[0])),
        Err(e) => Err(format!("cannot use {}: {e}", argv[0])),
    }
}

pub struct ExecFactory;

impl CheckerFactory for ExecFactory {
    fn kind(&self) -> &str {
        "exec"
    }

    fn validate(&self, options: &toml::Table) -> Result<Arc<dyn Checker>, Vec<OptionError>> {
        let mut errors = Vec::new();
        reject_unknown_keys(options, &["command", "env_pass"], &mut errors);
        let env_pass = match parse_env_pass(options.get("env_pass")) {
            // The three variables below are set by emfor, after the others.
            Ok(names) => match names
                .iter()
                .find(|n| matches!(n.as_str(), "EMFOR_IP" | "EMFOR_PORT" | "EMFOR_SERVICE"))
            {
                Some(n) => Err(format!("{n} is set by emfor")),
                None => Ok(names),
            },
            Err(m) => Err(m),
        };
        let env_pass = env_pass.unwrap_or_else(|m| {
            errors.push(OptionError::new("env_pass", m));
            Vec::new()
        });
        match parse_command(options.get("command")) {
            Ok(argv) if errors.is_empty() => Ok(Arc::new(ExecChecker { argv, env_pass })),
            Ok(_) => Err(errors),
            Err(m) => {
                errors.push(OptionError::new("command", m));
                Err(errors)
            }
        }
    }
}

#[derive(Debug)]
pub struct ExecChecker {
    argv: Vec<String>,
    /// Variables of the daemon's environment the command also gets.
    env_pass: Vec<String>,
}

/// Kills the command's whole process group when dropped, so a check that
/// times out (its future is dropped) leaves no processes behind.
struct GroupGuard(Option<Pid>);

impl GroupGuard {
    /// Kill the group now and disarm. Called right after a normal exit to
    /// remove background children; afterwards the group id may be reused by
    /// an unrelated process, so it is never signalled again.
    fn kill_now(&mut self) {
        if let Some(pgid) = self.0.take() {
            let _ = killpg(pgid, Signal::SIGKILL);
        }
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

impl Checker for ExecChecker {
    fn check(&self, req: CheckRequest) -> BoxFuture<'_, CheckResult> {
        Box::pin(async move {
            let program = &self.argv[0];
            let mut cmd = Command::new(program);
            crate::child::set_environment(&mut cmd, &self.env_pass);
            cmd.args(&self.argv[1..])
                .current_dir("/")
                .env("EMFOR_IP", req.target.ip().to_string())
                .env("EMFOR_PORT", req.target.port().to_string())
                .env("EMFOR_SERVICE", &*req.service)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .process_group(0);
            crate::child::inherit_stdio_only(&mut cmd);
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => return CheckResult::Error(format!("cannot run {program}: {e}")),
            };
            let mut guard = GroupGuard(
                child
                    .id()
                    .filter(|&id| id > 1)
                    .map(|id| Pid::from_raw(id as i32)),
            );
            let Some(stdout) = child.stdout.take() else {
                return CheckResult::Error(format!("cannot read the output of {program}"));
            };
            // Read stdout in this future (not a spawned task) into a buffer
            // owned here, so bytes already read are kept even when the grace
            // period below runs out.
            let mut out = Vec::new();
            let status = {
                let read = read_limited(stdout, &mut out);
                tokio::pin!(read);
                let mut eof = false;
                let status = tokio::select! {
                    s = child.wait() => s,
                    () = &mut read => {
                        eof = true;
                        child.wait().await
                    }
                };
                let status = match status {
                    Ok(s) => s,
                    Err(e) => {
                        return CheckResult::Error(format!("cannot wait for {program}: {e}"));
                    }
                };
                guard.kill_now();
                // Background children may keep stdout open; don't wait for them.
                if !eof {
                    let _ = tokio::time::timeout(STDOUT_GRACE, &mut read).await;
                }
                status
            };
            outcome(status, &first_line(&out))
        })
    }
}

/// Read up to [`STDOUT_LIMIT`] bytes into `kept`, then drain the rest so the
/// command never blocks on a full pipe. Returns at end of file or on error.
async fn read_limited(mut r: impl AsyncRead + Unpin, kept: &mut Vec<u8>) {
    let mut buf = [0u8; 4096];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let room = STDOUT_LIMIT.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
}

/// First line of `out`, trimmed and cut to [`REASON_CHARS`] characters.
fn first_line(out: &[u8]) -> String {
    let text = String::from_utf8_lossy(out);
    let line = text.lines().next().unwrap_or("").trim();
    line.chars().take(REASON_CHARS).collect()
}

/// Map an exit status and the first stdout line to a check result.
fn outcome(status: ExitStatus, line: &str) -> CheckResult {
    match status.code() {
        Some(0) => CheckResult::Up,
        Some(code @ (1 | 2)) => CheckResult::Down(if line.is_empty() {
            format!("exit code {code}")
        } else {
            line.to_string()
        }),
        Some(code) if line.is_empty() => CheckResult::Error(format!("exit code {code}")),
        Some(code) => CheckResult::Error(format!("exit code {code}: {line}")),
        None => match status.signal() {
            Some(sig) => CheckResult::Error(format!("killed by signal {sig}")),
            None => CheckResult::Error("exited without a status".into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::run_check;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// Write an executable `/bin/sh` script into `dir`.
    fn script(dir: &TempDir, name: &str, body: &str) -> PathBuf {
        let p = dir.path().join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn options(argv: &[&str]) -> toml::Table {
        let mut t = toml::Table::new();
        t.insert(
            "command".into(),
            toml::Value::Array(argv.iter().map(|s| toml::Value::from(*s)).collect()),
        );
        t
    }

    /// Run a script as `/bin/sh <script>`. Executing the freshly written
    /// script itself fails now and then with ETXTBSY ("Text file busy") on
    /// Linux: a process forked by a parallel test can still hold the write
    /// descriptor inherited from the test that wrote the script.
    fn checker_for(path: &Path) -> Arc<dyn Checker> {
        ExecFactory
            .validate(&options(&["/bin/sh", path.to_str().unwrap()]))
            .unwrap()
    }

    fn req(timeout: Duration) -> CheckRequest {
        let addr: SocketAddr = "10.0.1.5:5432".parse().unwrap();
        CheckRequest::new("db.svc.emfor", addr, timeout)
    }

    async fn run(body: &str, timeout: Duration) -> CheckResult {
        let dir = TempDir::new().unwrap();
        let p = script(&dir, "check", body);
        run_check(checker_for(&p).as_ref(), req(timeout)).await
    }

    // spectra-scenario: health-checking / Script reports critical
    // spectra-scenario: health-checking / Script reports critical / exit status mapping
    #[tokio::test]
    async fn exit_status_mapping() {
        let t = Duration::from_secs(5);
        let rows: &[(&str, CheckResult)] = &[
            ("exit 0", CheckResult::Up),
            ("echo slow; exit 1", CheckResult::Down("slow".into())),
            ("exit 2", CheckResult::Down("exit code 2".into())),
            (
                "echo 'replication lag 120s'; exit 2",
                CheckResult::Down("replication lag 120s".into()),
            ),
            (
                "echo 'unknown state'; exit 3",
                CheckResult::Error("exit code 3: unknown state".into()),
            ),
            ("exit 7", CheckResult::Error("exit code 7".into())),
            (
                "kill -9 $$",
                CheckResult::Error("killed by signal 9".into()),
            ),
        ];
        for (body, want) in rows {
            assert_eq!(&run(body, t).await, want, "script: {body}");
        }
    }

    /// Last row of the "exit status mapping" example (sleeps longer than
    /// `timeout` → down, `timeout`), kept apart because it needs a short
    /// timeout.
    // spectra-scenario: health-checking / Script reports critical / exit status mapping
    #[tokio::test]
    async fn sleeping_past_timeout_is_down_timeout() {
        let r = run("sleep 30", Duration::from_millis(300)).await;
        assert_eq!(r, CheckResult::Down("timeout".into()));
    }

    #[tokio::test]
    async fn reason_is_first_line_trimmed_and_cut() {
        let long = "x".repeat(300);
        let r = run(
            &format!("echo '  {long}  '; echo second; exit 1"),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(r, CheckResult::Down("x".repeat(200)));
    }

    #[tokio::test]
    async fn large_output_does_not_block() {
        let r = run(
            "i=0; while [ $i -lt 2000 ]; do echo 'line of output padding padding padding'; i=$((i+1)); done; exit 1",
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            r,
            CheckResult::Down("line of output padding padding padding".into())
        );
    }

    /// A child that leaves the process group survives the kill and keeps
    /// stdout open, so reading stops at the grace period; the first line
    /// already read must still be the reason.
    ///
    /// The child leaves the group with perl's `setpgrp`; FreeBSD has no perl
    /// in its base system, and there `set -m` gives the background job its
    /// own group instead (dash, Debian's sh, refuses `set -m` without a
    /// terminal, so it cannot be used everywhere).
    #[tokio::test]
    async fn reason_is_kept_when_stdout_stays_open() {
        let dir = TempDir::new().unwrap();
        let ready = dir.path().join("ready");
        let pidfile = dir.path().join("child.pid");
        let body = format!(
            "echo 'still the reason'\n\
             if command -v perl >/dev/null 2>&1; then\n\
             perl -e 'setpgrp(0, 0); open(F, \">\", $ARGV[0]); close(F); sleep 30' {ready} &\n\
             else\n\
             set -m\n\
             (: > {ready}; exec sleep 30) &\n\
             fi\n\
             echo $! > {pid}\n\
             while [ ! -f {ready} ]; do sleep 0.01; done\n\
             exit 1",
            ready = ready.display(),
            pid = pidfile.display(),
        );
        let p = script(&dir, "check", &body);
        let r = run_check(checker_for(&p).as_ref(), req(Duration::from_secs(5))).await;
        let child: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _ = nix::sys::signal::kill(Pid::from_raw(child), Signal::SIGKILL);
        assert_eq!(r, CheckResult::Down("still the reason".into()));
    }

    // spectra-scenario: health-checking / Backend passed in the environment
    #[tokio::test]
    async fn backend_is_passed_in_environment() {
        let r = run(
            r#"echo "$EMFOR_IP $EMFOR_PORT $EMFOR_SERVICE"; exit 1"#,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(r, CheckResult::Down("10.0.1.5 5432 db.svc.emfor".into()));
    }

    // spectra-scenario: health-checking / Variable of the daemon is not passed
    // spectra-scenario: health-checking / Variable named in env_pass is passed
    #[tokio::test]
    async fn only_the_default_variables_reach_the_command() {
        // cargo sets this in the environment of the test process.
        let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it");
        let dir = TempDir::new().unwrap();
        let body = r#"echo "[$CARGO_MANIFEST_DIR][$EMFOR_IP][${PATH:+path}][${NOT_SET_ANYWHERE-unset}]"; exit 1"#;
        let p = script(&dir, "check", body);
        let r = run_check(checker_for(&p).as_ref(), req(Duration::from_secs(5))).await;
        let path = if std::env::var_os("PATH").is_some() {
            "path"
        } else {
            ""
        };
        assert_eq!(r, CheckResult::Down(format!("[][10.0.1.5][{path}][unset]")));

        let mut o = options(&["/bin/sh", p.to_str().unwrap()]);
        o.insert(
            "env_pass".into(),
            toml::Value::Array(vec!["CARGO_MANIFEST_DIR".into(), "NOT_SET_ANYWHERE".into()]),
        );
        let c = ExecFactory.validate(&o).unwrap();
        let r = run_check(c.as_ref(), req(Duration::from_secs(5))).await;
        assert_eq!(
            r,
            CheckResult::Down(format!("[{manifest}][10.0.1.5][{path}][unset]"))
        );
    }

    // spectra-scenario: health-checking / Variable named in env_pass is passed / env_pass validation
    #[test]
    fn invalid_env_pass_is_an_error_at_env_pass() {
        let dir = TempDir::new().unwrap();
        let p = script(&dir, "check", "exit 0");
        for (value, message) in [
            (toml::Value::from("HOME"), "must be an array of strings"),
            (
                toml::Value::Array(vec!["HOME=/root".into()]),
                "invalid variable name \"HOME=/root\"",
            ),
            (
                toml::Value::Array(vec!["HOME".into(), "HOME".into()]),
                "duplicate variable name \"HOME\"",
            ),
            (
                toml::Value::Array(vec!["EMFOR_IP".into()]),
                "EMFOR_IP is set by emfor",
            ),
            (
                toml::Value::Array(vec!["HOME".into(), "EMFOR_SERVICE".into()]),
                "EMFOR_SERVICE is set by emfor",
            ),
        ] {
            let mut o = options(&["/bin/sh", p.to_str().unwrap()]);
            o.insert("env_pass".into(), value);
            let Err(errs) = ExecFactory.validate(&o) else {
                panic!("env_pass {message} is accepted");
            };
            assert_eq!(errs.len(), 1, "{errs:?}");
            assert_eq!(errs[0].key, "env_pass");
            assert_eq!(errs[0].message, message);
        }
        let mut o = options(&["/bin/sh", p.to_str().unwrap()]);
        o.insert("env_pass".into(), toml::Value::Array(vec![]));
        assert!(ExecFactory.validate(&o).is_ok());
        // Only the three names emfor sets are refused, not the whole prefix.
        o.insert(
            "env_pass".into(),
            toml::Value::Array(vec!["EMFOR_PREFIX".into()]),
        );
        assert!(ExecFactory.validate(&o).is_ok());
    }

    #[tokio::test]
    async fn arguments_are_passed_without_shell() {
        let dir = TempDir::new().unwrap();
        let p = script(&dir, "check", r#"echo "$1|$2"; exit 1"#);
        let c = ExecFactory
            .validate(&options(&["/bin/sh", p.to_str().unwrap(), "a b", "$HOME"]))
            .unwrap();
        let r = run_check(c.as_ref(), req(Duration::from_secs(5))).await;
        assert_eq!(r, CheckResult::Down("a b|$HOME".into()));
    }

    /// Whether `pid` is still running. A zombie (killed but not yet reaped
    /// by init, which can lag under load) counts as gone: it has terminated.
    fn alive(pid: i32) -> bool {
        if nix::sys::signal::kill(Pid::from_raw(pid), None).is_err() {
            return false;
        }
        !is_zombie(pid)
    }

    #[cfg(target_os = "linux")]
    fn is_zombie(pid: i32) -> bool {
        // Field 3 of /proc/<pid>/stat, after the parenthesised command name.
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| {
                let rest = &s[s.rfind(')')? + 1..];
                rest.split_whitespace().next().map(|state| state == "Z")
            })
            .unwrap_or(false)
    }

    #[cfg(not(target_os = "linux"))]
    fn is_zombie(pid: i32) -> bool {
        std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim_start()
                    .starts_with('Z')
            })
            .unwrap_or(false)
    }

    /// Wait until `pid` is gone, up to a generous deadline so a loaded
    /// machine does not fail the test; a child that really survives the
    /// kill still fails it.
    async fn assert_gone(pid: i32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while alive(pid) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "background child {pid} still running"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn background_child_is_killed_after_normal_exit() {
        let dir = TempDir::new().unwrap();
        let pidfile = dir.path().join("child.pid");
        let body = format!(
            "sleep 30 > /dev/null &\necho $! > {0}.tmp && mv {0}.tmp {0}\nexit 0",
            pidfile.display()
        );
        let p = script(&dir, "check", &body);
        let r = run_check(checker_for(&p).as_ref(), req(Duration::from_secs(5))).await;
        assert_eq!(r, CheckResult::Up);
        let child: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_gone(child).await;
    }

    // spectra-scenario: health-checking / Timeout kills child processes
    #[tokio::test]
    async fn timeout_kills_child_processes() {
        let dir = TempDir::new().unwrap();
        let pidfile = dir.path().join("child.pid");
        // Write the pid atomically so a slow start never leaves a partial file.
        let body = format!(
            "sleep 30 &\necho $! > {0}.tmp && mv {0}.tmp {0}\nsleep 30",
            pidfile.display()
        );
        let p = script(&dir, "check", &body);
        let r = run_check(checker_for(&p).as_ref(), req(Duration::from_secs(2))).await;
        assert_eq!(r, CheckResult::Down("timeout".into()));
        let child: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_gone(child).await;
    }

    // spectra-scenario: health-checking / Invalid command option
    #[test]
    fn invalid_command_option() {
        let dir = TempDir::new().unwrap();
        let not_exec = dir.path().join("plain");
        std::fs::write(&not_exec, "x").unwrap();
        let cases: Vec<(toml::Table, &str)> = vec![
            (toml::Table::new(), "missing required key"),
            (options(&[]), "must not be empty"),
            (options(&["check_pg"]), "not an absolute path"),
            (
                options(&["/nonexistent/check_pg"]),
                "cannot use /nonexistent/check_pg",
            ),
            (
                options(&[not_exec.to_str().unwrap()]),
                "is not an executable file",
            ),
            (
                "command = \"/bin/sh\"".parse().unwrap(),
                "must be an array of strings",
            ),
            // Spawning refuses an argument with NUL.
            (
                options(&["/bin/sh", "-c", "exit 0\0"]),
                "must not contain NUL",
            ),
        ];
        for (opts, want) in cases {
            let errs = ExecFactory.validate(&opts).unwrap_err();
            assert_eq!(errs.len(), 1, "{opts:?}: {errs:?}");
            assert_eq!(errs[0].key, "command");
            assert!(
                errs[0].message.contains(want),
                "{opts:?}: {}",
                errs[0].message
            );
        }
    }

    #[test]
    fn unknown_key_is_rejected() {
        let mut opts = options(&["/bin/sh"]);
        opts.insert("args".into(), toml::Value::from("x"));
        let errs = ExecFactory.validate(&opts).unwrap_err();
        assert_eq!(errs, vec![OptionError::new("args", "unknown key")]);
    }
}
