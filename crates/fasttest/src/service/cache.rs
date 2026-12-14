//! Content-addressed hermetic cache key computation (ADR-030).

use std::path::Path;

use fasttest_core::Framework;
use fasttest_store::ManifestEntry;
use sha2::{Digest, Sha256};

/// Whether an adapter can declare an input-complete closure for unit replay.
pub fn is_input_complete(framework: Framework) -> bool {
    matches!(
        framework,
        Framework::Cargo
            | Framework::Nextest
            | Framework::Igl
            | Framework::GoTest
            | Framework::Vitest
            | Framework::Jest
            | Framework::Pytest
    )
}

/// Whether the hermetic cache is enabled: on by default (ADR-034),
/// off with `FASTTEST_CACHE=0` or `--no-cache`.
pub fn enabled(no_cache_flag: bool) -> bool {
    !no_cache_flag
        && std::env::var_os("FASTTEST_CACHE").as_deref() != Some(std::ffi::OsStr::new("0"))
}

/// Digests of the inputs a run reads from outside the manifest walk
/// (lockfiles, toolchain, installed packages). `None` means the run
/// reads something the key cannot see (ADR-034): no hit, no write.
pub fn collect_ignored_inputs(
    root: &Path,
    framework: Framework,
    manifest: &std::collections::BTreeMap<String, ManifestEntry>,
    listing: IgnoredListing,
) -> Option<Vec<(String, String)>> {
    let candidates: &[&str] = match framework {
        Framework::Cargo | Framework::Nextest | Framework::Igl => {
            &["Cargo.lock", "rust-toolchain.toml", "rust-toolchain"]
        }
        Framework::GoTest => &["go.sum", "go.mod", "go.work", "go.work.sum"],
        Framework::Vitest | Framework::Jest => &[
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "node_modules/.package-lock.json",
            "node_modules/.modules.yaml",
            "node_modules/.yarn-integrity",
            ".pnp.cjs",
            ".yarn/install-state.gz",
        ],
        Framework::Pytest => &[
            "uv.lock",
            "poetry.lock",
            "requirements.txt",
            "pyvenv.cfg",
            "pyproject.toml",
            "pytest.ini",
            "setup.cfg",
            "conftest.py",
        ],
        _ => &[],
    };
    let mut out = Vec::new();
    for rel in candidates {
        if let Ok(bytes) = std::fs::read(root.join(rel)) {
            out.push(((*rel).to_owned(), format!("{:x}", Sha256::digest(&bytes))));
        }
    }
    // Gitignored files are outside the manifest walk but tests can
    // read them (fixtures, `.env`, markers).
    out.push(("ignored-files".to_owned(), ignored_files_fp(root, listing)?));
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let env_dir = |var: &str, under_home: &str| {
        std::env::var_os(var)
            .map(std::path::PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(under_home)))
    };
    match framework {
        Framework::Cargo | Framework::Nextest | Framework::Igl => {
            for (rel, text) in manifest_texts(root, manifest, "Cargo.toml") {
                if cargo_path_dep_escapes(&rel, &text) {
                    return None;
                }
            }
            // The rustup proxy binary does not change when the
            // toolchain does; its settings and toolchains dir do.
            if let Some(rustup) = env_dir("RUSTUP_HOME", ".rustup") {
                stat_input(&mut out, &rustup.join("settings.toml"));
                stat_input(&mut out, &rustup.join("toolchains"));
            }
            if let Some(cargo) = env_dir("CARGO_HOME", ".cargo") {
                digest_input(&mut out, &cargo.join("config.toml"));
                digest_input(&mut out, &cargo.join("config"));
            }
        }
        Framework::GoTest => {
            if let Ok(text) = std::fs::read_to_string(root.join("go.mod"))
                && go_replace_escapes(&text)
            {
                return None;
            }
            // An implicit go.work above the root pulls in other modules.
            if root.ancestors().skip(1).any(|a| a.join("go.work").exists()) {
                return None;
            }
        }
        Framework::Vitest | Framework::Jest => {
            let installed = [
                "node_modules/.package-lock.json",
                "node_modules/.modules.yaml",
                "node_modules/.yarn-integrity",
                ".pnp.cjs",
                ".yarn/install-state.gz",
            ];
            if !out.iter().any(|(k, _)| installed.contains(&k.as_str())) {
                return None;
            }
            stat_input(&mut out, &on_path("node")?);
        }
        Framework::Pytest => {
            let mut sites = Vec::new();
            let mut venvs: Vec<std::path::PathBuf> = std::env::var_os("VIRTUAL_ENV")
                .map(Into::into)
                .into_iter()
                .collect();
            venvs.push(root.join(".venv"));
            venvs.push(root.join("venv"));
            for v in &venvs {
                sites.extend(python_dirs(&v.join("lib"), "site-packages"));
                stat_input(&mut out, &v.join("bin/python"));
            }
            if let Some(h) = &home {
                sites.extend(python_dirs(&h.join(".local/lib"), "site-packages"));
            }
            sites.extend(python_dirs(Path::new("/usr/local/lib"), "dist-packages"));
            sites.push(Path::new("/usr/lib/python3/dist-packages").to_path_buf());
            // A site dir's mtime moves on every install, upgrade or
            // uninstall (dist-info entries are added/renamed/removed).
            let before = out.len();
            for dir in sites {
                stat_input(&mut out, &dir);
            }
            if out.len() == before {
                return None;
            }
            for py in ["python3", "python"] {
                if let Some(p) = on_path(py) {
                    stat_input(&mut out, &p);
                }
            }
        }
        _ => {}
    }
    Some(out)
}

