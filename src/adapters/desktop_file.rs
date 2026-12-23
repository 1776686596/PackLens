use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use freedesktop_desktop_entry::DesktopEntry;
use tokio::process::Command;
use tokio::time::timeout;
use walkdir::WalkDir;

use crate::adapters::util::{command_exists, elapsed_ms, file_size_if_regular};
use crate::adapters::PackageAdapter;
use crate::models::{detect_install_method, make_canonical_id, AdapterResult, Package};
use crate::util::{extract_env_assignment, extract_exec_path, resolve_in_path};

pub struct DesktopFileAdapter;

impl PackageAdapter for DesktopFileAdapter {
    fn name(&self) -> &'static str {
        "desktop-file"
    }

    fn is_available(&self) -> bool {
        true
    }

    async fn list_packages(&self) -> AdapterResult<Package> {
        let started = Instant::now();
        let (parsed, warnings) = tokio::task::spawn_blocking(scan_desktop_entries_blocking)
            .await
            .unwrap_or_else(|e| (Vec::new(), vec![format!("desktop-file worker failed: {e}")]));

        let apt_paths: Vec<String> = parsed
            .iter()
            .filter(|entry| entry.install_method == "apt")
            .filter_map(|entry| entry.resolved_exec_path.as_deref())
            .filter(|path| path.starts_with('/'))
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let dpkg_owners = resolve_dpkg_owners_batch(&apt_paths).await;
        let items = parsed
            .into_iter()
            .map(|entry| build_package_from_parsed(entry, &dpkg_owners))
            .collect();

        AdapterResult {
            items,
            warnings,
            duration_ms: elapsed_ms(&started),
        }
    }
}

struct ParsedDesktop {
    name: String,
    description: String,
    source: &'static str,
    install_method: &'static str,
    key: String,
    exec_raw: String,
    resolved_exec_path: Option<String>,
    size: Option<u64>,
    icon_name: Option<String>,
    desktop_file_path: String,
}

fn scan_desktop_entries_blocking() -> (Vec<ParsedDesktop>, Vec<String>) {
    let mut parsed = Vec::new();
    let mut warnings = Vec::new();
    let mut resolve_cache: HashMap<String, Option<String>> = HashMap::new();

    for dir in desktop_dirs() {
        if !dir.exists() {
            continue;
        }

        for entry in WalkDir::new(&dir).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let is_desktop = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("desktop"));
            if !is_desktop {
                continue;
            }

            match parse_desktop_entry(path, &mut resolve_cache) {
                Ok(Some(item)) => parsed.push(item),
                Ok(None) => {}
                Err(warning) => warnings.push(warning),
            }
        }
    }

    (parsed, warnings)
}

fn parse_desktop_entry(
    path: &Path,
    resolve_cache: &mut HashMap<String, Option<String>>,
) -> Result<Option<ParsedDesktop>, String> {
    let de = DesktopEntry::from_path(path, None::<&[&str]>)
        .map_err(|e| format!("desktop-file: failed to parse {}: {e}", path.display()))?;

    if de.no_display() || de.hidden() {
        return Ok(None);
    }

    let exec_raw = de.exec().unwrap_or_default();
    let exec_path = extract_exec_path(exec_raw);
    let resolved_exec_path = resolve_exec_path_sync(exec_path.clone(), resolve_cache);
    let install_method = detect_install_method_for_desktop(exec_raw, resolved_exec_path.as_deref());
    let source = source_from_install_method(install_method);

    let fallback = path
        .file_stem()
        .and_then(|v| v.to_str())
        .filter(|v| !v.is_empty())
        .unwrap_or("unknown")
        .to_string();

    let mut key = exec_basename(exec_path.as_deref()).unwrap_or_else(|| fallback.clone());
    if install_method == "flatpak" {
        if let Some(app_id) = extract_flatpak_app_id(exec_raw) {
            key = app_id;
        }
    }
    if install_method == "wine" {
        if let Some(wine_target_key) = extract_wine_target_key(exec_raw) {
            key = wine_target_key;
        }
    }

    let name = de
        .name::<&str>(&[])
        .map(std::borrow::Cow::into_owned)
        .filter(|v| !v.is_empty())
        .unwrap_or(fallback);

    let description = de
        .comment::<&str>(&[])
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default();

    let desktop_file_path = path.to_string_lossy().into_owned();
    let size = resolved_exec_path.as_deref().and_then(file_size_if_regular);

    Ok(Some(ParsedDesktop {
        name,
        description,
        source,
        install_method,
        key,
        exec_raw: exec_raw.to_string(),
        resolved_exec_path,
        size,
        icon_name: de.icon().map(ToString::to_string),
        desktop_file_path,
    }))
}

