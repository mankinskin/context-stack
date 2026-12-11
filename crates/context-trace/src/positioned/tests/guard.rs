//! Workspace dependency guards for the core stack crates:
//! - Only `context-insert` and `context-read` enable `context-trace/edit`.
//! - Stack crates depend only on lower stack layers (`trace < search < insert < read`).
//! - No normal dependency on a stack crate enables `test-api`.

/// Only `context-insert` and `context-read` may enable `context-trace/edit`:
/// neither through a dependency's feature list nor through one of their own
/// features.
#[test]
fn only_insertion_and_the_reader_enable_the_edit_feature() {
    const ALLOWED: [&str; 2] = ["context-insert", "context-read"];
    let output = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    assert!(packages.iter().any(|p| p["name"] == "context-trace"));
    let mut users = std::collections::BTreeSet::new();
    for package in packages {
        let name = package["name"].as_str().unwrap();
        let by_dependency = package["dependencies"].as_array().unwrap().iter().any(|dependency| {
            dependency["name"] == "context-trace"
                && dependency["features"].as_array().unwrap().iter().any(|f| f == "edit")
        });
        let by_feature = package["features"].as_object().unwrap().values().any(|enables| {
            enables.as_array().unwrap().iter().any(|f| {
                f == "context-trace/edit" || f == "context-trace?/edit"
            })
        });
        if by_dependency || by_feature {
            users.insert(name);
        }
    }
    for user in &users {
        assert!(ALLOWED.contains(user), "{user} must not enable context-trace/edit");
    }
}

/// The crate layering (crate ownership plan §2.1), for every dependency
/// kind (normal, dev, build): the stack crates depend only on lower stack
/// crates (trace < search < insert < read); only legacy crates and the
/// `ngrams` oracle depend on legacy crates; a legacy crate depends only on
/// lower legacy crates, never on context-search, -insert or -read.
#[test]
fn crates_depend_only_on_lower_layers() {
    const STACK: [&str; 4] = ["context-trace", "context-search", "context-insert", "context-read"];
    const LEGACY: [&str; 4] = [
        "context-trace-legacy",
        "context-search-legacy",
        "context-insert-legacy",
        "context-read-legacy",
    ];
    let output = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    let layer = |order: &[&str], name: &str| order.iter().position(|crate_name| *crate_name == name);
    let mut checked = 0;
    for package in packages {
        let name = package["name"].as_str().unwrap();
        let dependencies = package["dependencies"].as_array().unwrap();
        for dependency in dependencies.iter().map(|d| d["name"].as_str().unwrap()) {
            if dependency == name {
                continue;
            }
            if let (Some(own), Some(other)) = (layer(&STACK, name), layer(&STACK, dependency)) {
                assert!(other < own, "{name} must not depend on {dependency} (higher layer)");
            }
            if let (Some(own), Some(other)) = (layer(&LEGACY, name), layer(&LEGACY, dependency)) {
                assert!(other < own, "{name} must not depend on {dependency} (higher layer)");
            }
            if layer(&LEGACY, name).is_some() {
                assert!(
                    layer(&STACK, dependency).is_none_or(|other| other == 0),
                    "{name} must not depend on {dependency}: legacy crates use only context-trace"
                );
            }
            if layer(&LEGACY, dependency).is_some() {
                assert!(
                    layer(&LEGACY, name).is_some() || name == "ngrams",
                    "{name} must not depend on the legacy crate {dependency}"
                );
            }
            checked += 1;
        }
    }
    assert!(checked > 0);
    for name in STACK.iter().chain(&LEGACY) {
        assert!(packages.iter().any(|p| p["name"] == *name), "{name} missing from the workspace");
    }
}

/// Release builds of downstream crates don't run the debug graph validation
/// (reader scaling plan S3, D3): no normal dependency on a stack crate
/// enables `test-api`; tests and benches get it through dev-dependencies.
/// The frozen `*-legacy` crates are exempt.
#[test]
fn no_normal_dependency_enables_test_api() {
    const STACK: [&str; 4] = ["context-trace", "context-search", "context-insert", "context-read"];
    let output = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    let mut checked = 0;
    for package in packages {
        let name = package["name"].as_str().unwrap();
        if name.ends_with("-legacy") {
            continue;
        }
        for dependency in package["dependencies"].as_array().unwrap() {
            let dependency_name = dependency["name"].as_str().unwrap();
            if !dependency["kind"].is_null() || !STACK.contains(&dependency_name) {
                continue;
            }
            assert!(
                !dependency["features"].as_array().unwrap().iter().any(|f| f == "test-api"),
                "{name}: the normal dependency on {dependency_name} must not enable test-api \
                 (use a dev-dependency)"
            );
            checked += 1;
        }
    }
    assert!(checked > 0);
}
