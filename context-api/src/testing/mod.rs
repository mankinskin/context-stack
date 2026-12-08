//! Fixtures shared by the test suites of the tools (`context-cli`,
//! `context-http`, `context-mcp`), behind the `test-api` feature. The tools
//! enable it as a dev-dependency feature only.

mod dirs;
mod process;
mod server;
mod status;
mod text;

pub use self::{
    dirs::{
        chmod,
        make_private,
        mkdir_private,
        mode,
        private_store,
        private_tempdir,
        private_tempdir_in,
    },
    process::{
        alive,
        ensure_binary,
        spawn_daemon,
        terminate,
        wait_answering,
        wait_exit,
    },
    server::{
        HttpServer,
        TOKEN,
        built_host,
        host_binary,
    },
    status::{
        graph,
        holders,
        lease_count,
        tenant,
        tenant_names,
        tenants_of_kind,
    },
    text::words,
};
