use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use freedesktop_desktop_entry::DesktopEntry;

use crate::adapters::util::command_exists;
use crate::models::parse_canonical_id;
use crate::subprocess::run_command;
use crate::util::{extract_env_assignment, f64_to_u64_saturating, parse_dpkg_owner};

use super::{PackageTarget, SizePathCandidate};

pub(super) async fn collect_candidate_paths(pkg: &PackageTarget) -> Vec<SizePathCandidate> {
    // 1) 优先使用 dpkg 精准枚举（仅在可用时）。
    if let Some(mut targets) = collect_dpkg_targets(pkg).await {
        targets.extend(collect_var_data_targets(pkg));
        targets.extend(collect_user_data_targets(pkg));
        push_desktop_targets(pkg, &mut targets);
        return targets;
    }

    // 2) 其次按来源补充更“贴近真实占用”的路径（即使相关命令缺失，也会回退到通用路径）。
    let mut targets = Vec::new();
    collect_flatpak_targets(pkg, &mut targets).await;
    collect_snap_targets(pkg, &mut targets).await;

    if pkg.install_method == "wine" {
        if let Some(prefix) = wine_prefix_from_pkg(pkg) {
            targets.push(SizePathCandidate {
                path: prefix,
                recursive: true,
            });
        }
    }

    // 3) 通用回退：安装路径 + 常见扩展目录 + desktop 文件（避免出现“无可统计项”）。
    collect_install_path_fallback_targets(pkg, &mut targets);
    targets.extend(collect_var_data_targets(pkg));
    targets.extend(collect_user_data_targets(pkg));
    push_desktop_targets(pkg, &mut targets);

    targets
}

async fn collect_dpkg_targets(pkg: &PackageTarget) -> Option<Vec<SizePathCandidate>> {
    if !command_exists("dpkg-query") {
        return None;
    }

    if pkg.source == "apt" {
        let (_, name) = parse_canonical_id(&pkg.canonical_id);
        let targets = collect_dpkg_package_paths(name).await;
        if !targets.is_empty() {
            return Some(targets);
        }
    }

    if let Some(path) = pkg.install_path.as_deref() {
        if let Some(owner_pkg) = resolve_dpkg_owner_from_path(path).await {
            let targets = collect_dpkg_package_paths(&owner_pkg).await;
            if !targets.is_empty() {
                return Some(targets);
            }
        }
    }

    None
}

