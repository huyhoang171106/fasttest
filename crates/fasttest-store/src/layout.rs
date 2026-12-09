//! State-dir resolution and secure layout (ADR-010, ARCHITECTURE §7,
//! T12). Directories are created 0700 and files 0600; a symlinked
//! state-dir component (at or below the resolution anchor) is
//! refused before anything is created through it, and the final dir
//! must be owned by this uid.

use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::error::{Result, StoreError};

/// Inputs to [`resolve_state_dir`]. The caller merges CLI/env
/// resolution; `explicit` is `--state-dir` or `FASTTEST_STATE_DIR`.
#[derive(Debug, Clone, Default)]
pub struct StateDirRequest {
    /// `--state-dir` / `FASTTEST_STATE_DIR` override.
    pub explicit: Option<PathBuf>,
    /// `XDG_STATE_HOME` (tests inject it; production uses
    /// [`resolve_state_dir_from_env`]).
    pub xdg_state_home: Option<PathBuf>,
    /// `HOME`, for the `~/.local/state` fallback.
    pub home: Option<PathBuf>,
}

/// Where a resolved state dir came from (drives sandbox fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateDirSource {
    /// Explicit `--state-dir` / `FASTTEST_STATE_DIR`.
    Explicit,
    /// User-created `<root>/.fasttest/`.
    InRepoUser,
    /// Default XDG location.
    DefaultXdg,
}

/// A resolved (not yet created) state dir.
#[derive(Debug, Clone)]
pub struct ResolvedStateDir {
    /// Canonicalized workspace root, when resolution knew it
    /// (`Store::open_writer` on a prepared dir does not).
    pub root: Option<PathBuf>,
    /// The state dir itself.
    pub dir: PathBuf,
    /// Symlink checks cover components strictly below this anchor
    /// (XDG base, repo root, or the explicit dir's parent).
    pub anchor: PathBuf,
    /// True when the dir is `<root>/.fasttest/`.
    pub in_repo: bool,
    /// Resolution source.
    pub source: StateDirSource,
}

/// A created state dir, ready for `Store::open_writer`.
#[derive(Debug, Clone)]
pub struct PreparedStateDir {
    /// The state dir.
    pub dir: PathBuf,
    /// True when the dir is `<root>/.fasttest/`.
    pub in_repo: bool,
    /// True when the default XDG dir could not be created and the
    /// in-repo fallback was used; callers warn `state_in_repo`
    /// (ADR-010 sandbox fallback).
    pub state_in_repo_warning: bool,
}

/// `sha256(realpath(root))[..16]` hex (ADR-010 workspace naming).
pub fn workspace_dir_name(root: &Path) -> Result<String> {
    let canonical = std::fs::canonicalize(root)?;
    let bytes = os_bytes(&canonical);
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        out.push_str(&format!("{byte:02x}"));
    }
    Ok(out)
}

fn os_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

/// Resolve the state dir for `root` without creating anything.
pub fn resolve_state_dir(root: &Path, request: &StateDirRequest) -> Result<ResolvedStateDir> {
    let canonical_root = std::fs::canonicalize(root)?;
    if let Some(explicit) = &request.explicit {
        let dir = absolute(explicit);
        let anchor = dir
            .parent()
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
        let in_repo = dir == canonical_root.join(".fasttest");
        return Ok(ResolvedStateDir {
            root: Some(canonical_root),
            dir,
            anchor,
            in_repo,
            source: StateDirSource::Explicit,
        });
    }
    let in_repo_candidate = canonical_root.join(".fasttest");
    if std::fs::symlink_metadata(&in_repo_candidate).is_ok() {
        return Ok(ResolvedStateDir {
            anchor: canonical_root.clone(),
            root: Some(canonical_root),
            dir: in_repo_candidate,
            in_repo: true,
            source: StateDirSource::InRepoUser,
        });
    }
    let base = match (&request.xdg_state_home, &request.home) {
        (Some(xdg), _) => xdg.clone(),
        (None, Some(home)) => home.join(".local/state"),
        (None, None) => return Err(StoreError::HomeNotFound),
    };
    let dir = base
        .join("fasttest/workspaces")
        .join(&workspace_dir_name(root)?);
    Ok(ResolvedStateDir {
        root: Some(canonical_root),
        anchor: base,
        dir,
        in_repo: false,
        source: StateDirSource::DefaultXdg,
    })
}

