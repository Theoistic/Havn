# Working on Havn

How to build Havn from source, run it while you develop, test a change and extend it. How the code is arranged is in [docs/architecture.md](docs/architecture.md), and how a version is published in [docs/releasing.md](docs/releasing.md). If you want to use Havn, start with [the documentation](https://theoistic.github.io/Havn/docs/what-is-havn/) instead.

## Build and run

You need [Rust](https://rustup.rs). On Debian and Ubuntu, first run `apt install build-essential git pkg-config libssl-dev`.

```sh
cargo xtask dist                                     # builds the web UI, then the binary with it inside
target/release/havn server --runtime mock --dev      # havn.exe on Windows
```

The result is one binary that needs no other file and keeps its state in `./havn-data`. [Try Havn](website/docs/try-havn.md#run-it-with-made-up-containers) says how to sign in, also without a passkey.

- `--runtime mock` needs no Docker: containers are records in memory with made-up load. They are gone when the server stops, and the engine starts them again from its state. Leave it out to use the local Docker engine.
- `--dev` gives stopping containers one second instead of the app's own grace.

A plain `cargo build -p havn` leaves the web UI out, which is quicker for work on the server.

On Linux, `cargo xtask package` makes the archive that [the installation](website/docs/install.md) starts from.

### Work on the web UI

The UI also runs without a server, on a simulated cluster in the browser:

```sh
cargo xtask ui     # then open http://localhost:8642
```

Reload the page after a change: it is built again first. If it does not compile, the page says so and the errors are in the terminal. The **Demo** button in the corner makes things go wrong on request (a server stops reporting, the connection drops, the next deploy fails), speeds up time and starts over.

Which of the two the page runs on is decided once, when it loads: on the server when the server that served it says so (`havn-api` puts `<meta name="havn-backend" content="server">` in every page), on the simulation otherwise. Add `?demo` to any address of a real server to get the simulation there instead. The **Demo** button never appears on a real server.

## Check a change

```sh
cargo xtask check                                        # the format, both lints and every test
cargo build -p havn
python tools/docker_smoke.py --start target/debug/havn   # Havn on this computer's Docker, for a few minutes
```

`.github/workflows/check.yml` runs the first on Linux and Windows for every change, and the other two on Linux. `pages.yml` puts [the website](website/README.md#publishing-it) on GitHub Pages. The parts of the first can be run by themselves: `cargo test --workspace` (also the dependency rules, `-p arch-check`), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all --check` and `cargo clippy -p havn-ui-dioxus --target wasm32-unknown-unknown -- -D warnings`.

These run only when asked for: `cargo test -p havn-conformance --test docker -- --ignored` checks what a container engine must do. `cargo test -p havn -- --ignored pebble` orders a wildcard certificate from Pebble, Let's Encrypt's test server; `crates/havn/src/tls/pebble.rs` says how to start it. The parts `certificates`, `scan`, `marketplace` and `cleaning` of `docker_smoke.py` have to be named; its first lines say what they need.

A change to a command, a setting, or a tool for AI agents needs its line in [website/docs](website/docs): tests in `crates/havn` and `crates/havn-api` fail until it is there. For a setting they go by `crates/havn/havn.example.toml`, so name it there first. When a link of the website leads nowhere, a test in `tools/xtask` fails, or one in `ui/demo` if the link is to the demo.

The UI's tests press thousands of buttons; `havn-ui-contract`, `havn-ui-core` and `havn-ui-demo` are always optimised so they take minutes, not tens of minutes.

## How the UI is tested

The tests of the UI run under `cargo test`, without a browser, because a screen is data and a click is a value.

- **Flows** (`ui/demo/tests/<area>.rs`): press buttons and type into fields by their labels, let simulated time pass, read the screen.
- **Rules that hold everywhere** (`Harness::problems`): a control that is switched off says why, a table that can be empty says so, every link leads to a page that exists, nothing can be sent while the connection is lost.
- **Pressing everything** (`Harness::explore`): from a starting page, every button, field and link is tried to a depth. After each step the rules are checked, plus a few about behaviour: a command that loses data is only sent from a confirmation, typing never sends, every command is answered.
- **Every page in every situation** (`ui/demo/tests/everywhere.rs`): a crawler follows every link in each state the simulated cluster can be put in.

A new screen, or a new way for things to go wrong (`scenarios()` in a `ui/demo` module), is covered by the last two without a new test.

The same `Harness` drives the real engine: it is generic over the `Backend`. `crates/havn-engine/tests/flows.rs` runs the flows the engine makes real (creating an app, scaling, a deploy that succeeds, one whose new container crashes and leaves the old release serving, rollback, cancel, a crash restarted, a restart of Havn that loses nothing) against the engine on the mock runtime, on a clock of the test's own, and checks every page for the rules above. `crates/havn-api/tests/roundtrip.rs` drives a server through `havn-client` over real HTTP, and `crates/havn-api/tests/mcp.rs` as an AI agent does.

## Extend Havn

- **A container engine**: a new `havn-runtime-<name>` crate implementing `ContainerRuntime` and a `RuntimeFactory`, a conformance test for it, and one feature-gated line in `crates/havn/src/runtimes.rs`.
- **An area of the product**: its data and commands in `ui/contract/src/data/<area>.rs` (a field of `Snapshot`, a variant of `Command`), its screens in `ui/core/src/screens`, and a module with `exec` and `tick` in both `ui/demo/src` and `crates/havn-engine/src`, called from each crate's `World`. The two refuse in the same words, so a rule that needs only the snapshot goes into `ui/contract` beside its data (as in `ui/contract/src/data/databases/rules.rs`), and both call it. Where the engine touches containers, use the `World` helpers (`start_container`, `stop_container`, `restart_container`), which write the ops the engine carries out. Test the flows in `ui/demo/tests/<area>.rs`, and again in `crates/havn-engine/tests/` with the `Sim` backend. No route or client changes: every command already crosses the wire.
- **A tool for AI agents**: an entry of `ALL` in `crates/havn-api/src/mcp/tools/mod.rs` and its function in the module beside it. It sends a command of the contract or reads the snapshot, so that the engine's checks hold for it.
- **An advisor rule**: a function in `havn-advisor/src/rules.rs` added to `RULES` in its `lib.rs`. It may only cite what is in the `ProcessProfile`.
- **A managed service**: a `ServicePlugin` in `havn-services`, registered in `ServiceRegistry::with_builtin`.
- **Where code comes from**: the engine states what it needs of the repositories people push to in `Repositories` (`crates/havn-engine/src/builds/repositories.rs`) and of those elsewhere in `GitRemote` (`builds/git.rs`), and `crates/havn/src/git/` does both with the server's own `git`. `havn-api` speaks Git's HTTP protocol around it.
- **Storage**: what the server keeps is written by four concrete types in `crates/havn-engine/src`: `store.rs` (`state.json`), `audit_log.rs` (`audit.jsonl`), `container_history.rs` (each container's figures) and `process_history.rs` (`process-history.json`, each process's minutes and hours, which the advisor and the weekly load pattern go by). Another store replaces one of them there. A field added to the state needs `#[serde(default)]`, so that the state of an older Havn still loads.
