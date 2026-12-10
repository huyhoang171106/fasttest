//! Safe test selection (ADR-009, ARCHITECTURE §6): tree hash from
//! `git ls-files` hashed in Rust (never `git add`/`write-tree`, no
//! `.git` writes, no clean/smudge filters — T1c), baseline = last
//! verified run's manifest per scope key (stored in fasttest-store,
//! survives `git gc`), classifier-first Full triggers with
//! machine-readable reasons (S3), subsets never verified (S1,
//! enforced by the scope kind reaching `RunStatus::derive`), and
//! `plan` returning exactly the selection a run would use (S2).
//!
//! Selectors: Rust graph tier (`cargo metadata` reverse-dependency
//! closure over workspace members), Go graph tier (`go list -deps
//! -test -json` reverse closure), vitest/jest native tier
//! (`vitest related` / jest `--findRelatedTests` argv). pytest has
//! no default selector: affected planning always resolves to Full
//! with a reason.
//!
//! Coverage tier (P7, ADR-024): `--select=coverage` is opt-in only
//! and currently **deferred** — the bench measurement in
//! `docs/verification/bench.md` (VAL-COVISO-003) did not justify
//! exposing a coverage subset, so every coverage request resolves
//! to Full with reason `coverage_tier_deferred` and no coverage
//! map is ever read (stale, missing, or current maps are equally
//! untrusted). Never the default; no repo-config key enables it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fasttest_core::{Evidence, Framework};
use fasttest_store::{ManifestEntry, MetaStatus, RunMeta};
use sha2::{Digest, Sha256};

use crate::adapters::tsc::find_bin;
use crate::config::sha256_hex;

pub const MODULE: &str = "select";

/// ADR-009 item 5: tree-hash work is time-boxed to 2 s.
pub const TREE_HASH_BUDGET: Duration = Duration::from_secs(2);

/// P7 coverage tier deferral reason (ADR-024): emitted on every
/// Full selection produced for an explicit `--select=coverage`
/// request. The subset tier is not exposed.
pub const COVERAGE_DEFERRED_REASON: &str = "coverage_tier_deferred";

/// Runner cache dirs churn on every execution; hashing them would
/// make the tree hash stale after any run (same set the P1 status
/// hash used).
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".fasttest",
    ".igel",
    "target",
    "node_modules",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".cache",
    ".venv",
    "venv",
];

fn skipped(rel: &str) -> bool {
    rel.split('/').any(|seg| SKIP_DIRS.contains(&seg))
}

// ---------------------------------------------------------------------------
// Tree manifest / hash

/// A hashed snapshot of the working tree at selection time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeSnapshot {
    /// Root-relative path -> manifest entry, sorted by path.
    pub entries: BTreeMap<String, ManifestEntry>,
    /// sha256 over the sorted `(path, mode, digest)` entries.
    pub tree_hash: String,
    /// `git ls-files` succeeded (worktree/submodule safe).
    pub is_git: bool,
    /// The 2 s budget expired before hashing finished; `entries`
    /// is partial and MUST NOT be diffed into a subset.
    pub timed_out: bool,
    /// A listed file could not be read; doubt resolves to Full.
    pub incomplete: bool,
}

/// Hash one regular file with a deadline check per chunk.
fn hash_file(path: &Path, deadline: Instant) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(sha256_hex(&hasher.finalize()))
}

fn file_mode(meta: &std::fs::Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        i64::from(meta.mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0o644
    }
}

/// List tracked + untracked (non-ignored) files via
/// `git ls-files` (read-only; runs no filters), or walk the tree
/// when `root` is not a git worktree.
fn list_files(root: &Path) -> (Vec<String>, bool) {
    let listed = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output();
    if let Ok(out) = listed
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut files: Vec<String> = text
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .filter(|rel| !skipped(rel) && root.join(rel).symlink_metadata().is_ok())
            .collect();
        files.sort();
        return (files, true);
    }
    // Not a git repo: bounded walk (same skip set).
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() && !path.is_symlink() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    (out, false)
}

/// Walk a submodule directory (an `ls-files` entry that is a
/// directory on disk), collecting Rust-side hashed entries with
/// the submodule prefix. Never recurses into filter execution.
fn walk_submodule(root: &Path, prefix: &str, out: &mut Vec<String>) {
    let base = root.join(prefix);
    let mut stack: Vec<PathBuf> = vec![base];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() && !path.is_symlink() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

/// Compute the tree manifest for `root` within `budget`
/// (ADR-009 items 1-3): `git ls-files` for the file list, then
/// per-file `(rel_path, mode, symlink-target | sha256(content))`
/// hashed in Rust. On budget expiry the snapshot is marked
/// `timed_out` with partial entries.
pub fn compute_manifest(root: &Path, budget: Duration) -> TreeSnapshot {
    let deadline = Instant::now() + budget;
    let (mut files, is_git) = list_files(root);
    // Submodule entries appear as directories: expand them in
    // Rust (still no filters, no `.git` writes).
    let mut expanded: Vec<String> = Vec::with_capacity(files.len());
    for rel in files.drain(..) {
        let path = root.join(&rel);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => walk_submodule(root, &rel, &mut expanded),
            _ => expanded.push(rel),
        }
    }
    expanded.sort();
    expanded.dedup();
    let mut entries: BTreeMap<String, ManifestEntry> = BTreeMap::new();
    let mut incomplete = false;
    for rel in &expanded {
        if Instant::now() >= deadline {
            return TreeSnapshot {
                entries,
                tree_hash: String::new(),
                is_git,
                timed_out: true,
                incomplete,
            };
        }
        let path = root.join(rel);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            incomplete = true;
            continue;
        };
        let entry = if meta.file_type().is_symlink() {
            match std::fs::read_link(&path) {
                Ok(target) => Some(ManifestEntry {
                    path: rel.clone(),
                    mode: 0o120000,
                    digest: sha256_hex(format!("link:{}", target.to_string_lossy()).as_bytes()),
                }),
                Err(_) => None,
            }
        } else if meta.is_file() {
            hash_file(&path, deadline).map(|digest| ManifestEntry {
                path: rel.clone(),
                mode: file_mode(&meta),
                digest,
            })
        } else {
            continue;
        };
        match entry {
            Some(e) => {
                entries.insert(rel.clone(), e);
            }
            None => {
                if Instant::now() >= deadline {
                    return TreeSnapshot {
                        entries,
                        tree_hash: String::new(),
                        is_git,
                        timed_out: true,
                        incomplete,
                    };
                }
                incomplete = true;
            }
        }
    }
    let mut acc = String::new();
    for e in entries.values() {
        acc.push_str(&e.path);
        acc.push('\0');
        acc.push_str(&format!("{:o}", e.mode));
        acc.push('\0');
        acc.push_str(&e.digest);
        acc.push('\n');
    }
    TreeSnapshot {
        entries,
        tree_hash: sha256_hex(acc.as_bytes()),
        is_git,
        timed_out: false,
        incomplete,
    }
}

/// Tree hash for `status`/run records: `None` when hashing timed
/// out or was incomplete (never a partial hash presented as truth).
pub fn tree_hash(root: &Path) -> Option<String> {
    let snap = compute_manifest(root, TREE_HASH_BUDGET);
    if snap.timed_out || snap.incomplete {
        None
    } else {
        Some(snap.tree_hash)
    }
}

// ---------------------------------------------------------------------------
// Change set

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
    /// Content digest on the current side (Added/Modified), used
    /// for rename pairing against deleted digests.
    pub digest: Option<String>,
}

fn entries_map(manifests: &[ManifestEntry]) -> BTreeMap<String, ManifestEntry> {
    manifests
        .iter()
        .map(|e| (e.path.clone(), e.clone()))
        .collect()
}

/// Manifest diff: baseline (last verified run) vs current tree.
pub fn diff_baseline(
    baseline: &BTreeMap<String, ManifestEntry>,
    current: &TreeSnapshot,
) -> Vec<Change> {
    let mut out = Vec::new();
    for (path, cur) in &current.entries {
        match baseline.get(path) {
            None => out.push(Change {
                path: path.clone(),
                kind: ChangeKind::Added,
                digest: Some(cur.digest.clone()),
            }),
            Some(base) if base.digest != cur.digest || base.mode != cur.mode => {
                out.push(Change {
                    path: path.clone(),
                    kind: ChangeKind::Modified,
                    digest: Some(cur.digest.clone()),
                });
            }
            _ => {}
        }
    }
    for (path, base) in baseline {
        if !current.entries.contains_key(path) {
            out.push(Change {
                path: path.clone(),
                kind: ChangeKind::Deleted,
                digest: Some(base.digest.clone()),
            });
        }
    }
    out
}