/// [`resolve_state_dir`] reading `FASTTEST_STATE_DIR`,
/// `XDG_STATE_HOME` and `HOME` from the environment. `explicit` is
/// the CLI `--state-dir` value and wins over the env override.
pub fn resolve_state_dir_from_env(
    root: &Path,
    explicit: Option<PathBuf>,
) -> Result<ResolvedStateDir> {
    let from_env = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
    };
    let request = StateDirRequest {
        explicit: explicit.or_else(|| from_env("FASTTEST_STATE_DIR")),
        xdg_state_home: from_env("XDG_STATE_HOME"),
        home: from_env("HOME"),
    };
    resolve_state_dir(root, &request)
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

/// Resolve and create the state-dir layout. When the default XDG
/// location cannot be created (sandbox fallback, ADR-010), falls
/// back to `<root>/.fasttest/` with `state_in_repo_warning` set.
/// Explicit and user-created in-repo dirs propagate errors.
pub fn prepare_state_dir(
    root: &Path,
    request: &StateDirRequest,
    git_common_dir: Option<&Path>,
) -> Result<PreparedStateDir> {
    let resolved = resolve_state_dir(root, request)?;
    match ensure_layout(&resolved, git_common_dir) {
        Ok(()) => Ok(PreparedStateDir {
            dir: resolved.dir,
            in_repo: resolved.in_repo,
            state_in_repo_warning: false,
        }),
        Err(StoreError::Io(_)) if resolved.source == StateDirSource::DefaultXdg => {
            // resolve_state_dir always knows the root here.
            let root = resolved.root.clone().unwrap_or_default();
            let fallback = ResolvedStateDir {
                dir: root.join(".fasttest"),
                anchor: root.clone(),
                in_repo: true,
                source: StateDirSource::InRepoUser,
                root: Some(root),
            };
            ensure_layout(&fallback, git_common_dir)?;
            Ok(PreparedStateDir {
                dir: fallback.dir,
                in_repo: true,
                state_in_repo_warning: true,
            })
        }
        Err(e) => Err(e),
    }
}

/// Create the layout under an already-resolved dir: the anchor-to-dir
/// chain, `runs/`, `.trash/`, `gc.lock`, `workspace.json` (when a
/// root is known) and, for in-repo dirs, `.gitignore` containing `*`.
/// Idempotent; safe to call on every start.
pub fn ensure_layout(resolved: &ResolvedStateDir, git_common_dir: Option<&Path>) -> Result<()> {
    check_no_symlink_components(&resolved.anchor, &resolved.dir)?;
    create_dir_chain(&resolved.anchor, &resolved.dir)?;
    check_owner(&resolved.dir)?;
    secure_dir(&resolved.dir.join("runs"))?;
    secure_dir(&resolved.dir.join(".trash"))?;
    create_empty_file_0600(&resolved.dir.join("gc.lock"))?;
    write_workspace_json(resolved, git_common_dir)?;
    if resolved.in_repo {
        let gitignore = resolved.dir.join(".gitignore");
        let want = "*\n";
        let current = std::fs::read_to_string(&gitignore).ok();
        if current.as_deref() != Some(want) {
            write_file_0600_atomic(&gitignore, want.as_bytes())?;
        }
    }
    Ok(())
}

fn write_workspace_json(resolved: &ResolvedStateDir, git_common_dir: Option<&Path>) -> Result<()> {
    // Store::open_writer calls ensure_layout without a root; only
    // prepare_state_dir (which knows the root) writes workspace.json.
    let Some(root) = &resolved.root else {
        return Ok(());
    };
    let value = serde_json::json!({
        "root_path": root.to_string_lossy(),
        "git_common_dir": git_common_dir.map(|p| p.to_string_lossy().into_owned()),
    });
    write_file_0600_atomic(
        &resolved.dir.join("workspace.json"),
        format!("{value}\n").as_bytes(),
    )
}

/// Refuse if any existing component of `path` at-or-below `anchor`
/// (anchor exclusive, path inclusive) is a symlink.
pub fn check_no_symlink_components(anchor: &Path, path: &Path) -> Result<()> {
    let Ok(rel) = path.strip_prefix(anchor) else {
        return check_symlink(path);
    };
    let mut cur = anchor.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => cur.push(part),
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => continue,
        }
        if let Ok(md) = std::fs::symlink_metadata(&cur)
            && md.file_type().is_symlink()
        {
            return Err(StoreError::SymlinkRefused(cur));
        }
    }
    Ok(())
}

fn check_symlink(path: &Path) -> Result<()> {
    if let Ok(md) = std::fs::symlink_metadata(path)
        && md.file_type().is_symlink()
    {
        return Err(StoreError::SymlinkRefused(path.to_path_buf()));
    }
    Ok(())
}

