//! The dependency rules of the workspace. See docs/architecture.md, "Dependency rules".

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// A crate, and what it must never depend on, directly or through others.
const MUST_NOT_REACH: &[(&str, &[&str])] = &[
    // Shared vocabulary and the wire contract: data only, usable in the browser.
    ("havn-types", &["tokio", "havn-runtime-api"]),
    (
        "havn-api-types",
        &["tokio", "havn-runtime-api", "havn-engine"],
    ),
    // The UI's contract with its backend is plain data that the browser and
    // the server both use.
    (
        "havn-ui-contract",
        &["tokio", "dioxus", "axum", "reqwest", "havn-runtime-api"],
    ),
    // The plug-in boundary names no engine and no async runtime.
    ("havn-runtime-api", &["bollard", "tokio"]),
    // Engine-agnostic by design: nothing here may know Docker exists.
    ("havn-conformance", &["bollard", "havn-runtime-docker"]),
    ("havn-agent", &["bollard", "havn-runtime-docker", "axum"]),
    ("havn-services", &["bollard", "havn-runtime-docker"]),
    // The rules are pure functions over figures.
    ("havn-advisor", &["tokio", "havn-runtime-api"]),
    // The server side of the UI contract drives containers through the
    // plug-in boundary only, and knows neither HTTP nor the UI's screens.
    (
        "havn-engine",
        &[
            "bollard",
            "havn-runtime-docker",
            "havn-runtime-mock",
            "axum",
            "reqwest",
            "lettre",
            "dioxus",
            "havn-ui-core",
            "havn-proxy",
            "havn-storage",
            "havn-release",
            "s3s",
            "havn-link",
            "yamux",
            "havn-remote",
            "russh",
        ],
    ),
    // What carries backups to other servers implements the engine's trait,
    // and knows neither what serves Havn nor what runs containers.
    (
        "havn-remote",
        &[
            "havn-storage",
            "havn-proxy",
            "havn-runtime-docker",
            "havn-runtime-mock",
            "bollard",
            "axum",
            "dioxus",
            "clap",
        ],
    ),
    // What a signed release is: no files, no network, no Havn.
    ("havn-release", &["tokio", "reqwest", "havn-engine"]),
    // The reverse proxy carries out the routing table it is given: it
    // knows neither the engine that decides it nor containers nor screens.
    (
        "havn-proxy",
        &[
            "havn-engine",
            "havn-runtime-api",
            "havn-runtime-docker",
            "bollard",
            "axum",
            "dioxus",
            "havn-ui-contract",
        ],
    ),
    // The object store carries out the access list it is given: it knows
    // neither the engine that decides it nor containers nor screens.
    (
        "havn-storage",
        &[
            "havn-engine",
            "havn-runtime-api",
            "havn-proxy",
            "bollard",
            "axum",
            "dioxus",
            "havn-ui-contract",
        ],
    ),
    // The link to another server carries bytes over a connection it is
    // given, to places it is given: it knows neither HTTP nor containers.
    (
        "havn-link",
        &[
            "havn-engine",
            "havn-runtime-api",
            "havn-runtime-docker",
            "havn-proxy",
            "bollard",
            "hyper",
            "axum",
            "havn-ui-contract",
        ],
    ),
    // It talks over any connection, and knows none of those there are.
    ("havn-runtime-docker", &["havn-link", "havn-engine"]),
    // Interfaces translate; they hold no engine and no UI framework.
    (
        "havn-api",
        &[
            "bollard",
            "havn-runtime-docker",
            "havn-runtime-mock",
            "dioxus",
        ],
    ),
    ("havn-client", &["havn-engine", "axum", "dioxus"]),
    // The UI's way to a server: HTTP, without a UI framework or the server.
    ("havn-ui-http", &["dioxus", "axum", "havn-engine"]),
    // The UI's behaviour must survive a change of UI framework.
    (
        "havn-ui-core",
        &[
            "dioxus",
            "havn-client",
            "reqwest",
            "tokio",
            "havn-engine",
            "havn-ui-http",
        ],
    ),
    // The simulated cluster stands in for a server; it draws nothing and
    // talks to nothing, so the UI's tests run anywhere.
    (
        "havn-ui-demo",
        &[
            "dioxus",
            "havn-client",
            "reqwest",
            "tokio",
            "havn-engine",
            "havn-ui-http",
        ],
    ),
];

/// A third-party crate, and the only workspace crates that may depend on it
/// directly. Everything else reaches it through those crates' own types.
const ONLY_USED_BY: &[(&str, &[&str])] = &[
    ("bollard", &["havn-runtime-docker"]),
    ("dioxus", &["havn-ui-dioxus"]),
    ("axum", &["havn-api"]),
    // The binary asks image registries and DNS providers, for the engine; the
    // carrier of backups speaks S3 with it.
    ("reqwest", &["havn-client", "havn", "havn-remote"]),
    // And sends email for it.
    ("lettre", &["havn"]),
    ("clap", &["havn"]),
    ("s3s", &["havn-storage"]),
    // The binary reads releases, `cargo xtask release` writes them.
    ("havn-release", &["havn", "xtask"]),
    // The engine and the proxy know no DNS: the binary asks name servers.
    ("hickory-resolver", &["havn"]),
    ("yamux", &["havn-link"]),
    ("russh", &["havn-remote"]),
    ("russh-sftp", &["havn-remote"]),
];