fn build_package_from_parsed(
    entry: ParsedDesktop,
    dpkg_owners: &HashMap<String, String>,
) -> Package {
    let key = if entry.install_method == "apt" {
        entry
            .resolved_exec_path
            .as_deref()
            .and_then(|path| dpkg_owners.get(path))
            .cloned()
            .unwrap_or(entry.key)
    } else {
        entry.key
    };

    let install_path = entry
        .resolved_exec_path
        .clone()
        .or_else(|| Some(entry.desktop_file_path.clone()));

    let uninstall_command = uninstall_hint(
        entry.install_method,
        &key,
        entry.resolved_exec_path.as_deref(),
        &entry.exec_raw,
        Some(&entry.desktop_file_path),
    );

    Package {
        canonical_id: make_canonical_id(entry.source, &key),
        name: entry.name,
        version: String::new(),
        source: entry.source.to_string(),
        install_method: entry.install_method.to_string(),
        install_path,
        uninstall_command,
        size: entry.size,
        description: entry.description,
        icon_name: entry.icon_name,
        desktop_file: Some(entry.desktop_file_path),
    }
}

fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(Path::new(&home).join(".local/share/applications"));
    }
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    dirs
}

fn detect_install_method_for_desktop(exec_raw: &str, exec_path: Option<&str>) -> &'static str {
    if extract_steam_game_id(exec_raw).is_some() {
        return "steam";
    }
    if extract_flatpak_app_id(exec_raw).is_some() {
        return "flatpak";
    }
    if is_wine_exec(exec_raw, exec_path) {
        return "wine";
    }

    match exec_path {
        Some(path) if path.ends_with(".AppImage") => "appimage",
        Some(path) if path.contains("/snap/") => "snap",
        Some(path) if path.contains("/flatpak/") => "flatpak",
        Some(path) => {
            let method = detect_install_method(path);
            if method == "unknown" {
                "manual"
            } else {
                method
            }
        }
        None => "manual",
    }
}

fn source_from_install_method(install_method: &str) -> &str {
    match install_method {
        "apt" | "snap" | "flatpak" | "appimage" | "steam" => install_method,
        _ => "manual",
    }
}

fn exec_basename(exec_path: Option<&str>) -> Option<String> {
    let p = exec_path?;
    let fname = Path::new(p)
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or(p);
    let stem = Path::new(fname)
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or(fname);
    if stem.is_empty() {
        None
    } else {
        Some(stem.to_string())
    }
}

fn uninstall_hint(
    install_method: &str,
    key: &str,
    exec_path: Option<&str>,
    exec_raw: &str,
    desktop_file: Option<&str>,
) -> Option<String> {
    match install_method {
        "apt" => Some(format!("sudo apt remove {key}")),
        "snap" => Some(format!("sudo snap remove {key}")),
        "flatpak" => Some(format!("flatpak uninstall {key}")),
        "npm" => Some(format!("npm uninstall -g {key}")),
        "cargo" => Some(format!("cargo uninstall {key}")),
        "uv" => Some(format!("uv tool uninstall {key}")),
        "pipx" => Some(format!("pipx uninstall {key}")),
        "steam" => Some(build_steam_uninstall_command(exec_raw)),
        "wine" => Some(build_wine_uninstall_command(exec_raw)),
        "appimage" => exec_path.map(|p| build_manual_uninstall_command(Some(p), desktop_file, key)),
        "manual" => Some(build_manual_uninstall_command(exec_path, desktop_file, key)),
        _ => None,
    }
}

fn extract_flatpak_app_id(exec_raw: &str) -> Option<String> {
    let tokens = parse_exec_tokens(exec_raw);
    let flatpak_pos = tokens.iter().position(|token| {
        Path::new(token)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "flatpak")
    })?;

    if tokens.get(flatpak_pos + 1).is_none_or(|t| t != "run") {
        return None;
    }

    for token in tokens.iter().skip(flatpak_pos + 2) {
        if token.starts_with('-') {
            continue;
        }
        return Some(token.to_string());
    }

    None
}

