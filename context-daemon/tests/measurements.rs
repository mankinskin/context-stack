#[cfg(all(debug_assertions, unix))]
#[test]
fn a_read_writes_one_private_measurement_line_per_phase() {
    use std::{
        os::unix::fs::MetadataExt,
        time::Duration,
    };

    use context_api::{
        command::{
            Command,
            Request,
        },
        types::{
            Input,
            SavePolicy,
            Split,
        },
    };
    use context_daemon::{
        Caller,
        ExecOptions,
        GraphsConfig,
        Host,
        HostConfig,
    };
    use context_telemetry::{
        Locations,
        Overrides,
        Profile,
        init,
        load,
    };
    use serde_json::Value;

    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let daemon = dir.path().join("daemon");
    std::fs::create_dir(&store).unwrap();
    std::fs::create_dir(&daemon).unwrap();
    let measurement_file = daemon.join("measurements.jsonl");
    let locations = Locations::daemon(
        daemon.join("daemon.log"),
        daemon.join("trace"),
        measurement_file.clone(),
        daemon.join("telemetry.toml"),
    );
    init(load(Profile::Dev, &locations, Overrides::default())).unwrap();

    let mut config = HostConfig::this_process();
    config.timing.graph_idle = Duration::ZERO;
    let host = Host::new(GraphsConfig::new(&store), config);
    let response = host.execute(
        Caller::Anonymous,
        Request::with_id(
            1,
            Command::Read {
                graph: "g".into(),
                inputs: vec![Input::Text {
                    text: "abc".into(),
                    label: None,
                }],
                split: Split::None,
                create: true,
                save: SavePolicy::Defer,
                steps: false,
            },
        ),
        &ExecOptions::default(),
    );
    response.into_result().unwrap();
    host.reap();
    drop(host);

    let contents = std::fs::read_to_string(&measurement_file).unwrap();
    let lines: Vec<Value> = contents
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut kinds: Vec<_> = lines
        .iter()
        .map(|line| {
            assert_eq!(line["name"], "measure.sample");
            assert_eq!(line["target"], "context::measure");
            assert_eq!(line["fields"]["graph"], "g");
            line["fields"]["kind"].as_str().unwrap().to_owned()
        })
        .collect();
    kinds.sort();
    assert_eq!(kinds, ["read", "read_create", "save"]);
    assert!(lines.iter().all(|line| {
        line["fields"]["x"].as_f64().is_some_and(|x| x > 0.0)
            && line["fields"]["seconds"].as_f64().is_some_and(|seconds| seconds > 0.0)
            && line["fields"]["c"].as_f64().is_some_and(|c| c > 0.0)
            && line["fields"]["p"].as_f64().is_some()
    }));
    assert_eq!(std::fs::metadata(measurement_file).unwrap().mode() & 0o777, 0o600);
}
