//! Every client, the FreeBSD port example and the manual carry the emfor
//! release's version: libemfor and the wrappers must come from the same
//! release as the daemon. A release bumps the workspace version in Cargo.toml
//! and each place below (RELEASING.md).

/// (file under the repository root, text that must contain the version).
const PLACES: [(&str, &str); 6] = [
    ("clients/python/pyproject.toml", "version = \"{}\""),
    ("clients/python/emfor/__init__.py", "__version__ = \"{}\""),
    ("clients/perl/lib/Emfor.pm", "our $VERSION = '{}';"),
    ("clients/php/emfor.c", "#define PHP_EMFOR_VERSION \"{}\""),
    ("packages/freebsd/Makefile", "DISTVERSION=\t{}\n"),
    (
        "clients/go/README.md",
        "go get github.com/embark-systems/emfor/clients/go@v{}",
    ),
];

#[test]
fn clients_carry_the_release_version() {
    let version = env!("CARGO_PKG_VERSION");
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let wrong: Vec<String> = PLACES
        .iter()
        .filter_map(|(file, pattern)| {
            let text = std::fs::read_to_string(format!("{root}/{file}")).unwrap();
            let want = pattern.replace("{}", version);
            (!text.contains(&want)).then(|| format!("{file}: no {want:?}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "not at version {version}:\n{}",
        wrong.join("\n")
    );
}

/// (page of the manual, text of the English one, text of the zh_TW one): the
/// sentences that say which release is described. `{}` is the version and
/// `{lmdb}` the locked version of `lmdb-master-sys`. Statements that
/// something was run with a release are not here: they change only after
/// running it again.
const SAYS: [(&str, &str, &str); 10] = [
    (
        "README.md",
        "It describes **emfor {}**",
        "**emfor {}** 為準",
    ),
    ("02-quick-start.md", "\nemfor {}\n", "\nemfor {}\n"),
    (
        "18-config-reference.md",
        "Every key emfor {} accepts",
        "emfor {} 接受的每一個 key",
    ),
    (
        "09-clients-c.md",
        "This page describes emfor {}.",
        "本頁以 emfor {} 為準",
    ),
    (
        "09-clients-go.md",
        "This page describes emfor {}.",
        "本頁以 emfor {} 為準",
    ),
    (
        "09-clients-perl.md",
        "This page describes emfor {}.",
        "本頁以 emfor {} 為準",
    ),
    (
        "09-clients-php.md",
        "This page describes emfor {}.",
        "本頁以 emfor {} 為準",
    ),
    (
        "09-clients-python.md",
        "This page describes emfor {}.",
        "本頁以 emfor {} 為準",
    ),
    (
        "09-clients-rust.md",
        "This page describes emfor {}.",
        "本頁以 emfor {} 為準",
    ),
    (
        "09-clients-rust.md",
        "which is {lmdb} for emfor {}:",
        "emfor {} 用的是 {lmdb}",
    ),
];

/// The version of `lmdb-master-sys` in `Cargo.lock`.
fn locked_lmdb() -> String {
    let lock =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
    let (_, rest) = lock
        .split_once("name = \"lmdb-master-sys\"\nversion = \"")
        .expect("Cargo.lock lists lmdb-master-sys");
    rest.split('"').next().unwrap().to_string()
}

#[test]
fn manual_says_which_release_it_describes() {
    let version = env!("CARGO_PKG_VERSION");
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let lmdb = locked_lmdb();
    let mut wrong = Vec::new();
    for (page, en, zh) in SAYS {
        for (dir, pattern) in [("docs/manual", en), ("docs/manual.zh_TW", zh)] {
            let file = format!("{dir}/{page}");
            let text = std::fs::read_to_string(format!("{root}/{file}")).unwrap();
            let want = pattern.replace("{}", version).replace("{lmdb}", &lmdb);
            if !text.contains(&want) {
                wrong.push(format!("{file}: no {want:?}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "not at version {version}:\n{}",
        wrong.join("\n")
    );
}

/// Every version that directly follows `prefix`, with its line number.
fn versions_after<'a>(text: &'a str, prefix: &str) -> Vec<(usize, &'a str)> {
    let mut found = Vec::new();
    for (number, line) in text.lines().enumerate() {
        for (at, _) in line.match_indices(prefix) {
            let rest = &line[at + prefix.len()..];
            let end = rest
                .find(|c: char| !c.is_ascii_digit() && c != '.')
                .unwrap_or(rest.len());
            let version = rest[..end].trim_end_matches('.');
            if version.starts_with(|c: char| c.is_ascii_digit()) {
                found.push((number + 1, version));
            }
        }
    }
    found
}

/// Install commands, package file names and library names in the installing
/// and client pages (and in the two other documents that name the library)
/// carry no other version, also where a page has several of them.
#[test]
fn docs_install_commands_name_the_release() {
    let version = env!("CARGO_PKG_VERSION");
    let major = env!("CARGO_PKG_VERSION_MAJOR");
    // libemfor's soname: the major version, with the minor one while it is 0.
    let soname = if major == "0" {
        format!("0.{}", env!("CARGO_PKG_VERSION_MINOR"))
    } else {
        major.to_string()
    };
    let lmdb = locked_lmdb();
    // (text before a version, the version it must be)
    let forms: [(&str, &str); 9] = [
        ("@v", version),
        ("--branch v", version),
        ("tag = \"v", version),
        ("emfor_", version),
        ("emfor-", version),
        ("--precise ", &lmdb),
        ("libemfor.so.", &soname),
        ("libemfor.", &soname),
        // The deb of the library: libemfor0.Y, with the minor version.
        ("libemfor0.", env!("CARGO_PKG_VERSION_MINOR")),
    ];

    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let mut files = vec![
        "docs/compatibility.md".to_string(),
        "clients/python/README.md".to_string(),
    ];
    for dir in ["docs/manual", "docs/manual.zh_TW"] {
        for entry in std::fs::read_dir(format!("{root}/{dir}")).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name == "04-installing.md" || name.starts_with("09-clients") {
                files.push(format!("{dir}/{name}"));
            }
        }
    }
    files.sort();

    let mut found = [0; 9];
    let mut wrong = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(format!("{root}/{file}")).unwrap();
        for (form, (prefix, want)) in forms.iter().enumerate() {
            for (line, got) in versions_after(&text, prefix) {
                found[form] += 1;
                if got != *want {
                    wrong.push(format!("{file}:{line}: {prefix}{got}, not {want}"));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "not at version {version}:\n{}",
        wrong.join("\n")
    );
    // A form that no document has any more checks nothing: change the list.
    for ((prefix, _), count) in forms.iter().zip(found) {
        assert!(count > 0, "no version after {prefix:?} in {files:?}");
    }
}

/// The FreeBSD port's `Makefile.crates` lists every crates.io package in
/// `Cargo.lock` as `name-version`, in the lock file's order.
#[test]
fn freebsd_port_lists_the_locked_crates() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let lock = std::fs::read_to_string(format!("{root}/Cargo.lock")).unwrap();
    let mut want = Vec::new();
    for package in lock.split("[[package]]").skip(1) {
        let field = |key: &str| {
            package
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix(" = \""))
                .map(|v| v.trim_end_matches('"'))
        };
        if field("source").is_some_and(|s| s.starts_with("registry+")) {
            want.push(format!(
                "{}-{}",
                field("name").unwrap(),
                field("version").unwrap()
            ));
        }
    }
    let crates =
        std::fs::read_to_string(format!("{root}/packages/freebsd/Makefile.crates")).unwrap();
    let got: Vec<&str> = crates
        .trim_start_matches("CARGO_CRATES=")
        .split(|c: char| c.is_whitespace() || c == '\\')
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(
        got, want,
        "packages/freebsd/Makefile.crates does not match Cargo.lock; regenerate it (packages/freebsd/README.md)"
    );
}
