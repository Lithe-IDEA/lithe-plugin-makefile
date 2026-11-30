//! Windows `PATH` normalization for `make` invocations and launch plans.
//!
//! Native Windows GNU Make (such as WinLibs/MinGW `make.exe`) inherits Windows'
//! `PATH`, where `C:\Windows\System32` (containing WSL's `bash.exe` launcher)
//! precedes Git for Windows' `usr\bin`. When a Makefile runs a script whose
//! shebang is `#!/usr/bin/env bash`, Make launches `env bash <windows-path>`,
//! hitting WSL `bash.exe` which strips backslashes from the Windows path and
//! fails. Prepending a native Windows POSIX `usr\bin` directory (Git Bash,
//! MSYS2, or Cygwin) ahead of the WSL shim keeps `make` recipes and nested
//! scripts in the same native Windows POSIX environment.

use serde_json::{Map, Value};
use std::ffi::OsString;
use std::path::Path;

/// Normalizes a Windows `;`-separated `PATH` so a native POSIX tool directory
/// (containing `sh.exe` and `bash.exe`) precedes any WSL `bash.exe` shim
/// directory (`System32` or `Microsoft\WindowsApps`).
///
/// Returns `None` when a native POSIX directory already precedes every WSL shim
/// (including when no WSL shim is present and a native POSIX directory is on
/// `PATH`), or when no native POSIX directory can be found.
pub fn normalize_windows_path(
    current_path: &str,
    make_program: &str,
    existing_dir: impl Fn(&str) -> bool,
    has_file: impl Fn(&str, &str) -> bool,
    extra_candidates: &[String],
) -> Option<String> {
    let entries: Vec<&str> = current_path
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect();

    let mut first_wsl_index: Option<usize> = None;
    let mut first_native_index: Option<usize> = None;

    for (index, entry) in entries.iter().enumerate() {
        let dir = unquote_entry(entry);
        if first_wsl_index.is_none() && is_wsl_shim_dir(dir, &has_file) {
            first_wsl_index = Some(index);
        }
        if first_native_index.is_none()
            && is_native_posix_bin_dir(dir, &existing_dir, &has_file)
        {
            first_native_index = Some(index);
        }
    }

    if let Some(native_idx) = first_native_index {
        let already_ahead_of_wsl = match first_wsl_index {
            None => true,
            Some(wsl_idx) => native_idx < wsl_idx,
        };
        if already_ahead_of_wsl {
            return None;
        }
    }

    let chosen = pick_native_posix_bin(
        &entries,
        make_program,
        first_native_index,
        &existing_dir,
        &has_file,
        extra_candidates,
    )?;

    let chosen_canon = canonical_dir(&chosen);
    let mut result = Vec::with_capacity(entries.len() + 1);
    result.push(chosen);
    for entry in entries {
        if canonical_dir(entry) == chosen_canon {
            continue;
        }
        result.push(unquote_entry(entry).to_string());
    }
    Some(result.join(";"))
}

fn pick_native_posix_bin(
    entries: &[&str],
    make_program: &str,
    first_native_index: Option<usize>,
    existing_dir: &impl Fn(&str) -> bool,
    has_file: &impl Fn(&str, &str) -> bool,
    extra_candidates: &[String],
) -> Option<String> {
    // 1. Directory containing the resolved make executable (e.g. MSYS2/Cygwin usr\bin).
    if let Some(make_dir) = windows_parent(make_program) {
        if is_native_posix_bin_dir(&make_dir, existing_dir, has_file) {
            return Some(make_dir);
        }
    }

    // 2. First native POSIX directory already present later in PATH.
    if let Some(index) = first_native_index {
        return Some(unquote_entry(entries[index]).to_string());
    }

    // 3. Sibling ..\usr\bin next to git.exe on PATH (default Git for Windows install
    // puts Git\cmd on PATH while POSIX tools live in Git\usr\bin).
    for entry in entries {
        let dir = unquote_entry(entry);
        if has_file(dir, "git.exe") {
            if let Some(usr_bin) = windows_sibling_usr_bin(dir) {
                if is_native_posix_bin_dir(&usr_bin, existing_dir, has_file) {
                    return Some(usr_bin);
                }
            }
        }
    }

    // 4. Standard Windows Git / MSYS2 installation paths.
    for candidate in extra_candidates {
        let dir = unquote_entry(candidate);
        if is_native_posix_bin_dir(dir, existing_dir, has_file) {
            return Some(dir.to_string());
        }
    }

    None
}

