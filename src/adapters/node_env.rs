use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::Path;

use serde::Deserialize;

use crate::adapters::util::{command_exists, first_non_empty_line, resolve_path};
use crate::adapters::EnvironmentAdapter;
use crate::models::{
    detect_install_method, GlobalPackageInfo, ManagedVersion, RuntimeInfo, VersionManagerInfo,
};
use crate::subprocess::run_command;

#[derive(Deserialize)]
struct NpmList {
    dependencies: Option<HashMap<String, NpmDep>>,
}

#[derive(Deserialize)]
struct NpmDep {
    version: Option<String>,
}

pub struct NodeEnvAdapter;

impl EnvironmentAdapter for NodeEnvAdapter {
    fn name(&self) -> &str {
        "node"
    }

    fn detect_runtimes(&self) -> impl Future<Output = Vec<RuntimeInfo>> + Send {
        async move {
            if !command_exists("node") {
                return Vec::new();
            }
            let output = match run_command("node", &["--version"], 5).await {
                Ok(o) => o,
                Err(e) => {
                    tracing::warn!("node --version: {e}");
                    return Vec::new();
                }
            };
            let line = first_non_empty_line(&output.stdout, &output.stderr);
            let version = line.trim_start_matches('v').to_string();
            if version.is_empty() {
                return Vec::new();
            }
            let path = resolve_path("node").await.unwrap_or_default();
            vec![RuntimeInfo {
                language: "node".into(),
                version,
                install_method: detect_install_method(&path).into(),
                path,
            }]
        }
    }

    fn detect_version_managers(&self) -> impl Future<Output = Vec<VersionManagerInfo>> + Send {
        async move {
            let home = match std::env::var("HOME") {
                Ok(h) => h,
                Err(_) => return Vec::new(),
            };
            let nvm_root = Path::new(&home).join(".nvm");
            let node_versions_dir = nvm_root.join("versions/node");
            if !node_versions_dir.exists() {
                return Vec::new();
            }

            let versions = read_nvm_versions_from_dir(&node_versions_dir, &nvm_root);
            if versions.is_empty() {
                return Vec::new();
            }

            vec![VersionManagerInfo {
                name: "nvm".into(),
                managed_versions: versions,
                path: nvm_root.to_string_lossy().into_owned(),
            }]
        }
    }

    fn list_global_packages(&self) -> impl Future<Output = Vec<GlobalPackageInfo>> + Send {
        async move {
            if !command_exists("npm") {
                return Vec::new();
            }
            let output = match run_command("npm", &["list", "-g", "--json", "--depth=0"], 5).await {
                Ok(o) => o,
                Err(e) => {
                    tracing::warn!("npm list -g: {e}");
                    return Vec::new();
                }
            };
            let parsed: NpmList = match serde_json::from_str(&output.stdout) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("npm json parse: {e}");
                    return Vec::new();
                }
            };
            let mut pkgs: Vec<GlobalPackageInfo> = parsed
                .dependencies
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(name, dep)| {
                    dep.version.map(|v| GlobalPackageInfo {
                        manager: "npm".into(),
                        name,
                        version: v,
                    })
                })
                .collect();
            pkgs.sort_by(|a, b| a.name.cmp(&b.name));
            pkgs
        }
    }
}

fn read_nvm_versions_from_dir(node_versions_dir: &Path, nvm_root: &Path) -> Vec<ManagedVersion> {
    let Ok(entries) = fs::read_dir(node_versions_dir) else {
        return Vec::new();
    };
    let names = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            entry.file_name().to_str().map(ToString::to_string)
        })
        .collect::<Vec<_>>();
    let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();
    let active = nvm_active_version(nvm_root);
    nvm_versions_from_dirs(node_versions_dir, &name_refs, active.as_deref())
}

fn nvm_active_version(nvm_root: &Path) -> Option<String> {
    let current = nvm_root.join("current");
    let link = fs::read_link(current).ok()?;
    link.file_name()
        .and_then(|v| v.to_str())
        .filter(|name| is_nvm_version_name(name))
        .map(ToString::to_string)
}

fn nvm_versions_from_dirs(
    _node_versions_dir: &Path,
    dir_names: &[&str],
    active_version: Option<&str>,
) -> Vec<ManagedVersion> {
    let mut versions = dir_names
        .iter()
        .copied()
        .filter(|name| is_nvm_version_name(name))
        .map(|version| ManagedVersion {
            version: version.to_string(),
            active: active_version.is_some_and(|active| active == version),
        })
        .collect::<Vec<_>>();
    versions.sort_by(|a, b| a.version.cmp(&b.version));
    versions.dedup_by(|a, b| a.version == b.version);
    versions
}

fn is_nvm_version_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('v') else {
        return false;
    };
    rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn nvm_versions_from_dirs_does_not_require_sourcing_shell_script() {
        let versions = nvm_versions_from_dirs(
            Path::new("/home/u/.nvm/versions/node"),
            &["v20.11.1", "v18.19.0", "not-a-version"],
            Some("v20.11.1"),
        );

        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].version, "v18.19.0");
        assert!(!versions[0].active);
        assert_eq!(versions[1].version, "v20.11.1");
        assert!(versions[1].active);
    }
}
