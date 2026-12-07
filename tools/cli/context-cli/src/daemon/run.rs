use crate::args::Cli;

/// `daemon run`: the daemon in this process, with the flags of
/// `context-http daemon run`; it logs to `<store>/.daemon.log` unless
/// `--foreground`.
#[cfg(feature = "server")]
pub(super) fn run_daemon(
    cli: &Cli,
    args: &[std::ffi::OsString],
) -> u8 {
    use clap::Parser;

    #[derive(Parser)]
    #[command(name = "context-cli daemon run")]
    struct RunCli {
        #[command(flatten)]
        args: context_http::DaemonArgs,
    }

    let mut argv: Vec<std::ffi::OsString> =
        vec!["context-cli daemon run".into(), "--store".into(), cli.store.clone().into()];
    argv.extend(args.iter().cloned());
    let run = RunCli::try_parse_from(argv).unwrap_or_else(|err| err.exit());
    let filter = || {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    };
    if run.args.foreground {
        crate::runtime::init_logging("info");
    } else {
        match context_http::open_log(&run.args.store) {
            Ok(log) => {
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(filter())
                    .with_ansi(false)
                    .with_writer(std::sync::Mutex::new(log))
                    .try_init();
            },
            Err(err) => {
                eprintln!(
                    "error: cannot open the daemon log in {}: {err}",
                    run.args.store.display()
                );
                return crate::error::EXIT_IO;
            },
        }
    }
    crate::runtime::block_on(context_http::run_daemon(
        run.args.into_config(),
        context_http::shutdown_signal(),
    ))
}