fn extract_steam_game_id(exec_raw: &str) -> Option<String> {
    let tokens = parse_exec_tokens(exec_raw);
    for token in tokens {
        let Some(rest) = token.strip_prefix("steam://rungameid/") else {
            continue;
        };
        let game_id: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !game_id.is_empty() {
            return Some(game_id);
        }
    }
    None
}

fn is_flatpak_steam_exec(exec_raw: &str) -> bool {
    let tokens = parse_exec_tokens(exec_raw);
    let has_flatpak = tokens.iter().any(|token| {
        Path::new(token)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "flatpak")
    });
    has_flatpak
        && tokens
            .iter()
            .any(|token| token == "com.valvesoftware.Steam")
}

fn build_steam_uninstall_command(exec_raw: &str) -> String {
    let Some(game_id) = extract_steam_game_id(exec_raw) else {
        return "steam".to_string();
    };

    if is_flatpak_steam_exec(exec_raw) {
        format!("flatpak run com.valvesoftware.Steam steam://uninstall/{game_id}")
    } else {
        format!("steam steam://uninstall/{game_id}")
    }
}

fn build_manual_uninstall_command(
    exec_path: Option<&str>,
    desktop_file: Option<&str>,
    key: &str,
) -> String {
    let mut paths = Vec::<String>::new();

    if let Some(exec) = exec_path {
        let cleaned = exec.trim();
        if !cleaned.is_empty() && cleaned != "-" && !paths.iter().any(|f| f == cleaned) {
            paths.push(cleaned.to_string());
        }
    }

    if let Some(desktop) = desktop_file {
        let cleaned = desktop.trim();
        if !cleaned.is_empty() && cleaned != "-" && !paths.iter().any(|f| f == cleaned) {
            paths.push(cleaned.to_string());
        }
    }

    if paths.is_empty() {
        format!("manual uninstall (remove executable/app dir): {key}")
    } else {
        let quoted_paths = paths
            .iter()
            .map(|path| format!("'{}'", shell_quote_single(path)))
            .collect::<Vec<_>>()
            .join(" ");
        format!("manual uninstall: inspect and remove manually: {quoted_paths}")
    }
}

fn parse_exec_tokens(exec_raw: &str) -> Vec<String> {
    let mut tokens = exec_raw
        .split_whitespace()
        .map(|token| token.trim_matches('"').trim_matches('\''))
        .filter(|token| !token.is_empty() && !token.starts_with('%'))
        .map(ToString::to_string)
        .collect::<Vec<_>>();

    if tokens.first().is_some_and(|token| token == "env") {
        tokens.remove(0);
    }
    while tokens.first().is_some_and(|token| token.contains('=')) {
        tokens.remove(0);
    }

    tokens
}

fn is_wine_exec(exec_raw: &str, exec_path: Option<&str>) -> bool {
    if exec_path.is_some_and(is_wine_command_token) {
        return true;
    }
    let tokens = parse_exec_tokens(exec_raw);
    tokens
        .first()
        .is_some_and(|token| is_wine_command_token(token))
}

fn is_wine_command_token(token: &str) -> bool {
    let name = Path::new(token)
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or(token)
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "wine" | "wine64" | "wine-stable" | "wine-staging" | "wine-development"
    )
}

fn extract_wine_target_exec(exec_raw: &str) -> Option<String> {
    let tokens = parse_exec_tokens(exec_raw);
    let wine_pos = tokens
        .iter()
        .position(|token| is_wine_command_token(token))?;

    let args: Vec<&str> = tokens
        .iter()
        .skip(wine_pos + 1)
        .map(String::as_str)
        .filter(|token| !token.starts_with('-') && *token != "start" && *token != "/unix")
        .collect();

    for (index, token) in args.iter().enumerate() {
        if !token.contains('\\') && !token.contains(':') {
            continue;
        }

        let mut combined = (*token).to_string();
        if has_windows_exec_extension(&combined) {
            return Some(combined);
        }

        for suffix in args.iter().skip(index + 1) {
            combined.push(' ');
            combined.push_str(suffix);
            if has_windows_exec_extension(&combined) {
                return Some(combined);
            }
        }
    }

    args.iter()
        .rev()
        .find(|token| has_windows_exec_extension(token))
        .map(|token| (*token).to_string())
}