/// Refuse when `path` exists and is not owned by this process's euid
/// (T12). A no-op where the euid cannot be read.
pub fn check_owner(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(md) = std::fs::metadata(path)
            && let Some(euid) = current_euid()
            && md.uid() != euid
        {
            return Err(StoreError::NotOwned {
                path: path.to_path_buf(),
                uid: md.uid(),
                euid,
            });
        }
    }
    Ok(())
}

/// Effective uid from `/proc/self/status` (std-only, no libc).
/// `None` where unavailable (non-Linux).
pub fn current_euid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut fields = rest.split_whitespace();
            let _real = fields.next()?;
            return fields.next()?.parse().ok();
        }
    }
    None
}

/// Create `path` (and require its parent to exist) as a 0700 dir.
/// Existing dirs are tightened to 0700; symlinks are refused.
pub fn secure_dir(path: &Path) -> Result<()> {
    check_symlink(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() => {
            set_dir_mode_0700(path)?;
            Ok(())
        }
        Ok(_) => Err(StoreError::InvalidStateDir {
            path: path.to_path_buf(),
            reason: "exists and is not a directory".to_owned(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match create_dir_0700(path) {
            Ok(()) => Ok(()),
            // A concurrent process created it first: accept when it
            // is a real dir (and re-tighten its mode).
            Err(StoreError::Io(ref ioe)) if ioe.kind() == std::io::ErrorKind::AlreadyExists => {
                match std::fs::symlink_metadata(path) {
                    Ok(md) if md.is_dir() && !md.file_type().is_symlink() => {
                        set_dir_mode_0700(path)
                    }
                    _ => Err(StoreError::Io(std::io::Error::from(
                        std::io::ErrorKind::AlreadyExists,
                    ))),
                }
            }
            Err(e) => Err(e),
        },
        Err(e) => Err(e.into()),
    }
}

fn create_dir_chain(anchor: &Path, dir: &Path) -> Result<()> {
    let Ok(rel) = dir.strip_prefix(anchor) else {
        // Anchor is not an ancestor (lexical `..` in an explicit
        // path): fall back to creating the chain recursively.
        return create_dir_all_0700(dir);
    };
    // The anchor itself (XDG base, explicit parent) may not exist
    // yet on first run: create it (recursively) before descending.
    if std::fs::symlink_metadata(anchor).is_err() {
        create_dir_all_0700(anchor)?;
    }
    let mut cur = anchor.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => cur.push(part),
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => continue,
        }
        secure_dir(&cur)?;
    }
    Ok(())
}

fn create_dir_all_0700(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700).recursive(true);
        builder.create(path)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)?;
    }
    Ok(())
}

fn create_dir_0700(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(path)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)?;
    }
    Ok(())
}

fn set_dir_mode_0700(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Create an empty 0600 file if absent; never truncates, never
/// follows a symlink.
pub fn create_empty_file_0600(path: &Path) -> Result<()> {
    check_symlink(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(md) if md.is_file() => Ok(()),
        Ok(_) => Err(StoreError::InvalidStateDir {
            path: path.to_path_buf(),
            reason: "exists and is not a regular file".to_owned(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match write_file_0600_new(path, b"") {
                Ok(()) => Ok(()),
                // A concurrent process created it first (common:
                // gc.lock on simultaneous open). Accept a regular file.
                Err(StoreError::Io(ref ioe)) if ioe.kind() == std::io::ErrorKind::AlreadyExists => {
                    match std::fs::symlink_metadata(path) {
                        Ok(md) if md.is_file() && !md.file_type().is_symlink() => Ok(()),
                        _ => Err(StoreError::Io(std::io::Error::from(
                            std::io::ErrorKind::AlreadyExists,
                        ))),
                    }
                }
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn write_file_0600_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    Ok(())
}

/// Atomically replace `path` with `bytes` via a 0600 temp file in the
/// same directory. Refuses to write through an existing symlink.
pub fn write_file_0600_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    check_symlink(path)?;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let tmp = path.with_extension(format!("tmp{}-{n}", std::process::id()));
    let result = write_file_0600_new(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, path).map_err(StoreError::from));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Tighten an existing file to 0600 (used for the SQLite files,
/// which SQLite itself creates under the process umask).
pub fn tighten_file_0600(path: &Path) -> Result<()> {
    if path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

/// Current unix time in milliseconds (SQL `started_at`/`ended_at`/
/// lease expiry are all epoch milliseconds).
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::current_euid;

    #[test]
    fn euid_parses_on_linux() {
        if std::path::Path::new("/proc/self/status").exists() {
            assert!(current_euid().is_some());
        }
    }
}
