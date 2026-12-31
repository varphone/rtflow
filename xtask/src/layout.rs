use crate::common::root;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn layer_of(name: &str) -> Option<i32> {
    Some(match name {
        "rtflow-core" => 0,
        "rtflow-media" => 1,
        "rtflow-rtp" => 2,
        "rtflow-rtcp" | "rtflow-srtp" | "rtflow-multicast" | "rtflow-security" => 3,
        "rtflow-rtsp" => 4,
        "rtflow-runtime" => 5,
        "rtflow-rtsp-framing" | "rtflow-mount" | "rtflow-pipeline" | "rtflow-http" => 6,
        // rtflow-file embeds the file source/publisher bridge, so it sits
        // above the mount/pipeline primitives it publishes into.
        "rtflow-file" | "rtflow-metrics" | "rtflow-ha" => 7,
        "rtflow-storage" | "rtflow-rtsp-client" | "rtflow-test-source" | "rtflow-capture"
        | "rtflow-shm" => 8,
        "rtflow-hls"
        | "rtflow-http-flv"
        | "rtflow-rtmp"
        | "rtflow-srt"
        | "rtflow-onvif-discovery"
        | "rtflow-webrtc"
        | "rtflow-rtsp-server" => 9,
        // rtflow-gst depends on rtflow-rtsp-server, so it is one layer above
        // the protocol adapters that only sit on hit-less control crates.
        "rtflow-gst" | "rtflow-dash" | "rtflow-admin" | "rtflow-protocol-gateway" => 10,
        "rtflow" => 11,
        "rtflow-server" => 12,
        "rtflow-testkit" => 13,
        _ => return None,
    })
}

fn layer_label(name: &str) -> String {
    match layer_of(name) {
        Some(n) => n.to_string(),
        None => "None".to_string(),
    }
}

fn crate_dirs() -> Vec<(String, PathBuf)> {
    let crates_dir = root().join("crates");
    let mut manifests: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&crates_dir) {
        for entry in entries.flatten() {
            let manifest = entry.path().join("Cargo.toml");
            if manifest.is_file() {
                manifests.push(manifest);
            }
        }
    }
    manifests.sort();
    let mut found = Vec::new();
    for manifest in manifests {
        let text = std::fs::read_to_string(&manifest).unwrap_or_default();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("name") {
                let rest = rest.trim_start();
                if let Some(value) = rest.strip_prefix('=') {
                    let value = value.trim();
                    if let Some(quoted) = value.strip_prefix('"')
                        && let Some(end) = quoted.find('"')
                    {
                        found.push((quoted[..end].to_string(), manifest.clone()));
                    }
                    break;
                }
            }
        }
    }
    found
}

/// Names of all workspace crates under `crates/`.
pub(crate) fn crate_names() -> BTreeSet<String> {
    crate_dirs().into_iter().map(|(name, _)| name).collect()
}

/// True for the dependency tables that are part of the published crate:
/// `[dependencies]`, `[build-dependencies]` and their per-target variants
/// (`[target.'cfg(...)'.dependencies]`). Dev-dependencies are test-only and
/// excluded from the layer contract.
fn is_runtime_dependency_section(section: &str) -> bool {
    section == "dependencies"
        || section == "build-dependencies"
        || section.ends_with(".dependencies")
        || section.ends_with(".build-dependencies")
}

/// Dependency name for an explicit dependency table such as
/// `[dependencies.rtflow-media]` or a target-specific variant.
fn dependency_table_name(section: &str) -> Option<&str> {
    if let Some(rest) = section.strip_prefix("dependencies.") {
        return Some(rest);
    }
    if let Some(rest) = section.strip_prefix("build-dependencies.") {
        return Some(rest);
    }
    for marker in [".dependencies.", ".build-dependencies."] {
        if let Some((_, rest)) = section.split_once(marker) {
            return Some(rest);
        }
    }
    None
}

