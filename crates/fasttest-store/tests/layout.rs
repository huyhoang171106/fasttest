//! VAL-STORE-005/006: state-dir resolution and layout (ADR-010),
//! 0700/0600 modes, symlinked state dir refused (T12), ownership
//! check, in-repo `.fasttest/` opt-in, sandbox fallback warning.

mod common;

use std::path::{Path, PathBuf};

use common::{TempDir, mode_of, must};
use fasttest_store::{
    StateDirRequest, Store, StoreError, prepare_state_dir, resolve_state_dir, workspace_dir_name,
};

fn request(
    explicit: Option<PathBuf>,
    xdg: Option<PathBuf>,
    home: Option<PathBuf>,
) -> StateDirRequest {
    StateDirRequest {
        explicit,
        xdg_state_home: xdg,
        home,
    }
}

#[test]
fn default_dir_is_xdg_workspaces_hash16_never_cache() {
    let tmp = TempDir::new("default");
    let root = tmp.join("repo");
    must(std::fs::create_dir_all(&root), "mkdir root");
    let xdg = tmp.join("xdg-state");
    let home = tmp.join("home");
    let cache = tmp.join("cache-home");

    let resolved = must(
        resolve_state_dir(&root, &request(None, Some(xdg.clone()), Some(home.clone()))),
        "resolve default",
    );
    let hash = must(workspace_dir_name(&root), "hash16");
    assert_eq!(hash.len(), 16);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    let want = xdg.join("fasttest/workspaces").join(&hash);
    assert_eq!(resolved.dir, want);
    assert!(!resolved.in_repo);
    assert!(!resolved.dir.starts_with(&cache), "state under cache home");
    assert!(!resolved.dir.starts_with(&home), "xdg ignored");

    // Without XDG_STATE_HOME: ~/.local/state fallback.
    let resolved = must(
        resolve_state_dir(&root, &request(None, None, Some(home.clone()))),
        "resolve home fallback",
    );
    assert_eq!(
        resolved.dir,
        home.join(".local/state/fasttest/workspaces").join(&hash)
    );

    // Hash is over the canonicalized root: a trailing slash or `.`
    // component does not change the workspace dir.
    let dotted = root.join(".");
    assert_eq!(must(workspace_dir_name(&dotted), "hash dotted"), hash);
}

#[test]
fn explicit_and_env_override_win() {
    let tmp = TempDir::new("explicit");
    let root = tmp.join("repo");
    must(std::fs::create_dir_all(&root), "mkdir root");
    let explicit = tmp.join("my-state");
    let xdg = tmp.join("xdg-state");

    let resolved = must(
        resolve_state_dir(
            &root,
            &request(
                Some(explicit.clone()),
                Some(xdg.clone()),
                Some(tmp.join("home")),
            ),
        ),
        "resolve explicit",
    );
    assert_eq!(resolved.dir, explicit);
    assert!(!resolved.in_repo);
}

#[test]
fn prepare_creates_layout_modes_and_workspace_json() {
    let tmp = TempDir::new("layout");
    let root = tmp.join("repo");
    must(std::fs::create_dir_all(&root), "mkdir root");
    let xdg = tmp.join("xdg-state");

    let prepared = must(
        prepare_state_dir(
            &root,
            &request(None, Some(xdg.clone()), None),
            Some(Path::new("/repo/.git")),
        ),
        "prepare",
    );
    assert!(!prepared.in_repo);
    assert!(!prepared.state_in_repo_warning);

    let dir = &prepared.dir;
    assert_eq!(mode_of(dir), 0o700, "state dir mode");
    assert_eq!(mode_of(&dir.join("runs")), 0o700);
    assert_eq!(mode_of(&dir.join(".trash")), 0o700);
    assert!(dir.join("gc.lock").is_file());
    assert_eq!(mode_of(&dir.join("gc.lock")), 0o600);

    let ws: serde_json::Value = must(
        serde_json::from_str(&must(
            std::fs::read_to_string(dir.join("workspace.json")),
            "read workspace.json",
        )),
        "parse workspace.json",
    );
    assert_eq!(mode_of(&dir.join("workspace.json")), 0o600);
    let canonical_root = must(std::fs::canonicalize(&root), "canonical root");
    assert_eq!(
        ws.get("root_path").and_then(|v| v.as_str()),
        Some(canonical_root.to_string_lossy().as_ref())
    );
    assert_eq!(
        ws.get("git_common_dir").and_then(|v| v.as_str()),
        Some("/repo/.git")
    );
    // Default (out-of-repo) state has no .gitignore marker file.
    assert!(!dir.join(".gitignore").exists());
}

