use super::{
    super::access::Access,
    *,
};
use crate::work::{
    Kind,
    Phase,
    Work,
};

fn read(inputs: Vec<Input>) -> Command {
    Command::Read {
        graph: "g".into(),
        inputs,
        split: Split::Lines,
        create: true,
        save: SavePolicy::Now,
        steps: false,
    }
}

#[test]
fn a_file_input_is_rejected_by_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    std::fs::write(&path, "abc").unwrap();
    let mut config = GraphsConfig::new(dir.path());
    config.allow_fs = Some(dir.path().to_path_buf());
    let host = Host::new(config, HostConfig::this_process());
    let run = |command| {
        host.execute(Caller::Anonymous, Request::new(command), &ExecOptions::default())
            .into_result()
    };
    let summary = |result| match result {
        Ok(CommandResult::Graph(summary)) => summary,
        other => panic!("not a summary: {other:?}"),
    };
    run(Command::New { graph: "g".into(), overwrite: false }).unwrap();
    let text = Input::Text { text: "ab".into(), label: None };
    run(read(vec![text.clone()])).unwrap();
    let before = summary(run(Command::Info { graph: "g".into() }));

    let file = Input::File { path: path.display().to_string() };
    let rejected = run(read(vec![text, file])).unwrap_err();
    assert_eq!(rejected.kind, ErrorKind::InvalidInput);
    let after = summary(run(Command::Info { graph: "g".into() }));
    assert_eq!(
        (after.vertex_count, after.input_count, after.generation),
        (before.vertex_count, before.input_count, before.generation),
    );
}

#[test]
fn a_reads_work_lists_the_exact_chars_of_its_sequences_at_admission() {
    let host = Host::new(
        GraphsConfig::new(tempfile::tempdir().unwrap().path()),
        HostConfig::this_process(),
    );
    let key = host.inner.key("g").unwrap();
    let id = host
        .inner
        .queue_write(
            AdmitRequest {
                key: &key,
                tenant: None,
                access: Access::Write,
                work: Work::single(Phase::Running, Kind::New, 1.0),
                lease: None,
                request: None,
            },
            &ExecOptions::default(),
        )
        .unwrap();
    let blocker = RunGuard::new(&host.inner, &key, &id, None);
    let waiting = Recorder::default();
    let inputs = vec![
        Input::Text { text: "ä\n\nxyz\n".into(), label: Some("a".into()) },
        Input::Text { text: "q\r\nrs".into(), label: None },
    ];
    thread::scope(|scope| {
        let opts = ExecOptions {
            on_event: waiting.opts().on_event,
            ..Default::default()
        };
        let host_ref = &host;
        let reading = scope.spawn(move || {
            host_ref.execute(Caller::Anonymous, Request::with_id(4, read(inputs)), &opts)
        });
        waiting.wait_for(|events| !waits(events).is_empty());
        let chars = {
            let state = host.inner.lock();
            let ticket = state.access[&key.location.path]
                .queue
                .iter()
                .find(|ticket| ticket.request == Some(4))
                .unwrap();
            let phase = ticket.work.phases().iter().find(|p| p.kind == Kind::Read).unwrap();
            phase.sample_size()
        };
        // The line breaks are not part of any sequence: 1 + 3 + 1 + 2.
        assert_eq!(chars, 7.0);
        drop(blocker);
        assert!(reading.join().unwrap().is_ok());
    });
}
