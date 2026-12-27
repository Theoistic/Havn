//! The `havn` binary.
//!
//! This crate is the composition root: the one place that names concrete
//! backends and hands them to `havn-engine`. Everything else in the workspace
//! depends on traits. It also holds the CLI, which is a thin layer over
//! `havn-client`.

mod agent;
mod cli;
mod client;
mod dns;
mod git;
mod local;
mod probe;
mod proxy;
mod runtimes;
mod senders;
mod server;
mod servers;
mod service;
mod settings;
mod storage;
mod table;
mod target;
mod tls;
#[cfg(feature = "embed-ui")]
mod ui;
mod update;
mod usage;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Cli, Command};
use crate::update::Start;

/// Windows gives a program's first thread 1 MiB of stack, an eighth of what
/// Linux does. A build that is not optimised needs more to read the arguments
/// of as many commands as there are.
const STACK: usize = 8 * 1024 * 1024;

fn main() -> ExitCode {
    let thread = std::thread::Builder::new().stack_size(STACK).spawn(run);
    let ended = thread.expect("the system starts a thread").join();
    // A panic has said why itself.
    ended.unwrap_or(ExitCode::FAILURE)
}

#[tokio::main]
async fn run() -> ExitCode {
    // Before anything is read, even the arguments: this may be a new version
    // that did not stay up the last time.
    let serves = std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "server");
    let start = match serves.then(Start::of_this_process).transpose() {
        Ok(start) => start.unwrap_or_default(),
        Err(error) => return failed(&error),
    };
    let cli = Cli::try_parse().unwrap_or_else(|error| {
        start.ended(Err(error.to_string()));
        error.exit()
    });
    let outcome = match cli.command {
        Command::Server(args) => {
            let ended = server::run(*args, &start).await;
            start.ended(
                ended
                    .as_ref()
                    .map(drop)
                    .map_err(|error| format!("{error:#}")),
            );
            ended
        }
        Command::Join(args) => agent::join(args).await,
        Command::Agent(args) => agent::run(args).await,
        Command::Restore(args) => local::restore(&args).await,
        Command::KeyExport(installation) => local::export_key(&installation),
        Command::Client(command) => client::run(&cli.connection, command).await,
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(&error),
    }
}

fn failed(error: &anyhow::Error) -> ExitCode {
    eprintln!("error: {error:#}");
    ExitCode::FAILURE
}