#[test]
fn user_created_in_repo_fasttest_is_honoured_with_gitignore() {
    let tmp = TempDir::new("inrepo");
    let root = tmp.join("repo");
    must(
        std::fs::create_dir_all(root.join(".fasttest")),
        "mkdir .fasttest",
    );
    let xdg = tmp.join("xdg-state");

    let prepared = must(
        prepare_state_dir(&root, &request(None, Some(xdg.clone()), None), None),
        "prepare in-repo",
    );
    assert_eq!(
        prepared.dir,
        must(std::fs::canonicalize(&root), "canon").join(".fasttest")
    );
    assert!(prepared.in_repo);
    assert!(!prepared.state_in_repo_warning);
    assert!(!xdg.exists(), "xdg state created despite in-repo opt-in");

    let gitignore = must(
        std::fs::read_to_string(prepared.dir.join(".gitignore")),
        "read .gitignore",
    );
    assert_eq!(gitignore.trim(), "*");
    assert_eq!(mode_of(&prepared.dir), 0o700);
}

#[test]
fn sandbox_fallback_to_in_repo_warns_state_in_repo() {
    let tmp = TempDir::new("sandbox");
    let root = tmp.join("repo");
    must(std::fs::create_dir_all(&root), "mkdir root");
    // XDG base is a regular file: creating fasttest/ under it fails,
    // simulating an unwritable XDG dir (agent sandbox).
    let xdg_file = tmp.join("xdg-state-file");
    must(std::fs::write(&xdg_file, b"not a dir"), "write xdg file");

    let prepared = must(
        prepare_state_dir(&root, &request(None, Some(xdg_file), None), None),
        "prepare sandbox",
    );
    assert!(prepared.in_repo);
    assert!(
        prepared.state_in_repo_warning,
        "sandbox fallback must warn state_in_repo"
    );
    assert_eq!(prepared.dir.file_name().unwrap_or_default(), ".fasttest");
    let gitignore = must(
        std::fs::read_to_string(prepared.dir.join(".gitignore")),
        "read .gitignore",
    );
    assert_eq!(gitignore.trim(), "*");
}

#[cfg(unix)]
#[test]
fn symlinked_state_dir_is_refused_and_nothing_written_through() {
    let tmp = TempDir::new("symlink");
    let root = tmp.join("repo");
    must(std::fs::create_dir_all(&root), "mkdir root");
    let target = tmp.join("real-target");
    must(std::fs::create_dir_all(&target), "mkdir target");
    let link = tmp.join("link-state");
    std::os::unix::fs::symlink(&target, &link).unwrap_or_else(|e| panic!("symlink: {e:?}"));

    let err = match prepare_state_dir(&root, &request(Some(link.clone()), None, None), None) {
        Ok(_) => panic!("symlinked state dir accepted"),
        Err(e) => e,
    };
    assert!(
        matches!(err, StoreError::SymlinkRefused { .. }),
        "got {err:?}"
    );
    // Nothing created through the link.
    let mut entries = must(std::fs::read_dir(&target), "read target")
        .map(|e| must(e, "entry").file_name())
        .collect::<Vec<_>>();
    entries.sort();
    assert!(entries.is_empty(), "wrote through symlink: {entries:?}");

    // Opening a store directly on the symlink refuses too.
    let err = match Store::open_writer(&link) {
        Ok(_) => panic!("store opened through symlink"),
        Err(e) => e,
    };
    assert!(
        matches!(err, StoreError::SymlinkRefused { .. }),
        "got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_workspace_component_is_refused() {
    let tmp = TempDir::new("symlinkcomp");
    let root = tmp.join("repo");
    must(std::fs::create_dir_all(&root), "mkdir root");
    let xdg = tmp.join("xdg-state");
    must(
        std::fs::create_dir_all(xdg.join("fasttest")),
        "mkdir fasttest",
    );
    let elsewhere = tmp.join("elsewhere");
    must(std::fs::create_dir_all(&elsewhere), "mkdir elsewhere");
    // workspaces/ is a symlink: the component being created under.
    std::os::unix::fs::symlink(&elsewhere, xdg.join("fasttest/workspaces"))
        .unwrap_or_else(|e| panic!("symlink: {e:?}"));

    let err = match prepare_state_dir(&root, &request(None, Some(xdg.clone()), None), None) {
        Ok(_) => panic!("symlinked workspaces component accepted"),
        Err(e) => e,
    };
    assert!(
        matches!(err, StoreError::SymlinkRefused { .. }),
        "got {err:?}"
    );
    assert!(
        must(std::fs::read_dir(&elsewhere), "read elsewhere")
            .next()
            .is_none(),
        "created dirs through symlinked component"
    );
}

#[test]
fn ownership_check_accepts_own_dirs() {
    // The mismatch branch needs a foreign-owned dir (root/chown), not
    // constructible portably in a unit test; the check itself is
    // exercised against our own dirs here and in prepare tests.
    let tmp = TempDir::new("owner");
    let root = tmp.join("repo");
    must(std::fs::create_dir_all(&root), "mkdir root");
    let prepared = must(
        prepare_state_dir(&root, &request(Some(tmp.join("state")), None, None), None),
        "prepare own dir",
    );
    assert!(prepared.dir.is_dir());
}
