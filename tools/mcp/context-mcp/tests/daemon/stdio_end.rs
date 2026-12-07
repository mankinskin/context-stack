//! Ending stdio.

use super::*;

#[test]
fn ending_stdio_releases_the_servers_leases() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "abcabca")).is_error);
    let open = a.call("context_open_graph", json!({"graph": "g"}));
    assert!(!open.is_error, "{:?}", open.texts);
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);
    let name = tenant_name(&a);
    let holds = |store: &Store| {
        store.status()["graphs"][0]["leases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|lease| lease["name"] == name.as_str())
    };
    assert!(holds(&store));

    a.end();
    store.wait_until("A's lease is released", |store| !holds(store));
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);
}

#[test]
fn ending_stdio_ends_the_servers_tenant_at_once() {
    let store = Store::new();
    let mut a = Mcp::spawn(store.path(), &[]);
    let mut b = Mcp::spawn(store.path(), &[]);
    assert!(!a.call("context_read", read_args("g", "abcabca")).is_error);
    assert!(!b.call("context_search", json!({"graph": "g", "query": "bca"})).is_error);
    let (a_name, b_name) = (tenant_name(&a), tenant_name(&b));
    let listed = |store: &Store, name: &str| {
        store.status()["tenants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tenant| tenant["name"] == name)
    };
    assert!(listed(&store, &a_name) && listed(&store, &b_name));

    a.end();
    store.wait_until("A's tenant is gone", |store| !listed(store, &a_name));
    assert!(listed(&store, &b_name));
}
