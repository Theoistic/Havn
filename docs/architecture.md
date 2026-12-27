# Architecture

How Havn's code is arranged, and the rules that keep it that way. To build and test it, see [CONTRIBUTING.md](../CONTRIBUTING.md).

## Layout

```
crates/
  havn-types            shared vocabulary: ids, names, units
  havn-api-types        the HTTP envelope around the UI contract: paths, bodies, errors
  havn-runtime-api      the plug-in boundary: ContainerRuntime
  havn-runtime-docker   Docker Engine and Docker Desktop (the only user of bollard)
  havn-runtime-mock     in-memory runtime for tests and development
  havn-conformance      the test suite every backend must pass
  havn-advisor          scaling rules: pure functions from figures to advice
  havn-services         managed databases behind one ServicePlugin trait
  havn-engine           the server side of the UI contract: state, commands, ticks, the state file
  havn-agent            samples the cores and memory of the apps' containers, of every server; runs inside Havn and feeds the engine
  havn-api              HTTP API under /api/ui/v1, the MCP server for AI agents at /mcp, sign-in and sessions, `git push` under /git, the embedded UI
  havn-proxy            reverse proxy: routes by host to containers, TLS by SNI, the ACME client, per-app figures
  havn-storage          object store: buckets as files in the data directory, the S3 protocol over HTTP (s3s)
  havn-link             the connection to another server's agent: many streams over one, to its engine and its ports (yamux)
  havn-remote           carries backups to other servers and back: S3-compatible storage (reqwest) and SFTP (russh)
  havn-client           typed API client, native and WebAssembly
  havn-release          a signed release of Havn: the list of its programs, the key, the feed's address
  havn                  the binary: server, agent and CLI; the composition root
ui/
  contract              what the UI and its backend say to each other: Snapshot, Command, Event (serde)
  core                  the UI itself, without a framework: state, actions, screens, the page vocabulary
  demo                  a simulated cluster for the UI to run against, and the test harness
  http                  the UI's Backend over HTTP, for the browser
  web                   the look, as plain CSS
  dioxus                draws what `core` describes (the only user of Dioxus)
tools/
  arch-check            the dependency rules below, as a test
  xtask                 `cargo xtask check`, `ui` (the web UI while you work on it), `dist` (the single executable), `package` (what is installed), `release-key`, `release` and `publish` (signed releases), `site` (the website)
  docker_smoke.py       Havn against a real Docker
  recovery_smoke.py     kills a server on the mock runtime and checks that nothing it had taken on is lost
  site_pictures.py      takes the website's pictures of the web UI
  site_harbour.py       draws the chart on the website's home page
website/                the website: its documentation, templates and look
packaging/              the Linux installer, the setup of a new server, the systemd services of Havn and of an agent, and the release key and feed built into Havn
docs/                   this page, and how a release is made
```

## How it fits together

```
     web UI (havn-ui-core)            CLI
       |  Backend                      |
     havn-ui-http --- havn-client -----+        both speak havn-ui-contract
                          |  HTTP /api/ui/v1 (long poll for state, POST for commands)
                       havn-api  (sign-in, sessions, the embedded UI)
                          |
                     havn-engine  (one module per area: exec + tick; audit; state.json)
                          |  ops                        ^ load figures
                   havn-runtime-api               havn-agent sampler
                    /     |      \
               docker   mock   (podman)
```

Three ideas carry the design.

**One contract.** What the UI can be told and can ask is `havn-ui-contract`: a `Snapshot` in, `Command`s out, `Event`s back. The simulated cluster (`ui/demo`) and the server (`havn-engine`, over HTTP) both implement it, and the CLI sends the same commands, so the screens, the CLI and the audit log cannot disagree about what a command is or what it was refused for. The engine is organised exactly like the simulation, one module per area with `exec` (carry out its commands) and `tick` (one second passes), and the simulation is its specification: `crates/havn-engine/src/<area>.rs` does on the runtime what `ui/demo/src/<area>.rs` simulates. A rule that both go by, such as what is refused and in which words, or when an alert is raised, is written once, beside the data in `ui/contract/src/data`, and both call it.

The engine gets its scaling rules from `havn-advisor` and its database recipes from `havn-services`.