async fn collect_flatpak_targets(pkg: &PackageTarget, targets: &mut Vec<SizePathCandidate>) {
    if pkg.source != "flatpak" || !command_exists("flatpak") {
        return;
    }
    let Some(app_id) = canonical_name(&pkg.canonical_id) else {
        return;
    };

    if let Ok(output) = run_command("flatpak", &["info", "--show-location", &app_id], 20).await {
        let location = output.stdout.trim();
        if location.starts_with('/') {
            targets.push(SizePathCandidate {
                path: location.to_string(),
                recursive: true,
            });
        }
    }

    if let Ok(output) = run_command("flatpak", &["info", "--show-runtime", &app_id], 20).await {
        let runtime = output.stdout.trim();
        if !runtime.is_empty() {
            targets.push(SizePathCandidate {
                path: format!("/var/lib/flatpak/runtime/{runtime}"),
                recursive: true,
            });
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let user_data = format!("{}/.var/app/{app_id}", home.trim_end_matches('/'));
        if Path::new(&user_data).is_dir() {
            targets.push(SizePathCandidate {
                path: user_data,
                recursive: true,
            });
        }
    }
}

async fn collect_snap_targets(pkg: &PackageTarget, targets: &mut Vec<SizePathCandidate>) {
    if pkg.source != "snap" || !command_exists("snap") {
        return;
    }
    let Some(name) = canonical_name(&pkg.canonical_id) else {
        return;
    };

    if let Ok(output) = run_command("snap", &["info", &name], 20).await {
        if let Some(installed_size) = parse_snap_installed_size(&output.stdout) {
            targets.push(SizePathCandidate {
                path: format!("/snap/{name}"),
                recursive: true,
            });
            if installed_size > 0 {
                targets.push(SizePathCandidate {
                    path: format!("/var/snap/{name}"),
                    recursive: true,
                });
            }
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let user_data = format!("{}/snap/{name}", home.trim_end_matches('/'));
        if Path::new(&user_data).is_dir() {
            targets.push(SizePathCandidate {
                path: user_data,
                recursive: true,
            });
        }
    }
}

fn collect_install_path_fallback_targets(
    pkg: &PackageTarget,
    targets: &mut Vec<SizePathCandidate>,
) {
    let Some(path) = pkg.install_path.as_deref() else {
        return;
    };

    if pkg.install_method == "conda" {
        if let Some(root) = conda_root_from_install_path(path) {
            targets.push(SizePathCandidate {
                path: root,
                recursive: true,
            });
        }
    }

    if let Some(root) = bundle_root_from_install_path(path) {
        targets.push(SizePathCandidate {
            path: root,
            recursive: true,
        });
    }

    let trimmed = path.trim_end_matches('/');
    let broad_dir = trimmed == "/" || trimmed == "/usr";
    let recursive = if broad_dir {
        false
    } else {
        std::fs::metadata(trimmed).map_or(true, |m| m.is_dir())
    };
    targets.push(SizePathCandidate {
        path: path.to_string(),
        recursive,
    });

    if let Some(opt_root) = extract_opt_root(path) {
        targets.push(SizePathCandidate {
            path: opt_root,
            recursive: true,
        });
    }

    if let Some(name) = Path::new(path)
        .file_stem()
        .and_then(|v| v.to_str())
        .filter(|v| !v.is_empty())
    {
        for extra in [
            format!("/usr/lib/{name}"),
            format!("/usr/share/{name}"),
            format!("/usr/local/lib/{name}"),
            format!("/usr/local/share/{name}"),
        ] {
            targets.push(SizePathCandidate {
                path: extra,
                recursive: true,
            });
        }
    }
}

fn push_desktop_targets(pkg: &PackageTarget, targets: &mut Vec<SizePathCandidate>) {
    let Some(desktop_file) = pkg.desktop_file.as_deref() else {
        return;
    };

    if let Some(workdir) = desktop_workdir_from_file(desktop_file) {
        targets.push(SizePathCandidate {
            path: workdir,
            recursive: true,
        });
    }

    targets.push(SizePathCandidate {
        path: desktop_file.to_string(),
        recursive: false,
    });
}

async fn collect_dpkg_package_paths(package_name: &str) -> Vec<SizePathCandidate> {
    let mut targets = Vec::new();
    if let Ok(output) = run_command("dpkg-query", &["-L", package_name], 20).await {
        for line in output.stdout.lines() {
            let path = line.trim();
            if path.starts_with('/') {
                targets.push(SizePathCandidate {
                    path: path.to_string(),
                    recursive: false,
                });
            }
        }
    }
    targets
}

pub(super) async fn resolve_dpkg_owner_from_path(path: &str) -> Option<String> {
    let mut candidates = vec![path.to_string()];
    if let Ok(real) = std::fs::canonicalize(path) {
        let resolved = real.to_string_lossy().into_owned();
        if resolved.starts_with('/') && resolved != path {
            candidates.push(resolved);
        }
    }

    for candidate in candidates {
        if let Ok(output) = run_command("dpkg-query", &["-S", &candidate], 10).await {
            if let Some(owner) = parse_dpkg_owner(&output.stdout) {
                return Some(owner);
            }
        }
    }
    None
}

fn normalize_loose_key(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in text.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn xdg_dir(env_key: &str, fallback_suffix: &str) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_key) {
        let trimmed = raw.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }

    let Ok(home) = std::env::var("HOME") else {
        return None;
    };
    let home = home.trim().trim_end_matches('/');
    if home.is_empty() {
        return None;
    }
    Some(Path::new(home).join(fallback_suffix))
}

fn is_dot_dir_key_too_generic(key: &str) -> bool {
    let k = normalize_loose_key(key);
    matches!(
        k.as_str(),
        "cache" | "config" | "local" | "share" | "state" | "tmp" | "temp" | "downloads" | "desktop"
    )
}

fn find_matching_child_dirs(base: &Path, key: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if key.trim().is_empty() {
        return out;
    }

    let direct = base.join(key);
    if direct.is_dir() {
        out.push(direct);
    }

    let Ok(base_iter) = std::fs::read_dir(base) else {
        return out;
    };

    let want = normalize_loose_key(key);
    if want.is_empty() {
        return out;
    }

    for entry in base_iter.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.is_empty() || normalize_loose_key(&name) != want {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }

        let path = entry.path();
        if !out.iter().any(|p| p == &path) {
            out.push(path);
        }
    }

    out
}