/// Tool-owned output and dependency dirs: regenerated by every run or
/// keyed separately (lockfiles, install markers, site-packages).
const OWNED_DIRS: &[&str] = &[
    ".git",
    "target",
    ".igel",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".hypothesis",
    ".tox",
    ".nox",
];

/// The gitignored-file listing, started early so its spawn overlaps
/// the manifest walk. `None` outside git: the manifest walk then
/// already covers every file.
pub struct IgnoredListing(Option<std::io::Result<std::process::Child>>);

/// Start listing every gitignored path. `--directory` reports a wholly
/// ignored dir as one `dir/` entry instead of walking it, so a 200 MB
/// `target/` costs nothing; [`OWNED_DIRS`] are dropped by name and any
/// other ignored dir is walked in [`ignored_files_fp`].
pub fn start_ignored_listing(root: &Path) -> IgnoredListing {
    if !root.join(".git").exists() {
        return IgnoredListing(None);
    }
    let mut cmd = std::process::Command::new("git");
    cmd.args([
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
    ])
    .current_dir(root)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::null());
    IgnoredListing(Some(cmd.spawn()))
}

/// Entries walked inside ignored non-owned dirs before the inputs
/// count as non-hermetic (too large to key on every run).
const IGNORED_WALK_CAP: usize = 2000;

/// Digest of (path, size, mtime) of every listed ignored file, walking
/// listed dirs outside [`OWNED_DIRS`]. `None` when git fails inside a
/// repo or a walk exceeds [`IGNORED_WALK_CAP`].
fn ignored_files_fp(root: &Path, listing: IgnoredListing) -> Option<String> {
    let Some(child) = listing.0 else {
        return Some(String::new());
    };
    let out = child.ok()?.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut h = Sha256::new();
    let mut budget = IGNORED_WALK_CAP;
    for rel in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rel = String::from_utf8_lossy(rel);
        match rel.strip_suffix('/') {
            Some(dir) => {
                let name = dir.rsplit('/').next().unwrap_or(dir);
                if !OWNED_DIRS.contains(&name) {
                    hash_ignored_dir(&mut h, root, dir, &mut budget)?;
                }
            }
            None => hash_ignored_file(&mut h, root, &rel),
        }
    }
    Some(format!("{:x}", h.finalize()))
}

