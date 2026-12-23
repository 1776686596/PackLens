use std::path::Path;

use serde::Deserialize;

use crate::adapters::util::{command_exists, first_non_empty_line, resolve_path};
use crate::adapters::EnvironmentAdapter;
use crate::models::{
    detect_install_method, GlobalPackageInfo, ManagedVersion, RuntimeInfo, VersionManagerInfo,
};
use crate::subprocess::run_command;

#[derive(Deserialize)]
struct CondaEnvList {
    envs: Vec<String>,
}

#[derive(Deserialize)]
struct PipPkg {
    name: String,
    version: String,
}

pub struct PythonEnvAdapter;

impl EnvironmentAdapter for PythonEnvAdapter {
    fn name(&self) -> &'static str {
        "python"
    }

    async fn detect_runtimes(&self) -> Vec<RuntimeInfo> {
        if !command_exists("python3") {
            return Vec::new();
        }
        let output = match run_command("python3", &["--version"], 5).await {
            Ok(o) => o,
            Err(e) => {
                tracing::warn!("python3 --version: {e}");
                return Vec::new();
            }
        };
        let line = first_non_empty_line(&output.stdout, &output.stderr);
        let version = if let Some(v) = line.strip_prefix("Python ") {
            v.to_string()
        } else {
            tracing::warn!("unexpected python version: {line}");
            return Vec::new();
        };
        let path = resolve_path("python3").await.unwrap_or_default();
        vec![RuntimeInfo {
            language: "python".into(),
            version,
            install_method: detect_install_method(&path).into(),
            path,
        }]
    }

    async fn detect_version_managers(&self) -> Vec<VersionManagerInfo> {
        let conda_fut = async {
            if !command_exists("conda") {
                return None;
            }
            let output = run_command("conda", &["env", "list", "--json"], 5)
                .await
                .ok()?;
            let versions = serde_json::from_str::<CondaEnvList>(&output.stdout)
                .map(|e| {
                    e.envs
                        .into_iter()
                        .map(|p| ManagedVersion {
                            version: conda_env_name(&p),
                            active: false,
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(VersionManagerInfo {
                name: "conda".into(),
                managed_versions: versions,
                path: resolve_path("conda").await.unwrap_or_default(),
            })
        };

        let uv_fut = async {
            if !command_exists("uv") || run_command("uv", &["--version"], 5).await.is_err() {
                return None;
            }
            Some(VersionManagerInfo {
                name: "uv".into(),
                managed_versions: Vec::new(),
                path: resolve_path("uv").await.unwrap_or_default(),
            })
        };

        let conda_task = tokio::spawn(conda_fut);
        let uv_task = tokio::spawn(uv_fut);
        let conda_vm = conda_task.await.ok().flatten();
        let uv_vm = uv_task.await.ok().flatten();
        let mut managers = Vec::new();
        if let Some(vm) = conda_vm {
            managers.push(vm);
        }
        if let Some(vm) = uv_vm {
            managers.push(vm);
        }
        managers
    }

    async fn list_global_packages(&self) -> Vec<GlobalPackageInfo> {
        let pip_packages_task = tokio::spawn(async {
            if !command_exists("pip3") {
                return Vec::new();
            }
            match run_command("pip3", &["list", "--format=json"], 5).await {
                Ok(output) => serde_json::from_str::<Vec<PipPkg>>(&output.stdout).map_or_else(
                    |e| {
                        tracing::warn!("pip json parse: {e}");
                        Vec::new()
                    },
                    |pkgs| {
                        pkgs.into_iter()
                            .map(|p| GlobalPackageInfo {
                                manager: "pip".into(),
                                name: p.name,
                                version: p.version,
                            })
                            .collect::<Vec<_>>()
                    },
                ),
                Err(e) => {
                    tracing::warn!("pip3 list: {e}");
                    Vec::new()
                }
            }
        });

        let uv_tools_task = tokio::spawn(async {
            if !command_exists("uv") {
                return Vec::new();
            }
            match run_command("uv", &["tool", "list"], 10).await {
                Ok(output) => parse_uv_tool_list(&output.stdout),
                Err(e) => {
                    tracing::warn!("uv tool list: {e}");
                    Vec::new()
                }
            }
        });

        let pipx_apps_task = tokio::spawn(async {
            if !command_exists("pipx") {
                return Vec::new();
            }
            match run_command("pipx", &["list", "--json"], 10).await {
                Ok(output) => parse_pipx_list_json(&output.stdout),
                Err(e) => {
                    tracing::warn!("pipx list --json: {e}");
                    Vec::new()
                }
            }
        });

        let pip_packages = pip_packages_task.await.unwrap_or_default();
        let uv_tools = uv_tools_task.await.unwrap_or_default();
        let pipx_apps = pipx_apps_task.await.unwrap_or_default();
        let mut packages =
            Vec::with_capacity(pip_packages.len() + uv_tools.len() + pipx_apps.len());
        packages.extend(pip_packages);
        packages.extend(uv_tools);
        packages.extend(pipx_apps);

        normalize_global_packages(packages)
    }
}

fn conda_env_name(path: &str) -> String {
    if path.ends_with("/anaconda3") || path.ends_with("/miniconda3") {
        "base".into()
    } else {
        Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path)
            .to_string()
    }
}

fn parse_uv_tool_list(raw: &str) -> Vec<GlobalPackageInfo> {
    let mut items = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with('[') {
            continue;
        }

        let mut parts = trimmed.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        if name.eq_ignore_ascii_case("tool") || name.eq_ignore_ascii_case("name") {
            continue;
        }

        let mut version = None::<String>;
        for token in parts {
            if let Some(v) = normalize_version_token(token) {
                version = Some(v);
                break;
            }
        }

        let Some(version) = version else {
            continue;
        };

        items.push(GlobalPackageInfo {
            manager: "uv".into(),
            name: name.to_string(),
            version,
        });
    }
    items
}

fn parse_pipx_list_json(raw: &str) -> Vec<GlobalPackageInfo> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };

    let Some(venvs) = value.get("venvs").and_then(|v| v.as_object()) else {
        return Vec::new();
    };

    let mut items = Vec::new();
    for (name, detail) in venvs {
        let version = detail
            .get("metadata")
            .and_then(|m| m.get("main_package"))
            .and_then(|p| p.get("package_version"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        items.push(GlobalPackageInfo {
            manager: "pipx".into(),
            name: name.to_string(),
            version,
        });
    }
    items
}

fn normalize_version_token(token: &str) -> Option<String> {
    let trimmed = token
        .trim()
        .trim_end_matches(',')
        .trim_end_matches(':')
        .trim_end_matches(')');
    let normalized = trimmed.trim_start_matches('v');
    let mut chars = normalized.chars();
    let first = chars.next()?;
    if !first.is_ascii_digit() {
        return None;
    }
    Some(normalized.to_string())
}

fn normalize_global_packages(mut packages: Vec<GlobalPackageInfo>) -> Vec<GlobalPackageInfo> {
    packages.sort_by(|a, b| {
        a.manager
            .cmp(&b.manager)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.version.cmp(&b.version))
    });
    packages.dedup_by(|a, b| a.manager == b.manager && a.name == b.name);
    packages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_uv_tool_list_skips_headers_and_extracts_versions() {
        let raw = r"
Tool Version
---- -------
ruff v0.6.0
black 24.2.0
";

        let pkgs = parse_uv_tool_list(raw);
        assert!(pkgs
            .iter()
            .any(|p| p.manager == "uv" && p.name == "ruff" && p.version == "0.6.0"));
        assert!(pkgs
            .iter()
            .any(|p| p.manager == "uv" && p.name == "black" && p.version == "24.2.0"));
        assert!(!pkgs.iter().any(|p| p.name.eq_ignore_ascii_case("tool")));
    }

    #[test]
    fn parse_pipx_list_json_extracts_version() {
        let raw = r#"
{
  "venvs": {
    "black": {
      "metadata": {
        "main_package": {
          "package_version": "24.2.0"
        }
      }
    }
  }
}
"#;

        let pkgs = parse_pipx_list_json(raw);
        assert!(pkgs
            .iter()
            .any(|p| p.manager == "pipx" && p.name == "black" && p.version == "24.2.0"));
    }

    #[test]
    fn normalize_global_packages_sorts_and_dedups() {
        let pkgs = vec![
            GlobalPackageInfo {
                manager: "pipx".into(),
                name: "b".into(),
                version: "1.0.0".into(),
            },
            GlobalPackageInfo {
                manager: "pip".into(),
                name: "a".into(),
                version: "2.0.0".into(),
            },
            GlobalPackageInfo {
                manager: "pip".into(),
                name: "a".into(),
                version: "3.0.0".into(),
            },
        ];

        let out = normalize_global_packages(pkgs);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].manager, "pip");
        assert_eq!(out[0].name, "a");
        assert_eq!(out[1].manager, "pipx");
        assert_eq!(out[1].name, "b");
    }
}