/// Rename pairs: a deleted path and an added path sharing a
/// digest. Returns `(deleted_path, added_path)` pairs.
fn rename_pairs(changes: &[Change]) -> Vec<(String, String)> {
    let mut added_by_digest: HashMap<String, Vec<String>> = HashMap::new();
    for c in changes.iter().filter(|c| c.kind == ChangeKind::Added) {
        if let Some(d) = &c.digest {
            added_by_digest
                .entry(d.clone())
                .or_default()
                .push(c.path.clone());
        }
    }
    let mut pairs = Vec::new();
    for c in changes.iter().filter(|c| c.kind == ChangeKind::Deleted) {
        if let Some(d) = &c.digest
            && let Some(cands) = added_by_digest.get_mut(d)
            && !cands.is_empty()
        {
            // Deterministic: candidates were collected in diff
            // order (sorted paths).
            pairs.push((c.path.clone(), cands.remove(0)));
        }
    }
    pairs
}

// ---------------------------------------------------------------------------
// Glob matching (`always_full_globs`, go:embed targets)

/// Minimal glob matcher: `**` spans path segments, `*`/`?` stay
/// within a segment.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let segs: Vec<&str> = path.split('/').collect();
    glob_segments(&pat, &segs)
}

fn glob_segments(pat: &[&str], segs: &[&str]) -> bool {
    if pat.is_empty() {
        return segs.is_empty();
    }
    if pat[0] == "**" {
        // Zero or more segments.
        for skip in 0..=segs.len() {
            if glob_segments(&pat[1..], &segs[skip..]) {
                return true;
            }
        }
        return false;
    }
    if segs.is_empty() {
        return false;
    }
    segment_match(pat[0], segs[0]) && glob_segments(&pat[1..], &segs[1..])
}