fn app_key_candidates(pkg: &PackageTarget) -> Vec<String> {
    let mut keys = BTreeSet::<String>::new();

    if let Some(name) = canonical_name(&pkg.canonical_id) {
        keys.insert(name);
    }

    if let Some(desktop_file) = pkg.desktop_file.as_deref() {
        if let Some(stem) = Path::new(desktop_file)
            .file_stem()
            .and_then(|v| v.to_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            keys.insert(stem.to_string());
        }
    }

    if let Some(path) = pkg.install_path.as_deref() {
        let p = Path::new(path);
        if let Some(name) = p
            .file_name()
            .and_then(|v| v.to_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            keys.insert(name.to_string());
        }
        if let Some(stem) = p
            .file_stem()
            .and_then(|v| v.to_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            keys.insert(stem.to_string());
        }
    }

    keys.into_iter().collect()
}

fn collect_user_data_targets(pkg: &PackageTarget) -> Vec<SizePathCandidate> {
    let keys = app_key_candidates(pkg);
    if keys.is_empty() {
        return Vec::new();
    }

    let config_home = xdg_dir("XDG_CONFIG_HOME", ".config");
    let data_home = xdg_dir("XDG_DATA_HOME", ".local/share");
    let cache_home = xdg_dir("XDG_CACHE_HOME", ".cache");
    let state_home = xdg_dir("XDG_STATE_HOME", ".local/state");

    let mut found = BTreeSet::<String>::new();
    let mut targets = Vec::<SizePathCandidate>::new();

    for key in &keys {
        for base in [
            config_home.as_deref(),
            data_home.as_deref(),
            cache_home.as_deref(),
            state_home.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            for dir in find_matching_child_dirs(base, key) {
                let path = dir.to_string_lossy().trim_end_matches('/').to_string();
                if path.starts_with('/') && found.insert(path.clone()) {
                    targets.push(SizePathCandidate {
                        path,
                        recursive: true,
                    });
                }
            }
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim().trim_end_matches('/');
        if !home.is_empty() {
            let home_p = Path::new(home);
            for key in &keys {
                if is_dot_dir_key_too_generic(key) {
                    continue;
                }
                let dot = format!(".{key}");
                for dir in find_matching_child_dirs(home_p, &dot) {
                    let path = dir.to_string_lossy().trim_end_matches('/').to_string();
                    if path.starts_with('/') && found.insert(path.clone()) {
                        targets.push(SizePathCandidate {
                            path,
                            recursive: true,
                        });
                    }
                }
            }
        }
    }

    targets
}

fn collect_var_data_targets(pkg: &PackageTarget) -> Vec<SizePathCandidate> {
    if pkg.source != "apt" && pkg.source != "desktop" {
        return Vec::new();
    }

    let keys = app_key_candidates(pkg);
    if keys.is_empty() {
        return Vec::new();
    }

    let bases = ["/var/lib", "/var/cache", "/var/log"];
    let mut found = BTreeSet::<String>::new();
    let mut targets = Vec::<SizePathCandidate>::new();

    for base in bases {
        let base_p = Path::new(base);
        for key in &keys {
            for dir in find_matching_child_dirs(base_p, key) {
                let path = dir.to_string_lossy().trim_end_matches('/').to_string();
                if path.starts_with('/') && found.insert(path.clone()) {
                    targets.push(SizePathCandidate {
                        path,
                        recursive: true,
                    });
                }
            }
        }
    }

    targets
}

fn desktop_workdir_from_file(desktop_file: &str) -> Option<String> {
    let path = Path::new(desktop_file);
    let de = DesktopEntry::from_path(path, None::<&[&str]>).ok()?;
    let raw = de.path()?.trim();
    if !raw.starts_with('/') {
        return None;
    }
    let normalized = raw.trim_end_matches('/');
    if normalized.is_empty() || normalized == "/" || normalized == "/usr" {
        return None;
    }
    if !Path::new(normalized).is_dir() {
        return None;
    }

    // 避免把整个主目录当作“安装路径”去递归统计，风险太大且容易误触。
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim_end_matches('/');
        if !home.is_empty() && normalized == home {
            return None;
        }
    }

    Some(normalized.to_string())
}