**Engines are plug-ins.** `havn-engine` depends on `havn-runtime-api` and nothing else on the runtime side. Each backend is its own crate that maps its engine's API to Havn's types. Callers read capability flags (`RuntimeCaps`); they never ask which engine is running. A backend is finished when it passes `havn-conformance`, which the mock runtime does on every `cargo test`. That mock is the proof that `havn-engine` has no hidden Docker assumptions, and so that Podman can arrive later as one new crate.

**The UI framework is replaceable.** See the next section.

## Keeping the UI framework replaceable

Dioxus is the current choice, and the code is arranged so that it stays a choice. The whole UI is three functions over one value (`havn_ui_core::Ui`):

- `dispatch(action)` takes what a person did and returns the commands to send;
- `apply(event)` takes what the backend said;
- `frame()` describes the window as plain data: a table with these rows, a button with this label that carries this action.

| Concern | Lives in | Depends on Dioxus |
|---|---|---|
| Every screen: what it shows, what each control does, validation, confirmations, what is switched off and why | `ui/core/src/screens` | no |
| The vocabulary screens are written in (card, table, form, chart, dialog, about twenty kinds) | `ui/core/src/kit.rs` | no |
| What the UI needs from a server: a snapshot in, commands out, events back | `ui/contract` (`Backend`), re-exported as `havn_ui_core::data` | no |
| A stand-in for that server, with behaviour and faults on request | `ui/demo` | no |
| The real server, over HTTP | `ui/http` | no |
| Colours, spacing, layout | `ui/web/havn.css` | no |
| Drawing each kind of block, the address bar, the timer | `ui/dioxus` | yes |

`ui/dioxus` draws and forwards. It decides nothing, so moving to another framework means rewriting the drawing of those twenty kinds of block, not the screens. If a function there grows an `if` about the product's data rather than about drawing, that logic belongs in `ui/core`, with a test.

The UI talks to the real server through `ui/http`, which implements `Backend` over `havn-client`. What the backend can do comes with the state (`Snapshot::capabilities`: whether it is a server rather than the simulation, whether a proxy runs, whether the state can be saved), and screens read it from there to switch off or word differently what a server does not do. The server embeds the built UI as a directory of static files, so it does not care what produced them.

## Dependency rules

`cargo test -p arch-check` reads the real dependency graph and fails when a rule is broken. The rules, in short:

- `havn-types`, `havn-api-types` and `havn-ui-contract` are data only and build for WebAssembly.
- `havn-engine` drives containers through `havn-runtime-api` only: no bollard, no mock, no axum, no Dioxus, no screens.
- `ui/http` reaches the server through `havn-client`, never through the engine or a UI framework.
- `havn-runtime-api` names no engine and no async runtime.
- `havn-agent`, `havn-services` and `havn-api` never reach bollard or the Docker backend.
- `havn-advisor` is pure: no runtime, no async.
- `havn-proxy` carries out the routing table (`havn_types::routing`) the engine gives it: it never reaches the engine, a runtime or a UI framework, and the engine never reaches it.
- `havn-storage` carries out the access list (`havn_types::storage`) the engine gives it, in the same way. The engine drives it through its `ObjectStore` trait, which the binary implements.
- `havn-release` touches no files and no network. The binary reads releases with it and `xtask` writes them; the engine only knows the `Updater` trait, which the binary implements.
- `havn-link` carries bytes over a connection it is given: it knows neither HTTP nor a container engine, and the engine and the Docker backend never reach it. The binary puts them together.
- `havn-remote` implements the engine's `Remote` trait, the one place where the engine reaches another server's files. The engine never reaches it, and names no HTTP or SSH library: the binary hands it over.
- `ui/core` and `ui/demo` never reach Dioxus, the HTTP client or the engine.
- bollard, dioxus, axum, clap, s3s, hickory-resolver, yamux, russh and lettre each have exactly one crate allowed to depend on them; reqwest has three, `havn-client`, `havn-remote` and the `havn` binary. The engine states what is to be sent through its `Notifier` trait, and the binary sends it.

Only the `havn` binary names concrete backends. Read `crates/havn/src/server.rs` to see the whole system assembled.

## Not started

[What Havn does not do](../website/docs/limits.md) lists what is missing for the people who use it. Inside, these are not started either: the Parquet/DataFusion store (figures are kept as files per container in `havn-data/metrics`), WebSocket streams, and OpenAPI generation. The guardrails for applying the advisor's advice automatically exist, and nothing calls them yet.
