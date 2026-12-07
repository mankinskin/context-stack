//! Readers of the JSON of `daemon status` (the `status` object: `tenants`,
//! `graphs`, each with its `leases`).

use serde_json::Value;

/// The tenant with `public_id`.
pub fn tenant<'a>(
    status: &'a Value,
    public_id: &str,
) -> Option<&'a Value> {
    status["tenants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["public_id"] == public_id)
}

/// The status of graph `name`.
pub fn graph<'a>(
    status: &'a Value,
    name: &str,
) -> Option<&'a Value> {
    status["graphs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["graph"] == name)
}

/// The tenant ids that hold a lease on graph `name`.
pub fn holders(
    status: &Value,
    name: &str,
) -> Vec<String> {
    graph(status, name)
        .map(|g| {
            g["leases"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["public_id"].as_str().unwrap().into())
                .collect()
        })
        .unwrap_or_default()
}

/// The number of leases on graph `name` (0 for an unknown graph).
pub fn lease_count(
    status: &Value,
    name: &str,
) -> usize {
    graph(status, name)
        .map_or(0, |g| g["leases"].as_array().unwrap().len())
}

/// The tenants of `kind` (all when `None`).
pub fn tenants_of_kind<'a>(
    status: &'a Value,
    kind: Option<&str>,
) -> Vec<&'a Value> {
    status["tenants"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| kind.is_none_or(|kind| t["kind"] == kind))
        .collect()
}

/// The names of the tenants of `kind` (all when `None`).
pub fn tenant_names(
    status: &Value,
    kind: Option<&str>,
) -> Vec<String> {
    tenants_of_kind(status, kind)
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}
