//! Shared helpers for the `maekon-lint` workspace supply-chain gates.
//!
//! Both the toolchain-pin gate and the script/local-action export gate must
//! inspect the SAME set of CI YAML files: the flat top-level workflows AND the
//! composite actions under `.github/actions/`. Centralising the file-collection
//! logic keeps the two gates from drifting apart (#7081 MLINT-1).

// Not every gate uses every helper; the unused ones in a given test binary are
// expected.

use std::path::{Path, PathBuf};
use std::sync::Once;

const EXPECTED_WORKSPACE_ROOT_ENV: &str = "MAEKON_LINT_EXPECTED_WORKSPACE_ROOT";
const BINDING_EVIDENCE_DIR_ENV: &str = "MAEKON_LINT_BINDING_EVIDENCE_DIR";
const BINDING_NONCE_ENV: &str = "MAEKON_LINT_BINDING_NONCE";
static EVIDENCE_WRITTEN: Once = Once::new();

fn normalize_display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
}

fn canonicalize_dir(path: &Path, label: &str) -> PathBuf {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|err| {
        panic!(
            "maekon-lint source binding failed: cannot canonicalize {label} ({}): {err}",
            path.display()
        )
    });
    assert!(
        canonical.is_dir(),
        "maekon-lint source binding failed: {label} is not a directory: {}",
        canonical.display()
    );
    canonical
}

fn workspace_root_from_manifest(manifest_dir: &Path, label: &str) -> PathBuf {
    let candidate = manifest_dir.ancestors().nth(2).unwrap_or_else(|| {
        panic!(
            "maekon-lint sits two levels under the workspace root ({label}: {})",
            manifest_dir.display()
        )
    });
    canonicalize_dir(candidate, label)
}

fn record_binding_evidence(
    resolved_root: &Path,
    expected_root: Option<&Path>,
    runtime_manifest_dir: Option<&Path>,
) {
    let Some(evidence_dir) = std::env::var_os(BINDING_EVIDENCE_DIR_ENV) else {
        return;
    };
    assert!(
        !evidence_dir.is_empty(),
        "maekon-lint source binding failed: {BINDING_EVIDENCE_DIR_ENV} is empty"
    );

    EVIDENCE_WRITTEN.call_once(|| {
        let executable = std::env::current_exe()
            .map(|p| normalize_display_path(&p))
            .unwrap_or_else(|err| {
                panic!(
                    "maekon-lint source binding failed: cannot observe current executable: {err}"
                )
            });
        let nonce = std::env::var(BINDING_NONCE_ENV).unwrap_or_default();
        let pid = std::process::id();
        let record = serde_json::json!({
            "executable": executable,
            "pid": pid,
            "nonce": nonce,
            "runtimeManifestDir": runtime_manifest_dir.map(normalize_display_path),
            "compileTimeManifestDir": env!("CARGO_MANIFEST_DIR"),
            "resolvedWorkspaceRoot": normalize_display_path(resolved_root),
            "expectedWorkspaceRoot": expected_root.map(normalize_display_path),
        });

        let dir_path = Path::new(&evidence_dir);
        std::fs::create_dir_all(dir_path).unwrap_or_else(|err| {
            panic!(
                "maekon-lint source binding failed: cannot create evidence dir {}: {err}",
                dir_path.display()
            )
        });
        let file_path = dir_path.join(format!("binding-{pid}.json"));
        let payload = format!("{record}\n");
        std::fs::write(&file_path, payload).unwrap_or_else(|err| {
            panic!(
                "maekon-lint source binding failed: cannot write evidence file {}: {err}",
                file_path.display()
            )
        });
    });
}

/// Absolute path to the active `maekon-client` workspace root.
///
/// Resolves dynamically from Cargo's runtime `CARGO_MANIFEST_DIR` rather than
/// baking a compile-time worktree path into shared target binaries (#12305).
/// When `MAEKON_LINT_EXPECTED_WORKSPACE_ROOT` is set, verifies canonical path
/// equality and fails closed on mismatch or unobservable roots.
pub fn workspace_root() -> PathBuf {
    let runtime_manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .filter(|value| !value.is_empty())
        .map(|value| canonicalize_dir(Path::new(&value), "runtime CARGO_MANIFEST_DIR"));

    let expected_root = std::env::var_os(EXPECTED_WORKSPACE_ROOT_ENV).map(|value| {
        assert!(
            !value.is_empty(),
            "maekon-lint source binding failed: {EXPECTED_WORKSPACE_ROOT_ENV} is empty"
        );
        canonicalize_dir(Path::new(&value), EXPECTED_WORKSPACE_ROOT_ENV)
    });

    let resolved_root = if let Some(ref manifest_dir) = runtime_manifest_dir {
        workspace_root_from_manifest(manifest_dir, "runtime CARGO_MANIFEST_DIR")
    } else if let Some(ref expected) = expected_root {
        expected.clone()
    } else {
        workspace_root_from_manifest(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            "compile-time CARGO_MANIFEST_DIR",
        )
    };

    assert!(
        resolved_root.join("Cargo.toml").is_file()
            && resolved_root.join("crates/maekon-lint/Cargo.toml").is_file(),
        "maekon-lint source binding failed: resolved root does not look like a maekon-client workspace: {}",
        resolved_root.display()
    );

    if let Some(ref expected) = expected_root {
        assert_eq!(
            &resolved_root,
            expected,
            "maekon-lint source binding mismatch: executable resolved workspace root `{}` \
             does not match expected `{}`",
            normalize_display_path(&resolved_root),
            normalize_display_path(expected),
        );
    }

    record_binding_evidence(
        &resolved_root,
        expected_root.as_deref(),
        runtime_manifest_dir.as_deref(),
    );

    resolved_root
}

/// `true` for `*.yml` / `*.yaml` paths.
#[allow(dead_code)]
pub fn is_yaml(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext == "yml" || ext == "yaml")
}

/// Every CI YAML file that runs on the public runner:
///
/// 1. the flat `.github/workflows/*.yml|*.yaml` set (GitHub only reads workflow
///    definitions from this single directory), PLUS
/// 2. every `*.yml|*.yaml` nested at any depth under `.github/actions/`.
///
/// Composite actions execute on the public runner exactly like workflows, so
/// the same toolchain-pin and forgotten-export invariants must hold for them.
/// The pre-#7081 gates did a flat `read_dir(.github/workflows)` and never
/// descended into `.github/actions/**`, leaving a latent false-negative window
/// (#7081 MLINT-1). Returns a sorted list for deterministic violation output.
#[allow(dead_code)]
pub fn collect_ci_yaml_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let workflows = root.join(".github").join("workflows");
    if let Ok(entries) = std::fs::read_dir(&workflows) {
        for entry in entries.flatten() {
            let path = entry.path();
            if is_yaml(&path) {
                files.push(path);
            }
        }
    }
    collect_yaml_recursive(&root.join(".github").join("actions"), &mut files);
    files.sort();
    files
}

#[allow(dead_code)]
fn collect_yaml_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return; // `.github/actions` is optional (absent on sparse checkouts)
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_yaml_recursive(&path, out);
        } else if is_yaml(&path) {
            out.push(path);
        }
    }
}