fn wine_prefix_from_desktop_file(desktop_file: &str) -> Option<String> {
    let path = Path::new(desktop_file);
    let de = DesktopEntry::from_path(path, None::<&[&str]>).ok()?;
    let exec_raw = de.exec().unwrap_or_default();
    let prefix = extract_env_assignment(exec_raw, "WINEPREFIX")?;
    if !prefix.starts_with('/') {
        return None;
    }
    let normalized = prefix.trim_end_matches('/').to_string();
    if Path::new(&normalized).is_dir() {
        Some(normalized)
    } else {
        None
    }
}

fn wine_prefix_from_pkg(pkg: &PackageTarget) -> Option<String> {
    if let Some(desktop_file) = pkg.desktop_file.as_deref() {
        if let Some(prefix) = wine_prefix_from_desktop_file(desktop_file) {
            return Some(prefix);
        }
    }

    if let Some(cmd) = pkg.uninstall_command.as_deref() {
        if let Some(prefix) = extract_env_assignment(cmd, "WINEPREFIX") {
            if prefix.starts_with('/') {
                let normalized = prefix.trim_end_matches('/').to_string();
                if Path::new(&normalized).is_dir() {
                    return Some(normalized);
                }
            }
        }
    }

    let Ok(home) = std::env::var("HOME") else {
        return None;
    };
    let candidate = format!("{}/.wine", home.trim_end_matches('/'));
    if Path::new(&candidate).is_dir() {
        Some(candidate)
    } else {
        None
    }
}

fn conda_root_from_install_path(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return None;
    }

    let markers = ["anaconda3", "miniconda3", "mambaforge", "miniforge3"];
    let mut root: Option<String> = None;
    for marker in markers {
        let needle = format!("/{marker}/");
        if let Some(pos) = path.find(&needle) {
            root = Some(format!("{}/{marker}", &path[..pos]));
            break;
        }
        let suffix = format!("/{marker}");
        if path.ends_with(&suffix) {
            root = Some(path.to_string());
            break;
        }
    }

    let mut root = root?;

    // 若命中 envs/<name>，优先统计该环境目录，而不是整个 base。
    if let Some(envs_pos) = path.find("/envs/") {
        if envs_pos > 0 {
            let envs_rest = &path[envs_pos + "/envs/".len()..];
            let env_name = envs_rest.split('/').next().unwrap_or("").trim();
            if !env_name.is_empty() {
                root = format!("{root}/envs/{env_name}");
            }
        }
    }

    let normalized = root.trim_end_matches('/').to_string();
    if !Path::new(&normalized).is_dir() {
        return None;
    }

    // 避免误把整个主目录当作 conda 根目录。
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim_end_matches('/');
        if !home.is_empty() && normalized == home {
            return None;
        }
    }

    Some(normalized)
}

