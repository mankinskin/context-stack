use super::*;

pub(super) fn leased(dir: &std::path::Path) -> Session {
    let mut config = SessionConfig::new(dir);
    config.keep_open = true;
    config.lease = true;
    Session::new(config)
}

fn search_count(
    session: &Session,
    graph: &str,
    query: &str,
) -> Result<CommandResult, context_api::ErrorResponse> {
    run(session, Command::Search { graph: graph.into(), query: query.into(), view: Default::default(), limits: Default::default() })
}

/// Several lease sessions (one MCP server per agent session) share a
/// graph: none holds a lock between commands, queries see the other
/// sessions' saves, and an exclusive holder blocks only writes.
#[test]
fn leased_sessions_share_graphs() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (leased(dir.path()), leased(dir.path()));
    run(&a, Command::Create { graph: "g".into(), inputs: vec![text("abcabc")], split: Split::None, overwrite: false }).unwrap();
    assert_eq!(info(&b, "g").input_count, 1);
    run(&b, read("g", vec![text("xyzxyz")])).unwrap();
    assert!(search_count(&a, "g", "xyz").is_ok());
    assert_eq!(info(&a, "g").input_count, 2);
    run(&a, read("g", vec![text("abxy")])).unwrap();
    assert_eq!(info(&b, "g").input_count, 3);

    let holder = Session::new(SessionConfig { keep_open: true, ..SessionConfig::new(dir.path()) });
    run(&holder, read("g", vec![text("qq")])).unwrap();
    assert_eq!(info(&a, "g").input_count, 4);
    assert!(search_count(&a, "g", "abc").is_ok());
    assert_eq!(run(&a, read("g", vec![text("zz")])).unwrap_err().kind, ErrorKind::Locked);
    drop(holder);
    run(&a, read("g", vec![text("zz")])).unwrap();
    assert_eq!(info(&b, "g").input_count, 5);

    run(&b, Command::Delete { graph: "g".into() }).unwrap();
    assert_eq!(run(&a, Command::Info { graph: "g".into() }).unwrap_err().kind, ErrorKind::NotFound);
    assert!(a.open_graphs().is_empty());
}

pub(super) fn create_g(session: &Session) {
    run(session, Command::Create { graph: "g".into(), inputs: vec![text("abcabc")], split: Split::None, overwrite: false }).unwrap();
}

#[test]
fn idle_graphs_are_evicted_and_reloaded() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = SessionConfig::new(dir.path());
    config.keep_open = true;
    config.lease = true;
    config.idle_evict = Some(Duration::from_millis(100));
    let session = Session::new(config);
    create_g(&session);
    assert_eq!(session.open_graphs(), ["g"]);
    assert!(session.evict_idle().is_empty());
    thread::sleep(Duration::from_millis(150));
    assert_eq!(session.evict_idle(), ["g"]);
    assert!(session.open_graphs().is_empty());
    search_count(&session, "g", "abc").unwrap();
    assert_eq!(session.open_graphs(), ["g"]);
    // A command start evicts too, and use keeps a graph.
    thread::sleep(Duration::from_millis(150));
    run(&session, Command::List).unwrap();
    assert!(session.open_graphs().is_empty());
    search_count(&session, "g", "abc").unwrap();
    thread::sleep(Duration::from_millis(60));
    search_count(&session, "g", "abc").unwrap();
    thread::sleep(Duration::from_millis(60));
    assert!(session.evict_idle().is_empty());
}

#[test]
fn eviction_saves_dirty_graphs_and_skips_busy_or_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = SessionConfig::new(dir.path());
    config.keep_open = true;
    config.lease = true;
    config.save = SaveMode::Manual;
    config.idle_evict = Some(Duration::ZERO);
    let session = Session::new(config.clone());
    create_g(&session);
    run(&session, read("g", vec![text("xyzxyz")])).unwrap();
    let location = session.store().resolve("g").unwrap();
    let busy = session.open_slot(&location).unwrap();
    assert!(session.evict_idle().is_empty());
    drop(busy);
    assert_eq!(session.evict_idle(), ["g"]);
    assert_eq!(session.store().summary("g").unwrap().input_count, 2);

    config.idle_evict = None;
    let session = Session::new(config);
    search_count(&session, "g", "abc").unwrap();
    assert!(session.evict_idle().is_empty());
    assert_eq!(session.open_graphs(), ["g"]);
}