fn segment_match(pat: &str, seg: &str) -> bool {
    // Classic glob DP over chars.
    let p: Vec<char> = pat.chars().collect();
    let s: Vec<char> = seg.chars().collect();
    let mut dp = vec![vec![false; s.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=s.len() {
            dp[i][j] = match p[i - 1] {
                '*' => dp[i - 1][j] || dp[i][j - 1],
                '?' => dp[i - 1][j - 1],
                c => c == s[j - 1] && dp[i - 1][j - 1],
            };
        }
    }
    dp[p.len()][s.len()]
}

// ---------------------------------------------------------------------------
// Scope key (ADR-009): sha256(root-relative cwd, normalized argv
// sans verbosity/user filters, adapter, env allowlist, tool
// versions). Stored as the run's `scope_key`; the baseline lookup
// keys on it exactly per scope. (`env_fp` is the pure environment
// fingerprint from [`env_fingerprint`], ADR-011.)

/// Flags (with separate values) that are user test filters: they
/// never change the baseline identity.
const FILTER_VALUE_FLAGS: &[&str] = &[
    "-k",
    "--keyword",
    "-t",
    "--testNamePattern",
    "--deselect",
    "-run",
    "--run",
    "-m",
    "--marker",
    "-E",
    "--filter-expr",
];

/// Flags whose value IS part of the normalized argv identity.
const KEEP_VALUE_FLAGS: &[&str] = &[
    "-p",
    "--package",
    "-F",
    "--features",
    "--profile",
    "--target",
    "--jobs",
    "-j",
    "--exclude",
    "--color",
];

fn is_verbosity(token: &str) -> bool {
    matches!(token, "-q" | "--quiet" | "-v" | "--verbose" | "--no-color")
        || token.starts_with("--color")
        || (token.len() > 1
            && token.starts_with('-')
            && !token.starts_with("--")
            && token[1..].chars().all(|c| c == 'q' || c == 'v'))
}

/// Normalize user args for the scope key: drop verbosity flags,
/// user test filters (flag + value), everything after `--`, and
/// positional tokens (test-name/file filters). Values of kept
/// value-flags survive.
pub fn normalize_argv(user_args: &[OsString]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < user_args.len() {
        let token = user_args[i].to_string_lossy().into_owned();
        if token == "--" {
            break;
        }
        if !token.starts_with('-') {
            // Positional: a user filter (or a dropped value).
            i += 1;
            continue;
        }
        let name = token.split('=').next().unwrap_or(&token).to_owned();
        if is_verbosity(&name) || is_verbosity(&token) {
            i += 1;
            continue;
        }
        if FILTER_VALUE_FLAGS.contains(&name.as_str()) {
            i += if token.contains('=') { 1 } else { 2 };
            continue;
        }
        out.push(token.clone());
        if KEEP_VALUE_FLAGS.contains(&name.as_str())
            && !token.contains('=')
            && let Some(v) = user_args.get(i + 1)
        {
            out.push(v.to_string_lossy().into_owned());
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

/// Tool version first line for the scope key (best effort; empty
/// when the tool cannot be probed).
fn tool_version(root: &Path, framework: Framework) -> String {
    let argv: Vec<String> = match framework {
        Framework::Cargo => vec!["cargo".into(), "--version".into()],
        Framework::Nextest => vec!["cargo".into(), "nextest".into(), "--version".into()],
        Framework::Igl => vec!["igl".into(), "--version".into()],
        Framework::Pytest => vec!["pytest".into(), "--version".into()],
        Framework::Vitest => vec![
            find_bin(root, "vitest").to_string_lossy().into_owned(),
            "--version".into(),
        ],
        Framework::Jest => vec![
            find_bin(root, "jest").to_string_lossy().into_owned(),
            "--version".into(),
        ],
        Framework::GoTest => vec!["go".into(), "version".into()],
        Framework::Tsc => vec![
            find_bin(root, "tsc").to_string_lossy().into_owned(),
            "--version".into(),
        ],
        _ => Vec::new(),
    };
    if argv.is_empty() {
        return String::new();
    }
    match std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(root)
        .output()
    {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

/// Resolve a program name on PATH (the toolchain dir ADR-009
/// keys on, without keying on PATH noise).
fn which_tool(root: &Path, framework: Framework) -> String {
    let prog: String = match framework {
        Framework::Cargo | Framework::Nextest => "cargo".to_owned(),
        Framework::Igl => "igl".to_owned(),
        Framework::Pytest => "pytest".to_owned(),
        Framework::Vitest => return find_bin(root, "vitest").to_string_lossy().into_owned(),
        Framework::Jest => return find_bin(root, "jest").to_string_lossy().into_owned(),
        Framework::GoTest => "go".to_owned(),
        Framework::Tsc => return find_bin(root, "tsc").to_string_lossy().into_owned(),
        _ => String::new(),
    };
    if prog.is_empty() {
        return String::new();
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&prog);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    prog
}

/// Env allowlist entries for the scope key: the ADR-009 list plus
/// configured extras (`[redact] env_allowlist` names). `PATH`
/// itself is represented by the resolved tool binary (see
/// [`which_tool`]), so PATH-order noise does not churn baselines.
fn env_allowlist_entries(extra: &[String]) -> Vec<String> {
    let mut names: Vec<String> = [
        "PYTHONPATH",
        "NODE_OPTIONS",
        "RUSTFLAGS",
        "GOFLAGS",
        "VIRTUAL_ENV",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let mut cargo: Vec<String> = std::env::vars_os()
        .filter(|(k, _)| k.to_string_lossy().starts_with("CARGO_"))
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    cargo.sort();
    names.extend(cargo);
    names.extend(extra.iter().cloned());
    names.sort();
    names.dedup();
    names
        .iter()
        .map(|n| match std::env::var(n) {
            Ok(v) => format!("{n}={v}"),
            Err(_) => format!("{n}="),
        })
        .collect()
}

/// Resolved tool binary + version line (`<bin>@<version>`), the
/// tool component of both the scope key and `env_fp`. Spawns the
/// tool's version probe, so callers compute it once per run and
/// pass it to [`scope_key`] and [`env_fingerprint`].
pub fn tool_identity(root: &Path, framework: Framework) -> String {
    let tool = tool_version(root, framework);
    let toolbin = which_tool(root, framework);
    if toolbin.is_empty() {
        tool
    } else {
        format!("{toolbin}@{tool}")
    }
}

/// Cached variant of [`tool_identity`] keyed by the resolved binary's
/// `(path, mtime, size)` in `cache_dir`. Avoids spawning a version
/// probe subprocess (`pytest --version`, `go version`, etc.) on every
/// warm run while invalidating immediately if the binary changes.
pub fn tool_identity_cached(root: &Path, framework: Framework, cache_dir: &Path) -> String {
    let toolbin = which_tool(root, framework);
    if toolbin.is_empty() {
        return tool_version(root, framework);
    }
    // Nextest uses `cargo nextest --version`; only cache when we can stat the resolved binary.
    let stat_key = std::fs::metadata(&toolbin).ok().and_then(|m| {
        let mtime = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(format!(
            "{}\t{}\t{}\t{}",
            toolbin,
            mtime.as_secs(),
            mtime.subsec_nanos(),
            m.len()
        ))
    });
    let cache_file = cache_dir.join(format!("tool_ver_{framework:?}.txt"));
    if let Some(ref key) = stat_key
        && let Ok(content) = std::fs::read_to_string(&cache_file)
        && let Some((cached_key, cached_ver)) = content.split_once('\n')
        && cached_key == key
    {
        let ver = cached_ver.trim();
        return format!("{toolbin}@{ver}");
    }
    let ver = tool_version(root, framework);
    if let Some(ref key) = stat_key {
        let _ = std::fs::write(&cache_file, format!("{key}\n{ver}\n"));
    }
    format!("{toolbin}@{ver}")
}

/// The ADR-009 scope key (stored as `scope_key`). `tool` is
/// [`tool_identity`] for the run's framework.
pub fn scope_key(
    framework: Framework,
    user_args: &[OsString],
    extra_env: &[String],
    tool: &str,
) -> String {
    let adapter = serde_json::to_string(&framework)
        .unwrap_or_default()
        .trim_matches('"')
        .to_owned();
    scope_key_with(
        "",
        &adapter,
        &normalize_argv(user_args),
        &env_allowlist_entries(extra_env),
        tool,
    )
}

/// Pure environment fingerprint (ADR-011 flaky rule): sha256 over
/// the resolved tool binary+version and the ADR-009 env allowlist
/// entries — deliberately excluding argv/cwd/scope identity, so
/// two runs of the same suite under different test filters share
/// an `env_fp` while a toolchain/env change does not. Stored as
/// the run's `env_fp` (the scope key lives in `scope_key`).
pub fn env_fingerprint(tool: &str, extra_env: &[String]) -> String {
    let mut parts: Vec<String> = vec![format!("tool:{tool}")];
    parts.extend(
        env_allowlist_entries(extra_env)
            .iter()
            .map(|e| format!("env:{e}")),
    );
    sha256_hex(parts.join("\0").as_bytes())
}

/// Current git HEAD (`git rev-parse HEAD`, read-only; never a
/// filter or index write — T1c). `None` outside a git repo or on
/// any failure. Recorded on the run for ADR-011 ancestor checks.
pub fn git_head(root: &Path) -> Option<String> {
    if let Some(head) = git_head_fast(root) {
        return Some(head);
    }
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if head.is_empty() { None } else { Some(head) }
}

/// Fast path for `git rev-parse HEAD`: read `.git/HEAD` directly (and follow
/// `ref: ...` if the loose ref file exists) to avoid spawning `git` on every run.
fn git_head_fast(root: &Path) -> Option<String> {
    let git_dir = root.join(".git");
    if !git_dir.is_dir() {
        return None;
    }
    let head_raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head_raw.trim();
    if let Some(ref_path) = head.strip_prefix("ref:") {
        let ref_rel = ref_path.trim();
        let ref_file = git_dir.join(ref_rel);
        let sha = std::fs::read_to_string(ref_file).ok()?;
        let sha = sha.trim();
        if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(sha.to_owned());
        }
        return None;
    }
    if head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(head.to_owned());
    }
    None
}

fn scope_key_with(
    root_rel_cwd: &str,
    adapter: &str,
    argv: &[String],
    env: &[String],
    tool_version: &str,
) -> String {
    let mut parts: Vec<String> = vec![
        format!("cwd:{root_rel_cwd}"),
        format!("adapter:{adapter}"),
        format!("tool:{tool_version}"),
    ];
    parts.extend(argv.iter().map(|a| format!("argv:{a}")));
    parts.extend(env.iter().map(|e| format!("env:{e}")));
    sha256_hex(parts.join("\0").as_bytes())
}

// ---------------------------------------------------------------------------
// Selection result

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Graph,
    Native,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Graph => "graph",
            Tier::Native => "native",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    Full {
        reasons: Vec<String>,
    },
    Subset {
        tier: Tier,
        reasons: Vec<String>,
        /// Selected packages (graph) or files (native).
        selected: Vec<String>,
        /// Framework-shaped selector argv injected at plan time.
        selector_args: Vec<String>,
    },
}

impl Selection {
    pub fn is_full(&self) -> bool {
        matches!(self, Selection::Full { .. })
    }

    pub fn reasons(&self) -> &[String] {
        match self {
            Selection::Full { reasons } => reasons,
            Selection::Subset { reasons, .. } => reasons,
        }
    }

    pub fn tier(&self) -> Option<Tier> {
        match self {
            Selection::Full { .. } => None,
            Selection::Subset { tier, .. } => Some(*tier),
        }
    }

    /// Selector argv for a subset; empty for Full.
    pub fn selector_args(&self) -> &[String] {
        match self {
            Selection::Full { .. } => &[],
            Selection::Subset { selector_args, .. } => selector_args,
        }
    }

    pub fn selected(&self) -> &[String] {
        match self {
            Selection::Full { .. } => &[],
            Selection::Subset { selected, .. } => selected,
        }
    }

    /// CONTRACTS §2 `status.scope` object. Full selections from
    /// the classifier always carry `reasons` (S3).
    pub fn scope_json(&self) -> serde_json::Value {
        match self {
            Selection::Full { reasons } => {
                serde_json::json!({"kind": "full", "reasons": reasons})
            }
            Selection::Subset {
                tier,
                reasons,
                selected,
                ..
            } => serde_json::json!({
                "kind": "affected",
                "tier": tier.as_str(),
                "reasons": reasons,
                "selected": selected,
            }),
        }
    }
}

/// `[select]` configuration inputs (from `fasttest.toml`).
#[derive(Debug, Clone)]
pub struct SelectCfg {
    pub always_full_globs: Vec<String>,
    pub max_changed_ratio: f64,
}

impl Default for SelectCfg {
    fn default() -> Self {
        Self {
            always_full_globs: Vec::new(),
            max_changed_ratio: 0.30,
        }
    }
}

/// Inputs to [`compute_selection`].
pub struct SelectionInput {
    pub root: PathBuf,
    pub framework: Framework,
    pub user_args: Vec<OsString>,
    /// `--base <run>` explicit baseline (never a git ref).
    pub base_ref: Option<String>,
    /// `--select=coverage` explicitly requested (P7). The tier is
    /// deferred (ADR-024): opt-in always resolves to Full with
    /// reason `coverage_tier_deferred`; never set by default or
    /// by repo config.
    pub coverage_opt_in: bool,
    pub cfg: SelectCfg,
    /// Extra env-allowlist names for the scope key.
    pub extra_env: Vec<String>,
    /// [`tool_identity`] for `framework`.
    pub tool: String,
}

/// Everything a caller needs from one selection computation:
/// the selection itself (shared verbatim by plan/run/explain —
/// S2), the change set, and diagnostics for the plan payload.
#[derive(Debug)]
pub struct SelectionOutcome {
    pub selection: Selection,
    pub changed: Vec<Change>,
    pub snapshot: TreeSnapshot,
    pub baseline_run: Option<String>,
    pub scope_key: String,
    /// Warning codes (`tree_hash_timeout`, `baseline_missing`,
    /// `selection_full_fallback`).
    pub warnings: Vec<String>,
}

struct Baseline {
    run_id: String,
    entries: BTreeMap<String, ManifestEntry>,
    evidence_below_parsed: bool,
}

/// Resolve a run reference against metas (unique prefix ≥1 char of
/// the ULID as stored, or `last`); validation elsewhere enforces
/// the ≥6 contract rule for user input.
fn find_meta<'a>(metas: &'a [RunMeta], reference: &str) -> Option<&'a RunMeta> {
    if reference == "last" {
        return metas.iter().max_by_key(|m| m.started_at);
    }
    let hits: Vec<&RunMeta> = metas
        .iter()
        .filter(|m| m.run_id.as_str().starts_with(reference))
        .collect();
    if hits.len() == 1 {
        hits[0].into()
    } else {
        None
    }
}

/// Baseline manifest + why-not, per ADR-009 item 4: the last
/// **verified** run for the scope key (explicit `--base` uses
/// that run's manifest as given).
fn resolve_baseline(
    metas: &[RunMeta],
    key: &str,
    base_ref: Option<&str>,
) -> (Option<Baseline>, Option<String>) {
    let evidence_of = |m: &RunMeta| -> bool {
        match &m.status {
            MetaStatus::Done { derive_input, .. } => derive_input.min_evidence < Evidence::Parsed,
            _ => true,
        }
    };
    if let Some(reference) = base_ref {
        let Some(meta) = find_meta(metas, reference) else {
            return (None, Some("baseline_missing".to_owned()));
        };
        if meta.manifests.is_empty() {
            return (None, Some("baseline_missing".to_owned()));
        }
        return (
            Some(Baseline {
                run_id: meta.run_id.as_str().to_owned(),
                entries: entries_map(&meta.manifests),
                evidence_below_parsed: evidence_of(meta),
            }),
            None,
        );
    }
    let mut best: Option<&RunMeta> = None;
    for meta in metas {
        // Baseline identity is the scope key (ADR-009). Pre-P6
        // metas stored the key in `env_fp` instead (their
        // `scope_key` column held a coarse literal), so accept
        // either column for backward compatibility; `env_fp`
        // now carries the pure ADR-011 environment fingerprint,
        // which cannot collide with a scope key in practice.
        if meta.scope_key != key && meta.env_fp != key {
            continue;
        }
        if !matches!(meta.status, MetaStatus::Done { verified: true, .. }) {
            continue;
        }
        if best.is_none_or(|b| meta.started_at >= b.started_at) {
            best = Some(meta);
        }
    }
    let Some(meta) = best else {
        return (None, Some("no_baseline".to_owned()));
    };
    if meta.manifests.is_empty() {
        return (None, Some("baseline_missing".to_owned()));
    }
    (
        Some(Baseline {
            run_id: meta.run_id.as_str().to_owned(),
            entries: entries_map(&meta.manifests),
            evidence_below_parsed: evidence_of(meta),
        }),
        None,
    )
}

// ---------------------------------------------------------------------------
// Classifier (ADR-009 Full triggers, S3)

const LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "go.sum",
    "uv.lock",
    "poetry.lock",
    "Pipfile.lock",
    "composer.lock",
    "Gemfile.lock",
];

const TOOLCHAINS: &[&str] = &[
    "rust-toolchain",
    "rust-toolchain.toml",
    ".tool-versions",
    ".nvmrc",
    ".node-version",
    ".go-version",
    "mise.toml",
];

const CI_FILES: &[&str] = &[
    ".gitlab-ci.yml",
    "Jenkinsfile",
    "azure-pipelines.yml",
    "bitbucket-pipelines.yml",
    ".travis.yml",
];

const CONFIG_STEMS: &[&str] = &[
    "vitest.config.",
    "vitest.setup.",
    "vite.config.",
    "jest.config.",
    "jest.setup.",
    "setupTests.",
    "babel.config.",
    "swc.config.",
    "playwright.config.",
    "next.config.",
    "go.work",
];

const SOURCE_EXTS: &[&str] = &[
    "rs", "go", "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "py", "vue", "svelte",
    "java", "kt", "scala", "rb", "php", "c", "h", "cc", "cpp", "hpp", "cs", "swift", "m", "mm",
];

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn extension(path: &str) -> &str {
    let base = basename(path);
    match base.rfind('.') {
        Some(i) if i > 0 => &base[i + 1..],
        _ => "",
    }
}

fn is_source(path: &str) -> bool {
    SOURCE_EXTS.contains(&extension(path))
}

/// Content-derived trigger flags for changed files that exist in
/// the current tree: `include_*!` in Rust, `//go:embed` in Go,
/// and files matched by a `go:embed` directive anywhere in the
/// module's Go sources.
#[derive(Default)]
struct ContentFlags {
    /// Changed files containing `include_*!`, plus changed files
    /// that are the literal target of an `include_*!` anywhere in
    /// the snapshot's `.rs` files (target-only changes, where the
    /// including file itself is unchanged).
    include_targets: BTreeSet<String>,
    /// Changed files containing a `//go:embed` directive.
    embed_directive_files: BTreeSet<String>,
    /// Changed files referenced by some `//go:embed` directive.
    embed_targets: BTreeSet<String>,
}

fn read_bounded(path: &Path, cap: usize) -> Option<String> {
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(cap as u64)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Lexically resolve an `include_*!` literal `target` against the
/// directory of `includer` (both root-relative, `/`-separated),
/// folding `.`/`..` segments. Absolute targets never match a
/// root-relative changed path, so they resolve to `None`.
fn resolve_include_target(includer: &str, target: &str) -> Option<String> {
    if target.is_empty() || target.starts_with('/') {
        return None;
    }
    let mut segs: Vec<&str> = match includer.rfind('/') {
        Some(i) => includer[..i].split('/').filter(|s| !s.is_empty()).collect(),
        None => Vec::new(),
    };
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if segs.last().is_some_and(|s| *s != "..") {
                    segs.pop();
                } else {
                    segs.push("..");
                }
            }
            _ => segs.push(seg),
        }
    }
    if segs.is_empty() {
        return None;
    }
    Some(segs.join("/"))
}

