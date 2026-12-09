use std::time::Instant;

use super::Inner;
use crate::work::{
    Kind,
    Work,
    WorkTracker,
};
use context_api::command::{
    CommandResult,
    Outcome,
    Request,
    Response,
};

impl Inner {
    pub(super) fn execute_list(&self, request: Request) -> Response {
        let work = Work::for_command(&request.command, 0);
        let started = self.clock.now();
        let mut tracker = self.list_work_tracker(work, started);
        let response = self.session.execute(request);
        if let Outcome::Ok(CommandResult::Graphs { graphs }) = &response.outcome {
            let store = self.session.store().dir().to_path_buf();
            let mut state = self.lock();
            let models = state.models.entry(store).or_default();
            tracker.record_phase(
                Kind::List,
                graphs.len().max(1) as f64,
                self.clock.now().saturating_duration_since(started),
            );
            tracker.finish(self.clock.now(), models, true);
        }
        response
    }

    pub(super) fn list_work_tracker(
        &self,
        work: Work,
        now: Instant,
    ) -> WorkTracker {
        let store = self.session.store().dir().to_path_buf();
        let models = self.lock().models.get(&store).cloned().unwrap_or_default();
        WorkTracker::new(work, now, models)
    }

    #[cfg(test)]
    pub(super) fn list_models(&self) -> crate::work::Models {
        let store = self.session.store().dir().to_path_buf();
        self.lock().models.get(&store).cloned().unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn set_list_models(&self, models: crate::work::Models) {
        let store = self.session.store().dir().to_path_buf();
        self.lock().models.insert(store, models);
    }
}

#[cfg(test)]
#[test]
fn list_models_are_used_and_persisted_across_requests() {
    use crate::work::{
        Kind,
        Models,
        Phase,
    };
    use context_api::command::Command;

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
    sentinel.observe(Kind::List, 1.0, 0.000_001);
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

#[cfg(test)]
#[test]
fn load_control_trains_only_when_it_actually_loads() {
    use context_api::{
        command::Command,
        types::{
            Input,
            SavePolicy,
            Split,
        },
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
    assert_eq!(host.inner.lock().models[&path].sample_count(Kind::Load), 1);
    host.load(super::Caller::Anonymous, "g", &super::ExecOptions::default()).unwrap();
    assert_eq!(host.inner.lock().models[&path].sample_count(Kind::Load), 1);
}

#[cfg(test)]
#[test]
fn rejected_file_inputs_fail_with_the_reader_authorization_error() {
    use context_api::{
        command::Command,
        error::ErrorKind,
        types::{Input, SavePolicy, Split},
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
