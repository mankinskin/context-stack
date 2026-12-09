use super::*;
use crate::ops::read::ReadSignal;

#[test]
fn resolution_boundaries_follow_real_read_and_create_operations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    std::fs::write(&path, "é\nx\n").unwrap();
    let mut config = SessionConfig::new(dir.path());
    config.keep_open = true;
    config.allow_fs = Some(dir.path().to_path_buf());
    let session = Session::new(config);
    for create in [true, false] {
        let inputs = vec![
            Input::File {
                path: path.display().to_string(),
            },
            text("λ"),
            text(""),
        ];
        let command = if create {
            Command::Create {
                graph: "g".into(),
                inputs,
                split: Split::Lines,
                overwrite: false,
            }
        } else {
            let mut command = read("g", inputs);
            if let Command::Read { split, save, .. } = &mut command {
                *split = Split::Lines;
                *save = SavePolicy::Defer;
            }
            command
        };
        let signals = Arc::new(StdMutex::new(Vec::new()));
        let captured = signals.clone();
        session
            .execute_signals(
                Request::new(command),
                Arc::new(move |s| {
                    captured.lock().unwrap().push(s.clone());
                }),
            )
            .into_result()
            .unwrap();
        let signals: Vec<_> = signals
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !matches!(s, ReadSignal::ResolutionProgress { .. }))
            .cloned()
            .collect();
        assert_eq!(signals[0], ReadSignal::Resolving);
        assert_eq!(signals[1], ReadSignal::Resolved { bytes: 7 });
        let items_at = if create {
            assert_eq!(signals[2], ReadSignal::Created);
            3
        } else {
            2
        };
        assert_eq!(
            signals[items_at],
            ReadSignal::Items {
                items: vec![
                    (format!("{}:1", path.display()), 1),
                    (format!("{}:2", path.display()), 1),
                    ("<text>:1".into(), 1),
                ]
            }
        );
        assert_eq!(signals[items_at + 1], ReadSignal::Item { index: 0 });
    }

    std::fs::write(&path, [0xff]).unwrap();
    let signals = Arc::new(StdMutex::new(Vec::new()));
    let captured = signals.clone();
    let command = Command::Create {
        graph: "failed".into(),
        inputs: vec![Input::File {
            path: path.display().to_string(),
        }],
        split: Split::None,
        overwrite: false,
    };
    assert!(
        !session
            .execute_signals(
                Request::new(command),
                Arc::new(move |s| {
                    captured.lock().unwrap().push(s.clone());
                })
            )
            .is_ok()
    );
    assert_eq!(*signals.lock().unwrap(), vec![ReadSignal::Resolving]);
    assert!(
        run(
            &session,
            Command::Info {
                graph: "failed".into()
            }
        )
        .is_err()
    );
}
