//! Manifest guard: `tracing` never gets a compile-time `max_level_*` feature
//! that would silently hide events from runtime sinks.

use std::{
    fs,
    path::{
        Path,
        PathBuf,
    },
};

fn root() -> PathBuf {
    let mut dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    while let Some(parent) = dir.parent() {
        let manifest = parent.join("Cargo.toml");
        if manifest.exists()
            && fs::read_to_string(&manifest).is_ok_and(|s| s.contains("[workspace]"))
        {
            return parent.to_owned();
        }
        dir = parent;
    }
    panic!("workspace root not found from {}", env!("CARGO_MANIFEST_DIR"));
}

fn members() -> Vec<String> {
    let manifest: toml::Table = fs::read_to_string(root().join("Cargo.toml")).unwrap().parse().unwrap();
    manifest["workspace"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn no_max_level_features_of_tracing() {
    let mut manifests = vec![root().join("Cargo.toml")];
    manifests.extend(members().iter().map(|member| root().join(member).join("Cargo.toml")));
    let mut found = Vec::new();
    for manifest in manifests {
        let text = fs::read_to_string(&manifest).unwrap();
        for (number, line) in text.lines().enumerate() {
            if !line.trim_start().starts_with('#') && line.contains("max_level_") {
                found.push(format!("{}:{}: {}", manifest.display(), number + 1, line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "tracing's max_level features hide events from sinks:\n{}",
        found.join("\n")
    );
}