fn bundle_root_from_install_path(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return None;
    }

    let mut current = Path::new(path).parent()?;
    while let Some(parent) = current.parent() {
        let Some(name) = current.file_name().and_then(|v| v.to_str()) else {
            current = parent;
            continue;
        };
        if name != "bin" {
            current = parent;
            continue;
        }

        let root = parent;
        let root_str = root.to_string_lossy().trim_end_matches('/').to_string();
        if root_str.is_empty() || root_str == "/" || root_str == "/usr" {
            return None;
        }

        if let Ok(home) = std::env::var("HOME") {
            let home = home.trim_end_matches('/');
            if !home.is_empty() && root_str == home {
                return None;
            }
        }

        if !root.is_dir() {
            return None;
        }

        let has_hint = root.join("lib").is_dir()
            || root.join("lib64").is_dir()
            || root.join("share").is_dir()
            || root.join("resources").is_dir()
            || root.join("conda-meta").exists();
        if has_hint {
            return Some(root_str);
        }
        return None;
    }

    None
}

fn canonical_name(canonical_id: &str) -> Option<String> {
    let (_, name) = parse_canonical_id(canonical_id);
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn parse_snap_installed_size(text: &str) -> Option<u64> {
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.to_ascii_lowercase().starts_with("installed:") {
            continue;
        }
        let value = trimmed
            .split_once(':')
            .map_or("", |(_, right)| right.trim());
        if value.is_empty() {
            continue;
        }
        if let Some(bytes) = parse_decimal_human_size(value) {
            return Some(bytes);
        }
        for token in value.split_whitespace() {
            let has_unit = token.as_bytes().last().is_some_and(u8::is_ascii_alphabetic);
            if has_unit {
                if let Some(bytes) = parse_decimal_human_size(token) {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

fn parse_decimal_human_size(text: &str) -> Option<u64> {
    let compact: String = text.trim().chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return None;
    }

    let end = compact
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(compact.len());
    let number = compact[..end].parse::<f64>().ok()?;
    let unit = compact[end..].to_ascii_lowercase();

    let mul = match unit.as_str() {
        "" | "b" => 1.0,
        "kb" | "k" => 1_000.0,
        "mb" | "m" => 1_000_000.0,
        "gb" | "g" => 1_000_000_000.0,
        "tb" | "t" => 1_000_000_000_000.0,
        _ => return None,
    };

    Some(f64_to_u64_saturating(number * mul))
}

fn extract_opt_root(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/opt/")?;
    let app = rest.split('/').next()?;
    if app.is_empty() {
        return None;
    }
    Some(format!("/opt/{app}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_opt_root_returns_top_app_dir() {
        assert_eq!(
            extract_opt_root("/opt/google/chrome/chrome"),
            Some("/opt/google".into())
        );
        assert_eq!(extract_opt_root("/usr/bin/foo"), None);
    }

    #[test]
    fn parse_snap_installed_size_parses_decimal_units() {
        let sample = "name: firefox\ninstalled: 280.5MB (42)\n";
        assert_eq!(parse_snap_installed_size(sample), Some(280_500_000));

        let real_snap_info = "name: firefox\ninstalled: 130.0.1-1 (4793) 280MB -\n";
        assert_eq!(parse_snap_installed_size(real_snap_info), Some(280_000_000));
    }

    #[test]
    fn normalize_loose_key_collapses_punctuation() {
        assert_eq!(
            normalize_loose_key("Visual Studio Code"),
            "visual-studio-code"
        );
        assert_eq!(normalize_loose_key("  foo__bar  "), "foo-bar");
    }
}