/// Parse the string literal starting at `rest` (just past the
/// opening `(` of an `include_*!` call, leading whitespace
/// already skipped): a plain `"..."` or a raw `r"..."` /
/// `r#"..."#` literal. Returns the literal contents.
fn parse_include_literal(rest: &str) -> Option<String> {
    let bytes = rest.as_bytes();
    if bytes.first() == Some(&b'"') {
        let mut out = String::new();
        let mut chars = rest[1..].chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.push(chars.next()?),
                '"' => return Some(out),
                _ => out.push(c),
            }
        }
        return None;
    }
    if bytes.first() == Some(&b'r') {
        let hashes = rest[1..].bytes().take_while(|b| *b == b'#').count();
        let open = 1 + hashes;
        if bytes.get(open) != Some(&b'"') {
            return None;
        }
        let body = &rest[open + 1..];
        let close = format!("\"{}", "#".repeat(hashes));
        return body.split(&close).next().map(str::to_owned);
    }
    None
}

/// Root-relative targets of every literal `include!` /
/// `include_str!` / `include_bytes!` call in `content` (the unit
/// tests pin the whitespace and raw-string forms).
fn include_targets_in(content: &str, includer: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = content;
    while let Some(at) = rest.find("include") {
        let tail = &rest[at + "include".len()..];
        let after = if let Some(t) = tail.strip_prefix("_str!") {
            t
        } else if let Some(t) = tail.strip_prefix("_bytes!") {
            t
        } else if let Some(t) = tail.strip_prefix('!') {
            t
        } else {
            rest = &rest[at + "include".len()..];
            continue;
        };
        rest = after;
        let after = after.trim_start();
        let Some(after) = after.strip_prefix('(') else {
            continue;
        };
        if let Some(target) = parse_include_literal(after.trim_start())
            && let Some(resolved) = resolve_include_target(includer, &target)
        {
            targets.push(resolved);
        }
    }
    targets
}