fn hash_ignored_file(h: &mut Sha256, root: &Path, rel: &str) {
    if rel.ends_with(".pyc") {
        return;
    }
    h.update(rel.as_bytes());
    if let Ok(m) = std::fs::symlink_metadata(root.join(rel))
        && let Ok(d) = m
            .modified()
            .map(|t| t.duration_since(std::time::UNIX_EPOCH))
        && let Ok(d) = d
    {
        h.update(format!("\t{}\t{}.{}", m.len(), d.as_secs(), d.subsec_nanos()).as_bytes());
    }
    h.update(b"\n");
}

/// Hash the files under an ignored dir (symlinks not followed),
/// skipping nested [`OWNED_DIRS`]. `None` past the walk budget.
fn hash_ignored_dir(h: &mut Sha256, root: &Path, dir: &str, budget: &mut usize) -> Option<()> {
    let mut entries: Vec<_> = std::fs::read_dir(root.join(dir))
        .ok()?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        *budget = budget.checked_sub(1)?;
        let name = e.file_name().to_string_lossy().into_owned();
        let rel = format!("{dir}/{name}");
        if e.file_type().ok()?.is_dir() {
            if !OWNED_DIRS.contains(&name.as_str()) {
                hash_ignored_dir(h, root, &rel, budget)?;
            }
        } else {
            hash_ignored_file(h, root, &rel);
        }
    }
    Some(())
}

fn on_path(prog: &str) -> Option<std::path::PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(prog))
        .find(|c| c.is_file())
}

/// `<base>/python3*/<leaf>` directories.
fn python_dirs(base: &Path, leaf: &str) -> Vec<std::path::PathBuf> {
    let Ok(rd) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("python3"))
        .map(|e| e.path().join(leaf))
        .filter(|p| p.is_dir())
        .collect()
}

/// Size and mtime (following symlinks) of `p`, when it exists.
fn stat_input(out: &mut Vec<(String, String)>, p: &Path) {
    if let Ok(m) = std::fs::metadata(p)
        && let Ok(t) = m.modified()
        && let Ok(d) = t.duration_since(std::time::UNIX_EPOCH)
    {
        out.push((
            format!("stat:{}", p.display()),
            format!("{}.{}:{}", d.as_secs(), d.subsec_nanos(), m.len()),
        ));
    }
}

fn digest_input(out: &mut Vec<(String, String)>, p: &Path) {
    if let Ok(bytes) = std::fs::read(p) {
        out.push((
            format!("file:{}", p.display()),
            format!("{:x}", Sha256::digest(&bytes)),
        ));
    }
}

/// `(rel, text)` of every manifest file named `name`.
fn manifest_texts(
    root: &Path,
    manifest: &std::collections::BTreeMap<String, ManifestEntry>,
    name: &str,
) -> Vec<(String, String)> {
    manifest
        .keys()
        .filter(|k| *k == name || k.ends_with(&format!("/{name}")))
        .filter_map(|k| Some((k.clone(), std::fs::read_to_string(root.join(k)).ok()?)))
        .collect()
}

/// Whether `target`, relative to the root-relative dir `from_dir`,
/// lexically leaves the root (absolute paths always count as leaving).
fn escapes_root(from_dir: &str, target: &str) -> bool {
    if target.starts_with('/') {
        return true;
    }
    let mut depth: i64 = from_dir.split('/').filter(|c| !c.is_empty()).count() as i64;
    for c in target.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            _ => depth += 1,
        }
    }
    false
}

/// A `path = "..."` dependency (or patch) outside the root.
fn cargo_path_dep_escapes(rel: &str, text: &str) -> bool {
    let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
    text.match_indices("path").any(|(i, _)| {
        let rest = text[i + 4..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            return false;
        };
        let rest = rest.trim_start();
        let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            return false;
        };
        rest[1..]
            .split(q)
            .next()
            .is_some_and(|t| escapes_root(dir, t))
    })
}

/// A `replace ... => <local path>` outside the root.
fn go_replace_escapes(go_mod: &str) -> bool {
    go_mod.lines().any(|l| {
        l.split_once("=>").is_some_and(|(_, rhs)| {
            let t = rhs.split_whitespace().next().unwrap_or("");
            (t.starts_with('.') || t.starts_with('/')) && escapes_root("", t)
        })
    })
}

