use std::collections::HashSet;
use std::io::Read;

// Print publishable workspace crates in dependency order (Kahn).
// Port of scripts/publish-order.py: reads `cargo metadata` JSON from stdin,
// prints one crate name per line in dependency order. Used by
// scripts/publish-crates.sh. Internal release helper (hidden subcommand).

pub fn order() -> i32 {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        eprintln!("publish-order: failed to read stdin");
        return 1;
    }
    let meta: serde_json::Value = match serde_json::from_str(&input) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("publish-order: invalid metadata json: {e}");
            return 1;
        }
    };
    let Some(packages) = meta.get("packages").and_then(|v| v.as_array()) else {
        eprintln!("publish-order: metadata has no packages array");
        return 1;
    };
    // Publishable packages in metadata order (publish != []), as the Python版.
    let mut names: Vec<String> = Vec::new();
    for p in packages {
        let unpublished =
            matches!(p.get("publish"), Some(serde_json::Value::Array(a)) if a.is_empty());
        if !unpublished
            && let Some(name) = p.get("name").and_then(|v| v.as_str()) {
                names.push(name.to_string());
            }
    }
    let internal: HashSet<&str> = names.iter().map(|s| s.as_str()).collect();
    // deps[i] = internal dependencies of names[i] (all dependency kinds).
    let mut deps: Vec<HashSet<String>> = Vec::with_capacity(names.len());
    for p in packages {
        let Some(name) = p.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(idx) = names.iter().position(|n| n == name) else {
            continue;
        };
        let mut set: HashSet<String> = HashSet::new();
        if let Some(arr) = p.get("dependencies").and_then(|v| v.as_array()) {
            for d in arr {
                if let Some(dep) = d.get("name").and_then(|v| v.as_str())
                    && internal.contains(dep) {
                        set.insert(dep.to_string());
                    }
            }
        }
        deps.insert(idx, set);
    }
    // Kahn with the same queue discipline as the Python版: ready starts in
    // package order; newly-ready packages append in package order.
    let mut ready: Vec<usize> = (0..names.len()).filter(|&i| deps[i].is_empty()).collect();
    let mut order: Vec<usize> = Vec::new();
    let mut head = 0usize;
    while head < ready.len() {
        let idx = ready[head];
        head += 1;
        order.push(idx);
        let done = names[idx].clone();
        for (other, dep_set) in deps.iter_mut().enumerate() {
            if order.contains(&other) || ready.contains(&other) {
                continue;
            }
            dep_set.remove(&done);
            if dep_set.is_empty() {
                ready.push(other);
            }
        }
    }
    if order.len() < names.len() {
        let mut leftover: Vec<&str> = names
            .iter()
            .enumerate()
            .filter(|(i, _)| !order.contains(i))
            .map(|(_, n)| n.as_str())
            .collect();
        leftover.sort_unstable();
        eprintln!(
            "publish-order: dependency cycle among: {}",
            leftover.join(", ")
        );
        return 1;
    }
    let lines: Vec<&str> = order.iter().map(|&i| names[i].as_str()).collect();
    println!("{}", lines.join("\n"));
    0
}