fn content_flags(
    root: &Path,
    framework: Framework,
    changed: &[Change],
    snapshot: &TreeSnapshot,
) -> ContentFlags {
    let mut flags = ContentFlags::default();
    for change in changed {
        if change.kind == ChangeKind::Deleted {
            continue;
        }
        let Some(content) = read_bounded(&root.join(&change.path), 512 * 1024) else {
            continue;
        };
        match extension(&change.path) {
            "rs" => {
                if content.contains("include!(")
                    || content.contains("include_str!(")
                    || content.contains("include_bytes!(")
                {
                    flags.include_targets.insert(change.path.clone());
                }
            }
            "go" if content.contains("//go:embed") => {
                flags.embed_directive_files.insert(change.path.clone());
            }
            _ => {}
        }
    }
    if matches!(
        framework,
        Framework::Cargo | Framework::Nextest | Framework::Igl
    ) {
        // Mirror of the go:embed scan below, for Rust: collect the
        // literal targets of every include_*! in the snapshot's
        // .rs files (bounded, like the Go scan), so a target-only
        // change — helper.rs / data.txt edited while the including
        // file is unchanged — forces Full instead of slipping into
        // the cargo-graph subset (VAL-SELECT-001).
        let mut targets: HashSet<String> = HashSet::new();
        let mut scanned = 0usize;
        let mut capped = false;
        for path in snapshot.entries.keys() {
            if extension(path) != "rs" {
                continue;
            }
            if scanned >= 2048 {
                capped = true;
                break;
            }
            scanned += 1;
            let Some(content) = read_bounded(&root.join(path), 512 * 1024) else {
                continue;
            };
            if !content.contains("include") {
                continue;
            }
            targets.extend(include_targets_in(&content, path));
        }
        for change in changed {
            if capped || targets.contains(&change.path) {
                flags.include_targets.insert(change.path.clone());
            }
        }
    }
    if framework == Framework::GoTest {
        // Collect embed target patterns from every tracked .go
        // file (bounded), then match changed paths against them.
        let mut patterns: Vec<String> = Vec::new();
        let mut scanned = 0usize;
        let mut capped = false;
        for path in snapshot.entries.keys() {
            if extension(path) != "go" {
                continue;
            }
            if scanned >= 2048 {
                capped = true;
                break;
            }
            scanned += 1;
            let Some(content) = read_bounded(&root.join(path), 256 * 1024) else {
                continue;
            };
            let dir = match path.rfind('/') {
                Some(i) => &path[..i],
                None => "",
            };
            for line in content.lines() {
                let Some(rest) = line.split("//go:embed").nth(1) else {
                    continue;
                };
                for tok in rest.split_whitespace() {
                    let tok = tok.trim().trim_matches('"');
                    let tok = tok.strip_prefix("all:").unwrap_or(tok);
                    if tok.is_empty() || tok.starts_with('-') {
                        continue;
                    }
                    patterns.push(if dir.is_empty() {
                        tok.to_owned()
                    } else {
                        format!("{dir}/{tok}")
                    });
                }
            }
        }
        if capped || !patterns.is_empty() {
            for change in changed {
                if capped
                    || patterns.iter().any(|p| {
                        glob_match(p, &change.path)
                            || change.path == *p
                            || change.path.starts_with(&format!("{p}/"))
                    })
                {
                    flags.embed_targets.insert(change.path.clone());
                }
            }
        }
    }
    flags
}

fn push_reason(reasons: &mut Vec<String>, reason: String) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

/// Classifier-first Full triggers over the change set (ADR-009
/// list). Returns every applicable reason; empty means the
/// selector stage may map the changes to a subset.
#[allow(clippy::too_many_arguments)]
fn classify_triggers(
    framework: Framework,
    changes: &[Change],
    baseline_sources: usize,
    cfg: &SelectCfg,
    flags: &ContentFlags,
) -> Vec<String> {
    let mut reasons: Vec<String> = Vec::new();
    let renames = rename_pairs(changes);
    let renamed_sources: HashSet<&str> = renames.iter().map(|(old, _)| old.as_str()).collect();
    let mut changed_sources = 0usize;
    for change in changes {
        let path = &change.path;
        let base = basename(path);
        if let Some(glob) = cfg.always_full_globs.iter().find(|g| glob_match(g, path)) {
            push_reason(&mut reasons, format!("always_full_glob:{glob}:{path}"));
        }
        if LOCKFILES.contains(&base) || base.ends_with(".lock") {
            push_reason(&mut reasons, format!("lockfile_changed:{path}"));
        }
        if TOOLCHAINS.contains(&base) {
            push_reason(&mut reasons, format!("toolchain_changed:{path}"));
        }
        if path.starts_with(".github/")
            || path.starts_with(".circleci/")
            || path.starts_with(".gitlab/")
            || CI_FILES.contains(&base)
        {
            push_reason(&mut reasons, format!("ci_config_changed:{path}"));
        }
        if base == ".env"
            || base.starts_with(".env.")
            || base.ends_with(".env") && base.starts_with('.')
        {
            push_reason(&mut reasons, format!("env_file_changed:{path}"));
        }
        if base == "build.rs" {
            push_reason(&mut reasons, format!("build_script_changed:{path}"));
        }
        let is_config = base == "Cargo.toml"
            || base == "go.mod"
            || base == "package.json"
            || base == "conftest.py"
            || base == "pytest.ini"
            || base == "tsconfig.json"
            || (base.starts_with("tsconfig.") && base.ends_with(".json"))
            || CONFIG_STEMS.iter().any(|s| base.starts_with(s))
            || (base == "pyproject.toml" && framework == Framework::Pytest);
        if is_config {
            push_reason(&mut reasons, format!("config_changed:{path}"));
        }
        if flags.include_targets.contains(path) {
            push_reason(&mut reasons, format!("include_target_changed:{path}"));
        }
        if flags.embed_directive_files.contains(path) || flags.embed_targets.contains(path) {
            push_reason(&mut reasons, format!("go_embed_changed:{path}"));
        }
        if is_source(path) {
            changed_sources += 1;
        }
        match change.kind {
            ChangeKind::Deleted => {
                if renamed_sources.contains(path.as_str()) {
                    let new = renames
                        .iter()
                        .find(|(old, _)| old == path)
                        .map(|(_, new)| new.as_str())
                        .unwrap_or("");
                    push_reason(&mut reasons, format!("file_renamed:{path}->{new}"));
                } else {
                    push_reason(&mut reasons, format!("file_deleted:{path}"));
                }
            }
            ChangeKind::Added | ChangeKind::Modified => {}
        }
    }
    if baseline_sources > 0 && changed_sources > 0 {
        let ratio = changed_sources as f64 / baseline_sources as f64;
        if ratio > cfg.max_changed_ratio {
            push_reason(
                &mut reasons,
                format!(
                    "changed_ratio_exceeded:{:.2}>{:.2}",
                    ratio, cfg.max_changed_ratio
                ),
            );
        }
    }
    reasons
}

// ---------------------------------------------------------------------------
// Selector stages

struct CargoPkg {
    name: String,
    /// Root-relative manifest dir ("" for a root package).
    dir: String,
    id: String,
    proc_macro: bool,
    /// Root-relative parent dirs of this package's targets
    /// (a root package owns no prefix beyond these).
    target_dirs: Vec<String>,
}

struct GoPkg {
    import_path: String,
    dir_rel: String,
    deps: Vec<String>,
}