fn is_wsl_shim_dir(dir: &str, has_file: &impl Fn(&str, &str) -> bool) -> bool {
    let canon = canonical_dir(dir);
    (canon.ends_with("\\system32") || canon.ends_with("\\microsoft\\windowsapps"))
        && has_file(dir, "bash.exe")
}

fn is_native_posix_bin_dir(
    dir: &str,
    existing_dir: &impl Fn(&str) -> bool,
    has_file: &impl Fn(&str, &str) -> bool,
) -> bool {
    existing_dir(dir)
        && !is_wsl_shim_dir(dir, has_file)
        && has_file(dir, "sh.exe")
        && has_file(dir, "bash.exe")
}

fn unquote_entry(entry: &str) -> &str {
    let trimmed = entry.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn canonical_dir(dir: &str) -> String {
    let unquoted = unquote_entry(dir);
    let mut out = String::with_capacity(unquoted.len());
    let mut prev_sep = false;
    for ch in unquoted.chars() {
        let mapped = if ch == '/' { '\\' } else { ch.to_ascii_lowercase() };
        if mapped == '\\' {
            if !prev_sep || out.is_empty() || out == "\\" {
                out.push('\\');
            }
            prev_sep = true;
        } else {
            out.push(mapped);
            prev_sep = false;
        }
    }
    while out.len() > 1 && out.ends_with('\\') && !(out.len() == 3 && out.as_bytes()[1] == b':') {
        out.pop();
    }
    out
}

fn windows_parent(path: &str) -> Option<String> {
    let unquoted = unquote_entry(path);
    let trimmed = unquoted.trim_end_matches(['\\', '/']);
    let idx = trimmed.rfind(['\\', '/'])?;
    if idx == 0 {
        return Some(trimmed[..1].to_string());
    }
    let parent = &trimmed[..idx];
    if parent.len() == 2 && parent.as_bytes()[1] == b':' {
        Some(format!("{parent}\\"))
    } else {
        Some(parent.to_string())
    }
}

fn windows_sibling_usr_bin(dir: &str) -> Option<String> {
    let parent = windows_parent(dir)?;
    let trimmed = parent.trim_end_matches(['\\', '/']);
    Some(format!("{trimmed}\\usr\\bin"))
}

/// Reads `PATH` (matching any casing such as `Path`) from `(key, value)` pairs.
pub fn read_path_from_pairs(pairs: &[(OsString, OsString)]) -> Option<String> {
    pairs
        .iter()
        .rev()
        .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| v.to_string_lossy().into_owned())
}

/// Replaces any case-insensitive `PATH` entries in `pairs` with a single `PATH`.
pub fn upsert_path_in_pairs(pairs: &mut Vec<(OsString, OsString)>, new_path: &str) {
    pairs.retain(|(k, _)| !k.to_string_lossy().eq_ignore_ascii_case("PATH"));
    pairs.push((OsString::from("PATH"), OsString::from(new_path)));
}

/// Reads `PATH` (matching any casing such as `Path`) from a JSON object map.
pub fn read_path_from_json_map(map: &Map<String, Value>) -> Option<String> {
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .and_then(|(_, v)| v.as_str())
        .map(str::to_string)
}

/// Replaces any case-insensitive `PATH` entries in a JSON map with `"PATH"`.
pub fn upsert_path_in_json_map(map: &mut Map<String, Value>, new_path: String) {
    let keys: Vec<String> = map
        .keys()
        .filter(|k| k.eq_ignore_ascii_case("PATH"))
        .cloned()
        .collect();
    for key in keys {
        map.remove(&key);
    }
    map.insert("PATH".to_string(), Value::String(new_path));
}