fn has_windows_exec_extension(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("msi"))
}

fn extract_wine_target_key(exec_raw: &str) -> Option<String> {
    let target = extract_wine_target_exec(exec_raw)?;
    let normalized = target.replace('\\', "/");
    Path::new(&normalized)
        .file_stem()
        .and_then(|v| v.to_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
}

fn shell_quote_single(text: &str) -> String {
    text.replace('\'', "'\\''")
}

fn build_wine_uninstall_command(exec_raw: &str) -> String {
    let prefix_part = extract_env_assignment(exec_raw, "WINEPREFIX")
        .map(|prefix| format!("WINEPREFIX='{}' ", shell_quote_single(&prefix)))
        .unwrap_or_default();

    if let Some(target_exec) = extract_wine_target_exec(exec_raw) {
        format!(
            "{}wine '{}' /uninstall || {}wine uninstaller",
            prefix_part,
            shell_quote_single(&target_exec),
            prefix_part
        )
    } else {
        format!("{prefix_part}wine uninstaller")
    }
}

async fn resolve_dpkg_owners_batch(paths: &[String]) -> HashMap<String, String> {
    if paths.is_empty() || !command_exists("dpkg-query") {
        return HashMap::new();
    }

    // Batch all paths into a single dpkg-query invocation so dpkg only parses
    // /var/lib/dpkg/info/*.list once instead of once per .desktop file.
    let mut cmd = Command::new("dpkg-query");
    cmd.arg("-S")
        .args(paths)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .kill_on_drop(true);

    let Ok(Ok(output)) = timeout(Duration::from_secs(15), cmd.output()).await else {
        return HashMap::new();
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_dpkg_owner_batch(&stdout)
}

fn parse_dpkg_owner_batch(stdout: &str) -> HashMap<String, String> {
    let mut owners = HashMap::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("dpkg-query:") {
            continue;
        }
        let Some((owner_list, path)) = trimmed.split_once(": ") else {
            continue;
        };
        let Some(owner) = owner_list.split(',').next().map(str::trim) else {
            continue;
        };
        let path = path.trim();
        if !owner.is_empty() && path.starts_with('/') {
            owners.insert(path.to_string(), owner.to_string());
        }
    }
    owners
}

fn resolve_exec_path_sync(
    exec_path: Option<String>,
    cache: &mut HashMap<String, Option<String>>,
) -> Option<String> {
    let path = exec_path?;
    if path.contains('/') {
        return Some(path);
    }

    if let Some(cached) = cache.get(&path) {
        return cached.clone();
    }

    let resolved = resolve_in_path(&path).map(|p| p.to_string_lossy().into_owned());
    cache.insert(path, resolved.clone());
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::parse_dpkg_owner;

    #[test]
    fn detect_flatpak_install_method_from_exec_raw() {
        assert_eq!(
            detect_install_method_for_desktop(
                "/usr/bin/flatpak run org.mozilla.firefox",
                Some("/usr/bin/flatpak")
            ),
            "flatpak"
        );
        assert_eq!(
            detect_install_method_for_desktop(
                "env FOO=bar flatpak run --branch=stable org.gnome.Calculator",
                Some("/usr/bin/flatpak")
            ),
            "flatpak"
        );
    }

    #[test]
    fn detect_install_method_from_exec_path() {
        assert_eq!(
            detect_install_method_for_desktop("/snap/bin/firefox %u", Some("/snap/bin/firefox")),
            "snap"
        );
        assert_eq!(
            detect_install_method_for_desktop(
                "/home/u/Tool.AppImage",
                Some("/home/u/Tool.AppImage")
            ),
            "appimage"
        );
        assert_eq!(
            detect_install_method_for_desktop("/usr/bin/gedit", Some("/usr/bin/gedit")),
            "apt"
        );
    }

    #[test]
    fn extract_flatpak_app_id_from_exec() {
        assert_eq!(
            extract_flatpak_app_id("flatpak run org.mozilla.firefox %u"),
            Some("org.mozilla.firefox".to_string())
        );
        assert_eq!(
            extract_flatpak_app_id(
                "env BAMF_DESKTOP_FILE_HINT=/var/lib/flatpak/app/org.mozilla.firefox foo=bar flatpak run --arch=x86_64 org.mozilla.firefox"
            ),
            Some("org.mozilla.firefox".to_string())
        );
    }

    #[test]
    fn parse_dpkg_owner_with_arch_and_multi_owner() {
        assert_eq!(
            parse_dpkg_owner("libc6:amd64: /usr/lib/x86_64-linux-gnu/libc.so.6\n"),
            Some("libc6:amd64".to_string())
        );
        assert_eq!(
            crate::util::parse_dpkg_owner("python3, python3-minimal: /usr/bin/python3\n"),
            Some("python3".to_string())
        );
    }

    #[test]
    fn parse_dpkg_owner_batch_maps_multiple_paths() {
        let out = "bash: /usr/bin/bash\npython3, python3-minimal: /usr/bin/python3\ndpkg-query: no path found matching pattern /nope\n";
        let owners = parse_dpkg_owner_batch(out);
        assert_eq!(
            owners.get("/usr/bin/bash").map(String::as_str),
            Some("bash")
        );
        assert_eq!(
            owners.get("/usr/bin/python3").map(String::as_str),
            Some("python3")
        );
        assert_eq!(owners.len(), 2);
    }

    #[test]
    fn uninstall_hint_uses_install_method() {
        assert_eq!(
            uninstall_hint("apt", "firefox", None, "", None),
            Some("sudo apt remove firefox".to_string())
        );
        assert_eq!(
            uninstall_hint("flatpak", "org.mozilla.firefox", None, "", None),
            Some("flatpak uninstall org.mozilla.firefox".to_string())
        );
    }

    #[test]
    fn manual_uninstall_prefers_real_paths() {
        let cmd = uninstall_hint(
            "manual",
            "foo",
            Some("/opt/foo/foo"),
            "",
            Some("/home/u/.local/share/applications/foo.desktop"),
        )
        .expect("manual uninstall command");
        assert!(cmd.contains("manual uninstall"));
        assert!(cmd.contains("/opt/foo/foo"));
        assert!(!cmd.contains("rm -f"));
        assert!(!cmd.contains("rm -rf"));
        assert!(cmd.contains("'/home/u/.local/share/applications/foo.desktop'"));
    }

    #[test]
    fn detect_wine_install_method() {
        assert_eq!(
            detect_install_method_for_desktop(
                "env WINEPREFIX=/home/u/.wine-game wine C:\\\\Games\\\\foo\\\\foo.exe",
                Some("/usr/bin/wine")
            ),
            "wine"
        );
    }

    #[test]
    fn extract_wine_target_key_from_exec() {
        assert_eq!(
            extract_wine_target_key("wine C:\\\\Program Files\\\\FooGame\\\\foo.exe"),
            Some("foo".to_string())
        );
    }

    #[test]
    fn build_wine_uninstall_command_with_prefix() {
        let cmd = build_wine_uninstall_command(
            "env WINEPREFIX=/home/u/.wine-foo wine C:\\\\Games\\\\foo\\\\foo.exe",
        );
        assert!(cmd.contains("WINEPREFIX='/home/u/.wine-foo'"));
        assert!(cmd.contains("wine 'C:\\\\Games\\\\foo\\\\foo.exe' /uninstall"));
        assert!(cmd.contains("wine uninstaller"));
    }

    #[test]
    fn detect_steam_install_method() {
        assert_eq!(
            detect_install_method_for_desktop(
                "steam steam://rungameid/570",
                Some("/usr/games/steam")
            ),
            "steam"
        );
    }

    #[test]
    fn extract_steam_game_id_from_exec() {
        assert_eq!(
            extract_steam_game_id("steam steam://rungameid/730 -silent"),
            Some("730".to_string())
        );
    }

    #[test]
    fn build_steam_uninstall_command_from_exec() {
        assert_eq!(
            build_steam_uninstall_command("steam steam://rungameid/570"),
            "steam steam://uninstall/570"
        );
        assert_eq!(
            build_steam_uninstall_command(
                "flatpak run com.valvesoftware.Steam steam://rungameid/730"
            ),
            "flatpak run com.valvesoftware.Steam steam://uninstall/730"
        );
    }
}