/// The workspace's dependency graph, by package name. Dev-dependencies are
/// left out: tests may use the mock runtime or a real engine freely.
struct Graph {
    members: BTreeSet<String>,
    dependencies: BTreeMap<String, BTreeSet<String>>,
}

impl Graph {
    fn load() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let output = Command::new(cargo)
            .args(["metadata", "--format-version", "1"])
            .current_dir(root)
            .output()
            .expect("run `cargo metadata`");
        assert!(
            output.status.success(),
            "`cargo metadata` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let metadata: Value = serde_json::from_slice(&output.stdout).expect("parse metadata");

        let text = |value: &Value| value.as_str().expect("a string").to_owned();
        let list = |value: &Value| value.as_array().expect("an array").clone();

        let name_of: BTreeMap<String, String> = list(&metadata["packages"])
            .iter()
            .map(|package| (text(&package["id"]), text(&package["name"])))
            .collect();
        let members = list(&metadata["workspace_members"])
            .iter()
            .map(|id| name_of[&text(id)].clone())
            .collect();

        let mut dependencies: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for node in list(&metadata["resolve"]["nodes"]) {
            let from = name_of[&text(&node["id"])].clone();
            for dependency in list(&node["deps"]) {
                let used_outside_tests = list(&dependency["dep_kinds"])
                    .iter()
                    .any(|kind| kind["kind"].as_str() != Some("dev"));
                if used_outside_tests {
                    let to = name_of[&text(&dependency["pkg"])].clone();
                    dependencies.entry(from.clone()).or_default().insert(to);
                }
            }
        }
        Self {
            members,
            dependencies,
        }
    }

    fn direct(&self, package: &str) -> impl Iterator<Item = &String> {
        self.dependencies.get(package).into_iter().flatten()
    }

    /// The shortest dependency chain from `from` to `to`, if there is one.
    fn path(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let mut came_from: BTreeMap<&str, &str> = BTreeMap::new();
        let mut queue = VecDeque::from([from]);
        while let Some(current) = queue.pop_front() {
            if current == to {
                let mut path = vec![current.to_owned()];
                let mut step = current;
                while let Some(previous) = came_from.get(step) {
                    path.push((*previous).to_owned());
                    step = previous;
                }
                path.reverse();
                return Some(path);
            }
            for next in self.direct(current) {
                if next != from && !came_from.contains_key(next.as_str()) {
                    came_from.insert(next, current);
                    queue.push_back(next);
                }
            }
        }
        None
    }
}

/// Guards the guard: if the graph were empty or misread, the rule tests
/// below would pass without checking anything.
#[test]
fn the_graph_sees_real_dependencies() {
    let graph = Graph::load();
    assert_eq!(
        graph.path("havn", "bollard"),
        Some(vec![
            "havn".to_owned(),
            "havn-runtime-docker".to_owned(),
            "bollard".to_owned()
        ]),
        "the binary reaches bollard through the Docker backend, and only so"
    );
    assert!(graph.path("havn-ui-dioxus", "dioxus").is_some());
    assert_eq!(graph.path("havn-types", "bollard"), None);
}

#[test]
fn crates_stay_inside_their_layer() {
    let graph = Graph::load();
    let mut violations = Vec::new();

    for (package, forbidden) in MUST_NOT_REACH {
        assert!(
            graph.members.contains(*package),
            "`{package}` is in the rules but not in the workspace; update the rules"
        );
        for target in *forbidden {
            assert!(
                !target.starts_with("havn-") || graph.members.contains(*target),
                "`{package}` must not reach `{target}`, which is not in the workspace; update the rules"
            );
            if let Some(path) = graph.path(package, target) {
                violations.push(format!(
                    "`{package}` must not depend on `{target}`, but does: {}",
                    path.join(" -> ")
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "dependency rules broken:\n  {}",
        violations.join("\n  ")
    );
}

#[test]
fn restricted_crates_have_one_owner() {
    let graph = Graph::load();
    let mut violations = Vec::new();

    for (restricted, owners) in ONLY_USED_BY {
        for member in &graph.members {
            let uses_it = graph.direct(member).any(|dep| dep == restricted);
            if uses_it && !owners.contains(&member.as_str()) {
                violations.push(format!(
                    "`{member}` depends on `{restricted}` directly; only {owners:?} may"
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "dependency rules broken:\n  {}",
        violations.join("\n  ")
    );
}