/// Compute content-addressed cache key for a single unit.
#[allow(dead_code)]
pub fn compute_unit_key(
    scope_key: &str,
    unit: &str,
    manifest: &[ManifestEntry],
    ignored_inputs: &[(String, String)],
) -> String {
    let mut h = Sha256::new();
    h.update(scope_key.as_bytes());
    h.update(b"\0");
    h.update(unit.as_bytes());
    h.update(b"\0");
    for entry in manifest {
        h.update(entry.path.as_bytes());
        h.update(b":");
        h.update(entry.digest.as_bytes());
        h.update(b"\n");
    }
    h.update(b"\0");
    for (path, digest) in ignored_inputs {
        h.update(path.as_bytes());
        h.update(b":");
        h.update(digest.as_bytes());
        h.update(b"\n");
    }
    format!("{:x}", h.finalize())
}

/// Compute content-addressed cache key including environment fingerprint and user args.
///
/// Hashes all process environment variables (sorted, excluding fasttest's own
/// non-semantic control variables) so env-var fault injection never produces
/// a false-green cache hit.
pub fn compute_unit_key_full(
    scope_key: &str,
    unit: &str,
    env_fp: &str,
    user_args: &[std::ffi::OsString],
    manifest: &std::collections::BTreeMap<String, ManifestEntry>,
    ignored_inputs: &[(String, String)],
) -> String {
    let mut env_pairs: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let ks = k.to_string_lossy().into_owned();
            if matches!(
                ks.as_str(),
                "FASTTEST_CACHE" | "FASTTEST_PROFILE" | "XDG_STATE_HOME" | "OLDPWD" | "SHLVL" | "_"
            ) {
                return None;
            }
            Some((ks, v.to_string_lossy().into_owned()))
        })
        .collect();
    env_pairs.sort();
    compute_unit_key_with_env(
        scope_key,
        unit,
        env_fp,
        &env_pairs,
        user_args,
        manifest,
        ignored_inputs,
    )
}