#[cfg(windows)]
fn standard_posix_candidates() -> Vec<String> {
    let mut candidates = Vec::new();
    for var in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(var) {
            let root = root.to_string_lossy();
            if !root.is_empty() {
                candidates.push(format!("{}\\Git\\usr\\bin", root.trim_end_matches(['\\', '/'])));
            }
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = local.to_string_lossy();
        if !local.is_empty() {
            candidates.push(format!(
                "{}\\Programs\\Git\\usr\\bin",
                local.trim_end_matches(['\\', '/'])
            ));
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let profile = profile.to_string_lossy();
        if !profile.is_empty() {
            candidates.push(format!(
                "{}\\scoop\\apps\\git\\current\\usr\\bin",
                profile.trim_end_matches(['\\', '/'])
            ));
        }
    }
    candidates.push(r"C:\msys64\usr\bin".to_string());
    candidates
}

#[cfg(windows)]
fn normalize_windows_path_on_host(current_path: &str, make_program: &Path) -> Option<String> {
    let candidates = standard_posix_candidates();
    let make_text = make_program.to_string_lossy();
    normalize_windows_path(
        current_path,
        &make_text,
        |dir| Path::new(dir).is_dir(),
        |dir, file| Path::new(dir).join(file).is_file(),
        &candidates,
    )
}

/// Ensures `env_pairs` carries a normalized Windows `PATH` ahead of WSL shims
/// when spawning `make` directly via `process::run`.
#[cfg(windows)]
pub fn apply_to_process_env(make_program: &Path, env_pairs: &mut Vec<(OsString, OsString)>) {
    let current = read_path_from_pairs(env_pairs).unwrap_or_else(|| {
        std::env::var_os("PATH")
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    if let Some(updated) = normalize_windows_path_on_host(&current, make_program) {
        upsert_path_in_pairs(env_pairs, &updated);
    }
}

/// Ensures a `prepareRun` launch environment carries a normalized Windows `PATH`
/// ahead of WSL shims so host-launched `make` commands find native POSIX tools.
#[cfg(windows)]
pub fn apply_to_launch_env(make_program: &Path, environment: &mut Map<String, Value>) {
    let current = read_path_from_json_map(environment).unwrap_or_else(|| {
        std::env::var_os("PATH")
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    if let Some(updated) = normalize_windows_path_on_host(&current, make_program) {
        upsert_path_in_json_map(environment, updated);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    struct FakeFs {
        dirs: BTreeSet<String>,
        files: BTreeMap<String, BTreeSet<String>>,
    }

    impl FakeFs {
        fn new() -> Self {
            Self {
                dirs: BTreeSet::new(),
                files: BTreeMap::new(),
            }
        }

        fn add_file(&mut self, dir: &str, name: &str) {
            let key = canonical_dir(dir);
            self.dirs.insert(key.clone());
            self.files
                .entry(key)
                .or_default()
                .insert(name.to_ascii_lowercase());
        }

        fn has_dir(&self, dir: &str) -> bool {
            self.dirs.contains(&canonical_dir(dir))
        }

        fn has_file(&self, dir: &str, name: &str) -> bool {
            self.files
                .get(&canonical_dir(dir))
                .is_some_and(|set| set.contains(&name.to_ascii_lowercase()))
        }
    }

    #[test]
    fn prepends_git_usr_bin_when_wsl_precedes_it() {
        let mut fs = FakeFs::new();
        fs.add_file(r"C:\Windows\System32", "bash.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "bash.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "sh.exe");

        let current = r"C:\Windows\System32;C:\Tools;C:\Program Files\Git\usr\bin";
        let got = normalize_windows_path(
            current,
            r"C:\WinLibs\mingw64\bin\make.exe",
            |d| fs.has_dir(d),
            |d, f| fs.has_file(d, f),
            &[],
        );

        assert_eq!(
            got.as_deref(),
            Some(r"C:\Program Files\Git\usr\bin;C:\Windows\System32;C:\Tools")
        );
    }

    #[test]
    fn leaves_path_unchanged_when_native_posix_already_precedes_wsl() {
        let mut fs = FakeFs::new();
        fs.add_file(r"C:\Program Files\Git\usr\bin", "bash.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "sh.exe");
        fs.add_file(r"C:\Windows\System32", "bash.exe");

        let current = r"C:\Program Files\Git\usr\bin;C:\Windows\System32";
        let got = normalize_windows_path(
            current,
            "make",
            |d| fs.has_dir(d),
            |d, f| fs.has_file(d, f),
            &[],
        );

        assert_eq!(got, None);
    }

    #[test]
    fn discovers_git_usr_bin_from_git_cmd_on_path() {
        let mut fs = FakeFs::new();
        fs.add_file(r"C:\Windows\System32", "bash.exe");
        fs.add_file(r"C:\Program Files\Git\cmd", "git.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "bash.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "sh.exe");

        let current = r"C:\Windows\System32;C:\Program Files\Git\cmd";
        let got = normalize_windows_path(
            current,
            r"C:\WinLibs\mingw64\bin\make.exe",
            |d| fs.has_dir(d),
            |d, f| fs.has_file(d, f),
            &[],
        );

        assert_eq!(
            got.as_deref(),
            Some(r"C:\Program Files\Git\usr\bin;C:\Windows\System32;C:\Program Files\Git\cmd")
        );
    }

    #[test]
    fn prefers_make_program_directory_when_it_is_native_posix_bin() {
        let mut fs = FakeFs::new();
        fs.add_file(r"C:\Windows\System32", "bash.exe");
        fs.add_file(r"C:\msys64\usr\bin", "make.exe");
        fs.add_file(r"C:\msys64\usr\bin", "bash.exe");
        fs.add_file(r"C:\msys64\usr\bin", "sh.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "bash.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "sh.exe");

        let current = r"C:\Windows\System32;C:\Program Files\Git\usr\bin";
        let got = normalize_windows_path(
            current,
            r"C:\msys64\usr\bin\make.exe",
            |d| fs.has_dir(d),
            |d, f| fs.has_file(d, f),
            &[],
        );

        assert_eq!(
            got.as_deref(),
            Some(r"C:\msys64\usr\bin;C:\Windows\System32;C:\Program Files\Git\usr\bin")
        );
    }

    #[test]
    fn falls_back_to_standard_candidates_and_deduplicates_case_insensitively() {
        let mut fs = FakeFs::new();
        fs.add_file(r"C:\Users\me\AppData\Local\Microsoft\WindowsApps", "bash.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "bash.exe");
        fs.add_file(r"C:\Program Files\Git\usr\bin", "sh.exe");

        let current = r"C:\Users\me\AppData\Local\Microsoft\WindowsApps;c:/program files/git/usr/bin/;C:\Tools";
        let got = normalize_windows_path(
            current,
            "make",
            |d| fs.has_dir(d),
            |d, f| fs.has_file(d, f),
            &[r"C:\Program Files\Git\usr\bin".to_string()],
        );

        // Git\usr\bin was after WindowsApps, so it is moved to the front and deduplicated.
        assert_eq!(
            got.as_deref(),
            Some(r"c:/program files/git/usr/bin/;C:\Users\me\AppData\Local\Microsoft\WindowsApps;C:\Tools")
        );
    }

    #[test]
    fn returns_none_when_no_native_posix_shell_exists() {
        let mut fs = FakeFs::new();
        fs.add_file(r"C:\Windows\System32", "bash.exe");

        let got = normalize_windows_path(
            r"C:\Windows\System32",
            r"C:\WinLibs\mingw64\bin\make.exe",
            |d| fs.has_dir(d),
            |d, f| fs.has_file(d, f),
            &[r"C:\Program Files\Git\usr\bin".to_string()],
        );

        assert_eq!(got, None);
    }

    #[test]
    fn upserts_path_case_insensitively_in_pairs_and_json_map() {
        let mut pairs = vec![
            (OsString::from("Path"), OsString::from("old")),
            (OsString::from("FOO"), OsString::from("bar")),
        ];
        assert_eq!(read_path_from_pairs(&pairs).as_deref(), Some("old"));
        upsert_path_in_pairs(&mut pairs, "new");
        assert_eq!(
            pairs,
            vec![
                (OsString::from("FOO"), OsString::from("bar")),
                (OsString::from("PATH"), OsString::from("new")),
            ]
        );

        let mut map = Map::new();
        map.insert("Path".to_string(), Value::String("old".to_string()));
        map.insert("FOO".to_string(), Value::String("bar".to_string()));
        assert_eq!(read_path_from_json_map(&map).as_deref(), Some("old"));
        upsert_path_in_json_map(&mut map, "new".to_string());
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("Path"), None);
        assert_eq!(map.get("PATH").and_then(Value::as_str), Some("new"));
    }
}