/// Parse dependency declarations from manifest text. Handles all three
/// spellings Cargo accepts: `name = "1"`, `name = { ... }`,
/// `name.workspace = true`, and explicit `[dependencies.name]` tables
/// (including `[target.'cfg(...)'.dependencies]`).
fn dependencies_from_manifest(text: &str, parent_name: &str) -> BTreeSet<String> {
    let mut deps = BTreeSet::new();
    let mut in_deps = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('[') {
            let Some(end) = rest.find(']') else {
                continue;
            };
            let section = rest[..end].trim();
            in_deps = is_runtime_dependency_section(section);
            if let Some(name) = dependency_table_name(section) {
                let dep = name.trim().trim_matches('"').replace('_', "-");
                if dep.starts_with("rtflow") {
                    deps.insert(dep);
                }
            }
            continue;
        }
        if !in_deps {
            continue;
        }
        let Some((left, _)) = trimmed.split_once('=') else {
            continue;
        };
        // `rtflow-mount.workspace = true` is a dotted key: the dependency
        // name is the part before the first dot, not the final segment.
        let key = left.trim().split('.').next().unwrap_or("").trim();
        let token = key.trim_matches('"').replace('_', "-");
        if token.starts_with("rtflow")
            && token
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            deps.insert(token);
        }
    }
    deps.retain(|d| d != parent_name);
    deps
}

fn dependencies(manifest: &Path) -> BTreeSet<String> {
    let text = std::fs::read_to_string(manifest).unwrap_or_default();
    let parent_name = manifest
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    dependencies_from_manifest(&text, &parent_name)
}

#[allow(clippy::too_many_arguments)]
fn visit(
    node: &str,
    path: &mut Vec<String>,
    edges: &HashMap<String, BTreeSet<String>>,
    state: &mut HashMap<String, u8>,
    problems: &mut i32,
) {
    match state.get(node).copied().unwrap_or(0) {
        1 => {
            let mut shown = path.clone();
            shown.push(node.to_string());
            println!("error: dependency cycle: {}", shown.join(" -> "));
            *problems += 1;
            return;
        }
        2 => return,
        _ => {}
    }
    state.insert(node.to_string(), 1);
    if let Some(deps) = edges.get(node) {
        for dep in deps.clone() {
            if edges.contains_key(&dep) {
                path.push(node.to_string());
                visit(&dep, path, edges, state, problems);
                path.pop();
            }
        }
    }
    state.insert(node.to_string(), 2);
}

pub fn layering(matrix: bool) -> i32 {
    let want_matrix = matrix;
    let manifests = crate_dirs();
    let manifest_names: BTreeSet<String> = manifests.iter().map(|(n, _)| n.clone()).collect();
    let mut edges: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut problems = 0i32;
    let mut unknown: BTreeSet<String> = BTreeSet::new();
    for (name, manifest) in &manifests {
        let deps = dependencies(manifest);
        for dep in &deps {
            if !manifest_names.contains(dep) {
                unknown.insert(format!("{name} -> {dep}"));
                continue;
            }
            if dep == name {
                continue;
            }
            if layer_of(dep).unwrap_or(99) >= layer_of(name).unwrap_or(99) {
                println!(
                    "error: {name} (layer {}) depends on {dep} (layer {}): dependencies must point downwards",
                    layer_label(name),
                    layer_label(dep)
                );
                problems += 1;
            }
        }
        edges.insert(name.clone(), deps);
    }
    for item in &unknown {
        println!("error: unknown workspace dependency {item}");
        problems += 1;
    }
    let mut state: HashMap<String, u8> = HashMap::new();
    let names: Vec<String> = edges.keys().cloned().collect();
    let mut names_sorted = names.clone();
    names_sorted.sort();
    for name in &names_sorted {
        let mut path: Vec<String> = Vec::new();
        visit(name, &mut path, &edges, &mut state, &mut problems);
    }
    if want_matrix {
        let mut sorted = names.clone();
        sorted.sort_by_key(|n| (layer_of(n).unwrap_or(99), n.clone()));
        for name in &sorted {
            let deps = edges
                .get(name)
                .map(|d| d.iter().cloned().collect::<Vec<_>>().join(", "))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".to_string());
            println!(
                "{:>2} {:<22} -> {}",
                layer_of(name).unwrap_or(99),
                name,
                deps
            );
        }
    }
    if problems > 0 {
        println!("\n{problems} layering violation(s)");
        return 1;
    }
    println!("layering: ok");
    0
}

