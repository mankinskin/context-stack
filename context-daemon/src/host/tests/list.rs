use crate::work::{
    Kind,
    Models,
    Phase,
    Sample,
    Work,
};
use context_api::command::{
    Command,
    Request,
};

#[test]
fn list_models_are_used_and_persisted_across_requests() {
    let dir = tempfile::tempdir().unwrap();
    let host = super::Host::new(
        crate::session::SessionConfig::new(dir.path()),
        super::HostConfig::this_process(),
    );
    let response = host.execute(
        super::Caller::Anonymous,
        Request::new(Command::List),
        &super::ExecOptions::default(),
    );
    assert!(response.is_ok());
    assert_eq!(host.inner.list_models().sample_count(Kind::List), 1);

    let mut sentinel = Models::default();
    sentinel.train(Sample::new(Kind::List, 1.0, std::time::Duration::from_micros(1)));
    host.inner.set_list_models(sentinel);
    let started = host.inner.clock.now();
    let tracker = host.inner.list_work_tracker(
        Work::single(Phase::Running, Kind::List, 1.0),
        started,
    );
    assert_eq!(
        tracker.remaining(started),
        std::time::Duration::from_micros(1)
    );

    let response = host.execute(
        super::Caller::Anonymous,
        Request::new(Command::List),
        &super::ExecOptions::default(),
    );
    assert!(response.is_ok());
    assert_eq!(host.inner.list_models().sample_count(Kind::List), 2);
}

#[test]
fn load_control_trains_only_when_it_actually_loads() {
    use context_api::types::{
        Input,
        SavePolicy,
        Split,
    };

    let dir = tempfile::tempdir().unwrap();
    let host = super::Host::new(
        crate::session::SessionConfig::new(dir.path()),
        super::HostConfig::this_process(),
    );
    for command in [
        Command::New { graph: "g".into(), overwrite: false },
        Command::Read {
            graph: "g".into(),
            inputs: vec![Input::Text { text: "warm".into(), label: None }],
            split: Split::None,
            create: false,
            save: SavePolicy::Now,
            steps: false,
        },
    ] {
        assert!(host.execute(
            super::Caller::Anonymous,
            Request::new(command),
            &super::ExecOptions::default(),
        ).is_ok());
    }

    host.close(
        super::Caller::Anonymous,
        "g",
        false,
        false,
        &super::ExecOptions::default(),
    ).unwrap();
    host.load(super::Caller::Anonymous, "g", &super::ExecOptions::default()).unwrap();
    let path = dir.path().join("g.ctx");
    assert_eq!(host.inner.lock().models[&crate::host::state::ModelKey::Graph(path.clone())].sample_count(Kind::Load), 1);
    host.load(super::Caller::Anonymous, "g", &super::ExecOptions::default()).unwrap();
    assert_eq!(host.inner.lock().models[&crate::host::state::ModelKey::Graph(path.clone())].sample_count(Kind::Load), 1);
}

#[test]
fn rejected_file_inputs_fail_with_the_reader_authorization_error() {
    use context_api::{
        error::ErrorKind,
        types::{
            Input,
            SavePolicy,
            Split,
        },
    };

    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::session::SessionConfig::new(dir.path());
    config.allow_fs = Some(dir.path().to_path_buf());
    let host = super::Host::new(config, super::HostConfig::this_process());
    let response = host.execute(
        super::Caller::Anonymous,
        Request::new(Command::Read {
            graph: "g".into(),
            inputs: vec![Input::File {
                path: dir.path().join("missing.txt").display().to_string(),
            }],
            split: Split::None,
            create: false,
            save: SavePolicy::Now,
            steps: false,
        }),
        &super::ExecOptions::default(),
    );
    assert_eq!(
        response.into_result().unwrap_err().kind,
        ErrorKind::InvalidInput
    );
}