fn go_list(root: &Path) -> Result<Vec<GoPkg>, String> {
    let out = std::process::Command::new("go")
        .args(["list", "-deps", "-test", "-json", "./..."])
        .current_dir(root)
        .output()
        .map_err(|e| format!("go list spawn: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "go list failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("")
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let root_str = root.to_string_lossy().trim_end_matches('/').to_owned();
    let mut pkgs = Vec::new();
    for value in serde_json::Deserializer::from_str(&text).into_iter::<serde_json::Value>() {
        let Ok(value) = value else {
            return Err("go list parse failed".to_owned());
        };
        if value.get("Standard").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let dir = value.get("Dir").and_then(|v| v.as_str()).unwrap_or("");
        let dir_rel = match dir.strip_prefix(&format!("{root_str}/")) {
            Some(rel) => rel.to_owned(),
            None => {
                if dir == root_str {
                    String::new()
                } else {
                    continue;
                }
            }
        };
        let deps = value
            .get("Deps")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|d| d.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        pkgs.push(GoPkg {
            import_path: value
                .get("ImportPath")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),
            dir_rel,
            deps,
        });
    }
    Ok(pkgs)
}

fn reverse_closure(
    start: &BTreeSet<String>,
    edges: &HashMap<String, Vec<String>>,
) -> BTreeSet<String> {
    let mut seen: BTreeSet<String> = start.clone();
    let mut frontier: Vec<String> = start.iter().cloned().collect();
    while let Some(cur) = frontier.pop() {
        if let Some(users) = edges.get(&cur) {
            for user in users {
                if seen.insert(user.clone()) {
                    frontier.push(user.clone());
                }
            }
        }
    }
    seen
}

/// Whether a JS binary is actually runnable (fixture-local
/// `.bin` or on PATH) — plan must not claim a native tier it
/// cannot spawn (VAL-SELECT-006 degraded mode).
fn bin_available(root: &Path, name: &str) -> bool {
    let found = find_bin(root, name);
    if found.is_absolute() {
        return found.is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|d| d.join(name).is_file())
}

fn js_mappable(path: &str) -> bool {
    let base = basename(path);
    matches!(
        extension(path),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" | "vue" | "svelte"
    ) || base.contains(".test.")
        || base.contains(".spec.")
        || path.split('/').any(|seg| seg == "__tests__")
}

// ---------------------------------------------------------------------------
// compute_selection: classifier first, then the framework selector.

/// Compute the selection for one affected request. Pure with
/// respect to `metas` (no store writes, spawns no test runner;
/// `cargo metadata` / `go list` are read-only queries).
pub fn compute_selection(input: &SelectionInput, metas: &[RunMeta]) -> SelectionOutcome {
    let key = scope_key(
        input.framework,
        &input.user_args,
        &input.extra_env,
        &input.tool,
    );
    let snapshot = compute_manifest(&input.root, TREE_HASH_BUDGET);
    let mut warnings: Vec<String> = Vec::new();
    let coverage_opt_in = input.coverage_opt_in;
    let finish = |mut selection: Selection,
                  changed: Vec<Change>,
                  baseline_run: Option<String>,
                  warnings: Vec<String>,
                  snapshot: TreeSnapshot| {
        // P7 deferred tier (ADR-024): an explicit coverage request
        // is always Full and always names the deferral, on every
        // early-return path too. No coverage map is read here.
        if coverage_opt_in && let Selection::Full { reasons } = &mut selection {
            push_reason(reasons, COVERAGE_DEFERRED_REASON.to_owned());
        }
        SelectionOutcome {
            selection,
            changed,
            snapshot,
            baseline_run,
            scope_key: key.clone(),
            warnings,
        }
    };

    if snapshot.timed_out {
        warnings.push("tree_hash_timeout".to_owned());
        return finish(
            Selection::Full {
                reasons: vec!["tree_hash_timeout".to_owned()],
            },
            Vec::new(),
            None,
            warnings,
            snapshot,
        );
    }

    let (baseline, baseline_reason) = resolve_baseline(metas, &key, input.base_ref.as_deref());
    let baseline_run = baseline.as_ref().map(|b| b.run_id.clone());
    let mut structural: Vec<String> = Vec::new();
    if !snapshot.is_git {
        structural.push("not_git_repo".to_owned());
    }
    if let Some(reason) = &baseline_reason {
        structural.push(reason.clone());
        if reason == "no_baseline" || reason == "baseline_missing" {
            warnings.push("baseline_missing".to_owned());
        }
    }
    if baseline.as_ref().is_some_and(|b| b.evidence_below_parsed) {
        structural.push("previous_evidence_below_parsed".to_owned());
    }
    if snapshot.incomplete {
        structural.push("tree_hash_incomplete".to_owned());
    }

    let Some(baseline) = baseline else {
        return finish(
            Selection::Full {
                reasons: structural,
            },
            Vec::new(),
            baseline_run,
            warnings,
            snapshot,
        );
    };
    let changes = diff_baseline(&baseline.entries, &snapshot);
    if changes.is_empty() && structural.is_empty() {
        structural.push("no_changes".to_owned());
    }
    let baseline_sources = baseline.entries.keys().filter(|p| is_source(p)).count();
    let flags = content_flags(&input.root, input.framework, &changes, &snapshot);
    let mut reasons = structural;
    reasons.extend(classify_triggers(
        input.framework,
        &changes,
        baseline_sources,
        &input.cfg,
        &flags,
    ));
    if input.framework == Framework::Pytest {
        // Named even when another trigger fires first: pytest
        // has no default selector at any change size.
        push_reason(&mut reasons, "pytest_no_default_selector".to_owned());
    }
    if input.coverage_opt_in {
        // P7 (ADR-024): the coverage tier is deferred, so an
        // explicit request forces Full on every framework — the
        // graph/native selectors below are never reached.
        push_reason(&mut reasons, COVERAGE_DEFERRED_REASON.to_owned());
    }
    if !reasons.is_empty() {
        return finish(
            Selection::Full { reasons },
            changes,
            baseline_run,
            warnings,
            snapshot,
        );
    }

    // Selector stage (only reachable with a mapped-able,
    // trigger-free change set).
    let changed_paths: Vec<String> = changes.iter().map(|c| c.path.clone()).collect();
    let selection = match input.framework {
        Framework::Pytest => Selection::Full {
            reasons: vec!["pytest_no_default_selector".to_owned()],
        },
        Framework::Cargo | Framework::Nextest | Framework::Igl => {
            match cargo_select(&input.root, &changed_paths) {
                Ok(sel) => sel,
                Err(reason) => Selection::Full {
                    reasons: vec![reason],
                },
            }
        }
        Framework::GoTest => match go_select(&input.root, &changed_paths) {
            Ok(sel) => sel,
            Err(reason) => Selection::Full {
                reasons: vec![reason],
            },
        },
        Framework::Vitest | Framework::Jest => {
            let (bin, label) = if input.framework == Framework::Vitest {
                ("vitest", "vitest related")
            } else {
                ("jest", "jest --findRelatedTests")
            };
            if !bin_available(&input.root, bin) {
                Selection::Full {
                    reasons: vec![format!("native_selector_unavailable:{bin}")],
                }
            } else {
                let unmapped: Vec<String> = changed_paths
                    .iter()
                    .filter(|p| !js_mappable(p))
                    .cloned()
                    .collect();
                if unmapped.is_empty() {
                    Selection::Subset {
                        tier: Tier::Native,
                        reasons: vec![format!(
                            "{} changed files mapped by {label}",
                            changed_paths.len()
                        )],
                        selected: changed_paths.clone(),
                        selector_args: changed_paths.clone(),
                    }
                } else {
                    Selection::Full {
                        reasons: unmapped
                            .iter()
                            .map(|p| format!("unmapped_file:{p}"))
                            .collect(),
                    }
                }
            }
        }
        other => Selection::Full {
            reasons: vec![format!(
                "unsupported_selector:{}",
                serde_json::to_string(&other)
                    .unwrap_or_default()
                    .trim_matches('"')
            )],
        },
    };
    finish(selection, changes, baseline_run, warnings, snapshot)
}

fn cargo_select(root: &Path, changed_paths: &[String]) -> Result<Selection, String> {
    // Full metadata pass (packages + resolve graph in one read).
    let (pkgs, edges) = cargo_graph(root)?;
    let mut changed_pkgs: BTreeSet<String> = BTreeSet::new();
    let mut unmapped: Vec<String> = Vec::new();
    for path in changed_paths {
        let mut best: Option<&CargoPkg> = None;
        for pkg in &pkgs {
            // A non-root package owns its manifest subtree. A
            // root package owns only its target dirs, so a stray
            // root file (README, script) stays unmapped -> Full.
            let under = (!pkg.dir.is_empty()
                && (path == &pkg.dir || path.starts_with(&format!("{}/", pkg.dir))))
                || pkg.target_dirs.iter().any(|d| {
                    if d.is_empty() {
                        !path.contains('/') && path.ends_with(".rs")
                    } else {
                        path.starts_with(&format!("{d}/")) || path == d
                    }
                });
            if under && best.is_none_or(|b| pkg.dir.len() > b.dir.len()) {
                best = Some(pkg);
            }
        }
        match best {
            Some(pkg) => {
                changed_pkgs.insert(pkg.id.clone());
            }
            None => unmapped.push(path.clone()),
        }
    }
    if !unmapped.is_empty() {
        return Ok(Selection::Full {
            reasons: unmapped
                .iter()
                .map(|p| format!("unmapped_file:{p}"))
                .collect(),
        });
    }
    let proc_changed: Vec<String> = pkgs
        .iter()
        .filter(|p| p.proc_macro && changed_pkgs.contains(&p.id))
        .map(|p| format!("proc_macro_crate_changed:{}", p.name))
        .collect();
    if !proc_changed.is_empty() {
        return Ok(Selection::Full {
            reasons: proc_changed,
        });
    }
    let closure = reverse_closure(&changed_pkgs, &edges);
    let by_id: HashMap<&str, &CargoPkg> = pkgs.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut selected: Vec<String> = closure
        .iter()
        .filter_map(|id| by_id.get(id.as_str()).map(|p| p.name.clone()))
        .collect();
    selected.sort();
    selected.dedup();
    if selected.is_empty() {
        return Ok(Selection::Full {
            reasons: vec!["no_packages_selected".to_owned()],
        });
    }
    let mut selector_args: Vec<String> = Vec::new();
    for name in &selected {
        selector_args.push("-p".to_owned());
        selector_args.push(name.clone());
    }
    // Run every selected package's tests even after a failure:
    // a break in a base crate must surface in its dependents,
    // not stop at the first failing binary (mutation recall).
    selector_args.push("--no-fail-fast".to_owned());
    Ok(Selection::Subset {
        tier: Tier::Graph,
        reasons: vec![format!(
            "{} changed files mapped by cargo graph closure: {}",
            changed_paths.len(),
            selected.join(",")
        )],
        selected,
        selector_args,
    })
}

/// `cargo metadata` -> (workspace packages, reverse edges by id).
type CargoGraph = (Vec<CargoPkg>, HashMap<String, Vec<String>>);

fn cargo_graph(root: &Path) -> Result<CargoGraph, String> {
    let attempt = |offline: bool| -> Option<std::process::Output> {
        let mut cmd = std::process::Command::new("cargo");
        cmd.arg("metadata")
            .arg("--format-version")
            .arg("1")
            .current_dir(root);
        if offline {
            cmd.arg("--offline");
        }
        cmd.output().ok().filter(|o| o.status.success())
    };
    let out = attempt(true)
        .or_else(|| attempt(false))
        .ok_or_else(|| "selector_failed:cargo_metadata".to_owned())?;
    let value: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| "selector_failed:cargo_metadata".to_owned())?;
    let workspace: HashSet<String> = value
        .get("workspace_members")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let root_str = root.to_string_lossy().trim_end_matches('/').to_owned();
    let mut pkgs: Vec<CargoPkg> = Vec::new();
    if let Some(packages) = value.get("packages").and_then(|v| v.as_array()) {
        for p in packages {
            let id = p
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            if !workspace.contains(&id) {
                continue;
            }
            let manifest = p
                .get("manifest_path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let dir_abs = manifest.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            let dir = match dir_abs.strip_prefix(&format!("{root_str}/")) {
                Some(rel) => rel.to_owned(),
                None => {
                    if dir_abs == root_str {
                        String::new()
                    } else {
                        continue;
                    }
                }
            };
            let targets = p.get("targets").and_then(|v| v.as_array());
            let proc_macro = targets.is_some_and(|targets| {
                targets.iter().any(|t| {
                    t.get("kind")
                        .and_then(|k| k.as_array())
                        .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("proc-macro")))
                })
            });
            let target_dirs: Vec<String> = targets
                .map(|targets| {
                    targets
                        .iter()
                        .filter_map(|t| t.get("src_path").and_then(|v| v.as_str()))
                        .filter_map(|src| {
                            let parent = src.rsplit_once('/').map(|(d, _)| d.to_owned())?;
                            match parent.strip_prefix(&format!("{root_str}/")) {
                                Some(rel) => Some(rel.to_owned()),
                                None if parent == root_str => Some(String::new()),
                                None => None,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            pkgs.push(CargoPkg {
                name: p
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned(),
                dir,
                id,
                proc_macro,
                target_dirs,
            });
        }
    }
    let mut edges: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(nodes) = value
        .get("resolve")
        .and_then(|r| r.get("nodes"))
        .and_then(|v| v.as_array())
    {
        for node in nodes {
            let Some(id) = node.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if !workspace.contains(id) {
                continue;
            }
            if let Some(deps) = node.get("dependencies").and_then(|v| v.as_array()) {
                for dep in deps.iter().filter_map(|d| d.as_str()) {
                    if workspace.contains(dep) {
                        edges.entry(dep.to_owned()).or_default().push(id.to_owned());
                    }
                }
            }
        }
    }
    Ok((pkgs, edges))
}

/// Base import path of a `go list -test` entry: variants look
/// like `example.com/a [example.com/a.test]` and the testmain is
/// `example.com/a.testmain`; both collapse onto `example.com/a`
/// so test-only dependencies (in a variant's `Deps`) still form
/// reverse edges.
fn go_base_import(id: &str) -> String {
    let base = id.split(" [").next().unwrap_or(id);
    let base = base.strip_suffix(".testmain").unwrap_or(base);
    // The -test testmain package itself is `<pkg>.test`.
    base.strip_suffix(".test").unwrap_or(base).to_owned()
}

fn go_select(root: &Path, changed_paths: &[String]) -> Result<Selection, String> {
    let pkgs = go_list(root).map_err(|_| "selector_failed:go_list".to_owned())?;
    // Collapse plain + test-variant entries onto base imports.
    // BTreeMap keeps best-match tie-breaking deterministic
    // (plan ≡ run requires identical selection every time).
    let mut dirs: BTreeMap<String, String> = BTreeMap::new();
    let mut all_deps: HashMap<String, Vec<String>> = HashMap::new();
    for p in &pkgs {
        let base = go_base_import(&p.import_path);
        dirs.entry(base.clone())
            .or_insert_with(|| p.dir_rel.clone());
        let entry = all_deps.entry(base).or_default();
        for dep in &p.deps {
            let dep_base = go_base_import(dep);
            if !entry.contains(&dep_base) {
                entry.push(dep_base);
            }
        }
    }
    let mut changed_pkgs: BTreeSet<String> = BTreeSet::new();
    let mut unmapped: Vec<String> = Vec::new();
    for path in changed_paths {
        let mut best: Option<(&String, &String)> = None;
        for (import, dir_rel) in &dirs {
            let under = if dir_rel.is_empty() {
                !path.contains('/') && path.ends_with(".go")
            } else {
                path == dir_rel || path.starts_with(&format!("{dir_rel}/"))
            };
            if under && best.is_none_or(|(_, b)| dir_rel.len() > b.len()) {
                best = Some((import, dir_rel));
            }
        }
        match best {
            Some((import, _)) => {
                changed_pkgs.insert(import.clone());
            }
            None => unmapped.push(path.clone()),
        }
    }
    if !unmapped.is_empty() {
        return Ok(Selection::Full {
            reasons: unmapped
                .iter()
                .map(|p| format!("unmapped_file:{p}"))
                .collect(),
        });
    }
    let mut edges: HashMap<String, Vec<String>> = HashMap::new();
    for (pkg, deps) in &all_deps {
        for dep in deps {
            if dirs.contains_key(dep) && dep != pkg {
                edges.entry(dep.clone()).or_default().push(pkg.clone());
            }
        }
    }
    let closure = reverse_closure(&changed_pkgs, &edges);
    let mut selected: Vec<String> = closure.into_iter().collect();
    selected.sort();
    if selected.is_empty() {
        return Ok(Selection::Full {
            reasons: vec!["no_packages_selected".to_owned()],
        });
    }
    let mut selector_args: Vec<String> = selected
        .iter()
        .map(|id| {
            let dir = dirs.get(id.as_str()).map(String::as_str).unwrap_or("");
            if dir.is_empty() {
                ".".to_owned()
            } else {
                format!("./{dir}")
            }
        })
        .collect();
    selector_args.dedup();
    Ok(Selection::Subset {
        tier: Tier::Graph,
        reasons: vec![format!(
            "{} changed files mapped by go graph closure: {}",
            changed_paths.len(),
            selected.join(",")
        )],
        selected,
        selector_args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, kind: ChangeKind) -> Change {
        Change {
            path: path.to_owned(),
            kind,
            digest: Some(format!("d-{path}")),
        }
    }

    fn cfg() -> SelectCfg {
        SelectCfg {
            always_full_globs: vec!["fixtures/**".to_owned(), "**/*.snap".to_owned()],
            max_changed_ratio: 0.30,
        }
    }

    #[test]
    fn glob_matcher_covers_globs_and_embed_patterns() {
        assert!(glob_match("fixtures/**", "fixtures/a/b.txt"));
        assert!(glob_match("**/*.snap", "a/b/c.snap"));
        assert!(glob_match("**/*.snap", "c.snap"));
        assert!(glob_match("static/*", "static/logo.png"));
        assert!(!glob_match("static/*", "static/sub/logo.png"));
        assert!(!glob_match("fixtures/**", "src/fixtures/a.txt"));
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(!glob_match("src/*.rs", "src/sub/lib.rs"));
    }

    #[test]
    fn include_targets_resolve_against_including_file() {
        let content = "include!(\"helper.rs\");\n\
            include_str! (\"data.txt\")\n\
            include_bytes!(r#\"../assets/blob.bin\"#);\n\
            include!(concat!(\"gen\", \".rs\"));\n\
            let include = 1;\n";
        let targets = include_targets_in(content, "core/src/lib.rs");
        assert_eq!(
            targets,
            vec![
                "core/src/helper.rs".to_owned(),
                "core/src/data.txt".to_owned(),
                "core/assets/blob.bin".to_owned(),
            ],
            "non-literal concat! and bare `include` must not resolve"
        );
        assert_eq!(
            resolve_include_target("src/main.rs", "/abs/path.rs"),
            None,
            "absolute targets never match a root-relative change"
        );
    }

    #[test]
    fn classifier_fires_every_trigger_without_a_selector() {
        let flags = ContentFlags {
            include_targets: ["crates/core/src/lib.rs".into()].into(),
            embed_directive_files: ["pkg/a/a.go".into()].into(),
            embed_targets: ["pkg/a/data.txt".into()].into(),
        };
        let cases: Vec<(Vec<Change>, &str, Framework)> = vec![
            (
                vec![change("Cargo.lock", ChangeKind::Modified)],
                "lockfile_changed",
                Framework::Cargo,
            ),
            (
                vec![change("rust-toolchain.toml", ChangeKind::Modified)],
                "toolchain_changed",
                Framework::Cargo,
            ),
            (
                vec![change(".github/workflows/ci.yml", ChangeKind::Modified)],
                "ci_config_changed",
                Framework::Cargo,
            ),
            (
                vec![change(".env", ChangeKind::Modified)],
                "env_file_changed",
                Framework::Cargo,
            ),
            (
                vec![change("crates/a/build.rs", ChangeKind::Modified)],
                "build_script_changed",
                Framework::Cargo,
            ),
            (
                vec![change("crates/core/src/lib.rs", ChangeKind::Modified)],
                "include_target_changed",
                Framework::Cargo,
            ),
            (
                vec![change("pkg/a/a.go", ChangeKind::Modified)],
                "go_embed_changed",
                Framework::GoTest,
            ),
            (
                vec![change("pkg/a/data.txt", ChangeKind::Modified)],
                "go_embed_changed",
                Framework::GoTest,
            ),
            (
                vec![change("vitest.config.ts", ChangeKind::Modified)],
                "config_changed",
                Framework::Vitest,
            ),
            (
                vec![change("tsconfig.json", ChangeKind::Modified)],
                "config_changed",
                Framework::Tsc,
            ),
            (
                vec![change("conftest.py", ChangeKind::Modified)],
                "config_changed",
                Framework::Pytest,
            ),
            (
                vec![change("pytest.ini", ChangeKind::Modified)],
                "config_changed",
                Framework::Pytest,
            ),
            (
                vec![change("pyproject.toml", ChangeKind::Modified)],
                "config_changed",
                Framework::Pytest,
            ),
            (
                vec![change("fixtures/x.txt", ChangeKind::Modified)],
                "always_full_glob",
                Framework::Cargo,
            ),
            (
                vec![change("a/b.snap", ChangeKind::Modified)],
                "always_full_glob",
                Framework::Cargo,
            ),
            (
                vec![change("src/old.rs", ChangeKind::Deleted)],
                "file_deleted",
                Framework::Cargo,
            ),
            (
                vec![change("Cargo.toml", ChangeKind::Modified)],
                "config_changed",
                Framework::Cargo,
            ),
            (
                vec![change("go.mod", ChangeKind::Modified)],
                "config_changed",
                Framework::GoTest,
            ),
            (
                vec![change("go.sum", ChangeKind::Modified)],
                "lockfile_changed",
                Framework::GoTest,
            ),
            (
                vec![change("package-lock.json", ChangeKind::Modified)],
                "lockfile_changed",
                Framework::Vitest,
            ),
        ];
        for (changes, want, fw) in cases {
            let reasons = classify_triggers(fw, &changes, 100, &cfg(), &flags);
            assert!(
                reasons.iter().any(|r| r.starts_with(want)),
                "{want} missing from {reasons:?} for {:?}",
                changes.iter().map(|c| &c.path).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn classifier_rename_and_ratio() {
        let mut renamed = vec![
            Change {
                path: "src/old.rs".into(),
                kind: ChangeKind::Deleted,
                digest: Some("same".into()),
            },
            Change {
                path: "src/new.rs".into(),
                kind: ChangeKind::Added,
                digest: Some("same".into()),
            },
        ];
        let reasons = classify_triggers(
            Framework::Cargo,
            &renamed,
            100,
            &cfg(),
            &ContentFlags::default(),
        );
        assert!(
            reasons
                .iter()
                .any(|r| r.starts_with("file_renamed:src/old.rs->src/new.rs")),
            "{reasons:?}"
        );
        assert!(
            !reasons.iter().any(|r| r.starts_with("file_deleted")),
            "{reasons:?}"
        );

        renamed.clear();
        for i in 0..4 {
            renamed.push(change(&format!("src/f{i}.rs"), ChangeKind::Modified));
        }
        let reasons = classify_triggers(
            Framework::Cargo,
            &renamed,
            10,
            &cfg(),
            &ContentFlags::default(),
        );
        assert!(
            reasons
                .iter()
                .any(|r| r.starts_with("changed_ratio_exceeded:0.40>0.30")),
            "{reasons:?}"
        );
    }

    #[test]
    fn scope_key_ignores_verbosity_and_filters_but_not_env() {
        let base = vec![OsString::from("--release")];
        let noisy: Vec<OsString> = ["--release", "-q", "my_test"]
            .iter()
            .map(OsString::from)
            .collect();
        let filtered: Vec<OsString> = ["--release", "-k", "math", "--", "x"]
            .iter()
            .map(OsString::from)
            .collect();
        let env_a = vec!["RUSTFLAGS=".to_owned()];
        let env_b = vec!["RUSTFLAGS=-Copt-level=3".to_owned()];
        let k1 = scope_key_with("", "cargo", &normalize_argv(&base), &env_a, "cargo 1");
        let k2 = scope_key_with("", "cargo", &normalize_argv(&noisy), &env_a, "cargo 1");
        let k3 = scope_key_with("", "cargo", &normalize_argv(&filtered), &env_a, "cargo 1");
        let k4 = scope_key_with("", "cargo", &normalize_argv(&base), &env_b, "cargo 1");
        let k5 = scope_key_with("", "cargo", &normalize_argv(&base), &env_a, "cargo 2");
        assert_eq!(k1, k2);
        assert_eq!(k1, k3);
        assert_ne!(k1, k4);
        assert_ne!(k1, k5);
    }

    #[test]
    fn manifest_timeout_is_reported_not_partial_subset() {
        let dir = std::env::temp_dir().join(format!("fasttest-select-{}", std::process::id()));
        if let Err(e) = std::fs::create_dir_all(dir.join("src")) {
            panic!("create fixture dir: {e}");
        }
        if let Err(e) = std::fs::write(dir.join("src/lib.rs"), b"pub fn f(){}") {
            panic!("write fixture file: {e}");
        }
        let snap = compute_manifest(&dir, Duration::ZERO);
        assert!(snap.timed_out, "zero budget must time out: {snap:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_head_fast_reads_symbolic_and_detached_head() {
        let dir = std::env::temp_dir().join(format!("fasttest-git-head-{}", std::process::id()));
        let git_dir = dir.join(".git/refs/heads");
        std::fs::create_dir_all(&git_dir).unwrap_or_else(|e| panic!("mkdir .git: {e}"));
        let sha = "0123456789abcdef0123456789abcdef01234567";
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n")
            .unwrap_or_else(|e| panic!("write HEAD: {e}"));
        std::fs::write(git_dir.join("main"), format!("{sha}\n"))
            .unwrap_or_else(|e| panic!("write main ref: {e}"));
        assert_eq!(git_head_fast(&dir).as_deref(), Some(sha));

        std::fs::write(dir.join(".git/HEAD"), format!("{sha}\n"))
            .unwrap_or_else(|e| panic!("write detached HEAD: {e}"));
        assert_eq!(git_head_fast(&dir).as_deref(), Some(sha));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