// ---------- tree guardrail (check-tree) ----------

const MAX_LINES: usize = 800;

fn tracked_files(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "ls-files", "-z"])
        .output()
        .expect("run git ls-files");
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

fn collect() -> serde_json::Value {
    let root = root();
    let files = tracked_files(&root);
    let mut path_attributes: Vec<String> = Vec::new();
    let mut oversized: Vec<String> = Vec::new();
    let mut root_entries = BTreeSet::new();
    for rel in &files {
        root_entries.insert(rel.split('/').next().unwrap_or("").to_string());
        if !rel.ends_with(".rs") || !rel.starts_with("crates/") {
            continue;
        }
        let text = std::fs::read(root.join(rel))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if text.contains("#[path") {
            path_attributes.push(rel.clone());
        }
        let lines = text.matches('\n').count() + usize::from(!text.ends_with('\n'));
        if lines > MAX_LINES {
            oversized.push(format!("{rel} ({lines} lines)"));
        }
    }
    path_attributes.sort();
    oversized.sort();
    serde_json::json!({
        "path_attributes": path_attributes,
        "oversized_files": oversized,
        "root_entries": root_entries.into_iter().collect::<Vec<_>>(),
    })
}

fn baseline_set(allowed: &serde_json::Value, key: &str) -> BTreeSet<String> {
    allowed
        .get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn tree(write_baseline: bool) -> i32 {
    let root = root();
    let baseline_path = root.join("scripts/tree-baseline.json");
    let current = collect();
    if write_baseline {
        let text = serde_json::to_string_pretty(&current).unwrap_or_default() + "\n";
        std::fs::write(&baseline_path, text).expect("write baseline");
        println!("wrote scripts/tree-baseline.json");
        return 0;
    }
    let allowed: serde_json::Value = std::fs::read_to_string(&baseline_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    let mut problems = 0i32;
    for (key, label) in [
        ("path_attributes", "#[path] attribute"),
        ("oversized_files", "oversized file"),
        ("root_entries", "unexpected root entry"),
    ] {
        let cur: BTreeSet<String> = current
            .get(key)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let allowed_set = baseline_set(&allowed, key);
        let new: Vec<&String> = cur.difference(&allowed_set).collect();
        let stale: Vec<&String> = allowed_set.difference(&cur).collect();
        for item in &new {
            println!("error: new {label}: {item}");
            problems += 1;
        }
        for item in &stale {
            println!("note: baseline entry fixed, drop it from tree-baseline.json: {item}");
        }
    }
    if problems > 0 {
        println!("\n{problems} layout violation(s)");
        return 1;
    }
    println!("tree: ok");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layering_knows_core_and_umbrella() {
        assert_eq!(layer_of("rtflow-core"), Some(0));
        assert_eq!(layer_of("rtflow"), Some(11));
        assert_eq!(layer_of("rtflow-server"), Some(12));
        assert_eq!(layer_of("nope"), None);
    }

    #[test]
    fn dependencies_parse_every_cargo_spelling() {
        let text = r#"
[dependencies]
rtflow-core.workspace = true
rtflow-rtsp = { workspace = true, optional = true }
serde.workspace = true

[dependencies.rtflow-media]
path = "../rtflow-media"

[target.'cfg(target_os = "linux")'.dependencies]
rtflow-multicast.workspace = true
nix.workspace = true

[dev-dependencies]
rtflow-testkit.workspace = true
"#;
        let deps = dependencies_from_manifest(text, "rtflow-example");
        assert_eq!(
            deps.into_iter().collect::<Vec<_>>(),
            vec![
                "rtflow-core",
                "rtflow-media",
                "rtflow-multicast",
                "rtflow-rtsp"
            ]
        );
    }
}