fn compute_unit_key_with_env(
    scope_key: &str,
    unit: &str,
    env_fp: &str,
    env_pairs: &[(String, String)],
    user_args: &[std::ffi::OsString],
    manifest: &std::collections::BTreeMap<String, ManifestEntry>,
    ignored_inputs: &[(String, String)],
) -> String {
    let mut h = Sha256::new();
    // Key version: v2 drops entries that older binaries wrote from
    // rerun passes under the full run's key.
    h.update(b"v2\0");
    h.update(scope_key.as_bytes());
    h.update(b"\0");
    h.update(unit.as_bytes());
    h.update(b"\0");
    h.update(env_fp.as_bytes());
    h.update(b"\0");
    for (k, v) in env_pairs {
        h.update(k.as_bytes());
        h.update(b"=");
        h.update(v.as_bytes());
        h.update(b"\0");
    }
    h.update(b"\0");
    for arg in user_args {
        h.update(arg.to_string_lossy().as_bytes());
        h.update(b"\0");
    }
    for entry in manifest.values() {
        h.update(entry.path.as_bytes());
        h.update(b":");
        h.update(entry.digest.as_bytes());
        h.update(b"\n");
    }
    h.update(b"\0");
    for (path, digest) in ignored_inputs {
        h.update(path.as_bytes());
        h.update(b":");
        h.update(digest.as_bytes());
        h.update(b"\n");
    }
    format!("{:x}", h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_tree_path_inputs_are_non_hermetic() {
        assert!(cargo_path_dep_escapes(
            "Cargo.toml",
            r#"a = { path = "../a" }"#
        ));
        assert!(cargo_path_dep_escapes(
            "crates/x/Cargo.toml",
            "b = { path = '../../../b' }"
        ));
        assert!(!cargo_path_dep_escapes(
            "crates/x/Cargo.toml",
            r#"y = { path = "../y" }"#
        ));
        assert!(!cargo_path_dep_escapes(
            "Cargo.toml",
            r#"members = ["crates/*"]"#
        ));
        assert!(cargo_path_dep_escapes(
            "Cargo.toml",
            r#"z = { path = "/opt/z" }"#
        ));
        assert!(go_replace_escapes("replace example.com/m => ../m\n"));
        assert!(!go_replace_escapes("replace example.com/m => ./m\n"));
        assert!(!go_replace_escapes(
            "replace example.com/m => example.com/n v1.0.0\n"
        ));
    }

    #[test]
    fn pytest_inputs_track_installed_packages() {
        let dir = std::env::temp_dir().join(format!("ft-cache-venv-{}", std::process::id()));
        let site = dir.join(".venv/lib/python3.12/site-packages");
        std::fs::create_dir_all(&site).unwrap_or_else(|e| panic!("mkdir: {e}"));
        std::fs::write(site.join("foo-1.0.dist-info"), "").unwrap_or_else(|e| panic!("w: {e}"));
        let m = std::collections::BTreeMap::new();
        let a = collect_ignored_inputs(&dir, Framework::Pytest, &m, start_ignored_listing(&dir));
        std::fs::rename(
            site.join("foo-1.0.dist-info"),
            site.join("foo-2.0.dist-info"),
        )
        .unwrap_or_else(|e| panic!("mv: {e}"));
        let b = collect_ignored_inputs(&dir, Framework::Pytest, &m, start_ignored_listing(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(a.is_some(), "venv site-packages found");
        assert_ne!(a, b, "package upgrade changes the inputs");
    }

    #[test]
    fn js_without_install_marker_is_non_hermetic() {
        let dir = std::env::temp_dir().join(format!("ft-cache-js-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("node_modules")).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let m = std::collections::BTreeMap::new();
        let r = collect_ignored_inputs(&dir, Framework::Vitest, &m, start_ignored_listing(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r.is_none());
    }

    #[test]
    fn ignored_dirs_are_walked_except_owned_and_capped() {
        let dir = std::env::temp_dir().join(format!("ft-cache-ign-{}", std::process::id()));
        let w = |rel: &str, body: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap_or(&dir))
                .unwrap_or_else(|e| panic!("mkdir: {e}"));
            std::fs::write(p, body).unwrap_or_else(|e| panic!("w: {e}"));
        };
        let git_ok = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir({
                std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
                &dir
            })
            .status()
            .is_ok_and(|s| s.success());
        assert!(git_ok);
        w(".gitignore", "target/\nfixtures/\n");
        w("fixtures/case/data.txt", "ok");
        w("target/debug/out.bin", "a");
        let fp = || ignored_files_fp(&dir, start_ignored_listing(&dir));
        let a = fp();
        w("target/debug/out.bin", "bb");
        let b = fp();
        w("fixtures/case/data.txt", "broken");
        let c = fp();
        for i in 0..=IGNORED_WALK_CAP {
            w(&format!("fixtures/many/f{i}"), "");
        }
        let d = fp();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(a.is_some());
        assert_eq!(a, b, "owned target/ is not keyed");
        assert_ne!(b, c, "a file in an ignored dir is keyed");
        assert!(d.is_none(), "an oversized ignored dir is non-hermetic");
    }

    #[test]
    fn unit_key_changes_when_arbitrary_env_var_changes() {
        let manifest = std::collections::BTreeMap::new();
        let k1 = compute_unit_key_with_env(
            "default",
            "Pytest:Test:pytest:false:false",
            "env1",
            &[("APP_MODE".to_owned(), "ok".to_owned())],
            &[],
            &manifest,
            &[],
        );
        let k2 = compute_unit_key_with_env(
            "default",
            "Pytest:Test:pytest:false:false",
            "env1",
            &[("APP_MODE".to_owned(), "broken".to_owned())],
            &[],
            &manifest,
            &[],
        );
        assert_ne!(k1, k2, "changing any env var must invalidate cache key");
    }
}
