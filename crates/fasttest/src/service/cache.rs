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

/// Collect digests of declared ignored/toolchain/lockfile inputs if present.
pub fn collect_ignored_inputs(root: &Path, framework: Framework) -> Vec<(String, String)> {
    let candidates: &[&str] = match framework {
        Framework::Cargo | Framework::Nextest | Framework::Igl => {
            &["Cargo.lock", "rust-toolchain.toml", "rust-toolchain"]
        }
        Framework::GoTest => &["go.sum", "go.mod"],
        Framework::Vitest | Framework::Jest => &[
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "node_modules/.package-lock.json",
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
        let p = root.join(rel);
        if let Ok(bytes) = std::fs::read(&p) {
            let mut h = Sha256::new();
            h.update(&bytes);
            let digest = format!("{:x}", h.finalize());
            out.push(((*rel).to_owned(), digest));
        }
    }
    out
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
