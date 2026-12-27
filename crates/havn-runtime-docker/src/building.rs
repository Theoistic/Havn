//! Which of an engine's two builders makes an image, and what they say.
//!
//! BuildKit is what the Docker CLI builds with: Dockerfiles count on what it
//! knows (`RUN --mount`, heredocs). It also sees to it that the engine has
//! every layer of what it built. The older builder does not: on an engine
//! with containerd's image store it can leave an image that runs, but that
//! no other engine can be given. Only engines on Windows have no BuildKit.

use std::collections::HashMap;

use bollard::models::{BuildInfo, BuildInfoAux, SystemInfo};
use bollard::query_parameters::BuilderVersion;
use bollard_stubs::moby::buildkit::v1::StatusResponse;

pub(crate) fn builder(info: &SystemInfo) -> BuilderVersion {
    match info.os_type.as_deref() {
        Some("windows") => BuilderVersion::BuilderV1,
        _ => BuilderVersion::BuilderBuildKit,
    }
}

/// The most that is kept of the names of a build's steps. An engine that
/// says more than this is not building anything.
const MOST_KEPT: usize = 1024 * 1024;

/// The output of one build so far.
#[derive(Default)]
pub(crate) struct Output {
    /// The steps BuildKit has begun, by what it calls them.
    steps: HashMap<String, String>,
    kept: usize,
    /// The step the last line belongs to. Several can run at once.
    at: String,
}

impl Output {
    /// The lines that one message of the build's stream adds. Progress bars
    /// of image pulls are left out.
    pub fn lines(&mut self, info: &BuildInfo) -> Vec<String> {
        if let Some(BuildInfoAux::BuildKit(said)) = &info.aux {
            return self.of_steps(said);
        }
        let status = info.status.as_deref();
        let status = status.filter(|_| info.progress_detail.is_none());
        let said = info.stream.as_deref().into_iter().chain(status);
        said.flat_map(lines).collect()
    }

    fn of_steps(&mut self, said: &StatusResponse) -> Vec<String> {
        let mut told = Vec::new();
        for step in &said.vertexes {
            // Each is reported again as it goes on.
            if step.started.is_none() || self.steps.contains_key(&step.digest) {
                continue;
            }
            self.kept += step.digest.len() + step.name.len();
            if self.kept > MOST_KEPT {
                break;
            }
            told.extend(lines(&step.name));
            self.steps.insert(step.digest.clone(), step.name.clone());
            self.at.clone_from(&step.digest);
        }
        for log in &said.logs {
            if self.at != log.vertex
                && let Some(step) = self.steps.get(&log.vertex)
            {
                told.extend(lines(step));
                self.at.clone_from(&log.vertex);
            }
            told.extend(lines(&String::from_utf8_lossy(&log.msg)));
        }
        told
    }
}

fn lines(text: &str) -> impl Iterator<Item = String> {
    let lines = text.lines().map(str::trim_end);
    lines.filter(|line| !line.is_empty()).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use bollard_stubs::moby::buildkit::v1::{Vertex, VertexLog};

    use super::*;

    #[test]
    fn the_older_builder_says_its_lines_itself() {
        let mut output = Output::default();
        let info = BuildInfo {
            stream: Some("Step 1/2 : FROM busybox\n\n ---> 1a2b\n".to_owned()),
            ..BuildInfo::default()
        };
        assert_eq!(
            output.lines(&info),
            ["Step 1/2 : FROM busybox", " ---> 1a2b"]
        );
        let progress = BuildInfo {
            status: Some("Downloading".to_owned()),
            progress_detail: Some(Default::default()),
            ..BuildInfo::default()
        };
        assert!(output.lines(&progress).is_empty());
    }

    fn step(digest: &str, name: &str, begun: bool) -> Vertex {
        Vertex {
            digest: digest.to_owned(),
            name: name.to_owned(),
            started: begun.then(Default::default),
            ..Vertex::default()
        }
    }

    fn says(vertex: &str, msg: &str) -> VertexLog {
        VertexLog {
            vertex: vertex.to_owned(),
            msg: msg.as_bytes().to_vec(),
            ..VertexLog::default()
        }
    }

    #[test]
    fn a_line_of_buildkit_stands_below_the_step_it_belongs_to() {
        let mut output = Output::default();
        let mut lines = |vertexes, logs| {
            let said = StatusResponse {
                vertexes,
                logs,
                ..StatusResponse::default()
            };
            output.lines(&BuildInfo {
                aux: Some(BuildInfoAux::BuildKit(said)),
                ..BuildInfo::default()
            })
        };
        let (web, api) = ("[web 2/2] RUN npm ci", "[api 2/2] RUN go build");
        assert!(lines(vec![step("w", web, false)], vec![]).is_empty());
        let begin = vec![step("w", web, true), step("a", api, true)];
        assert_eq!(lines(begin, vec![]), [web, api]);
        assert_eq!(lines(vec![], vec![says("a", "main.go\n")]), ["main.go"]);
        let goes_on = vec![step("w", web, true)];
        let logs = vec![says("w", "added 12 packages\n\nfound 0\n")];
        assert_eq!(
            lines(goes_on, logs),
            [web, "added 12 packages", "found 0"],
            "a step is named again when another one spoke last"
        );
    }

    #[test]
    fn steps_without_end_are_not_kept() {
        let mut output = Output::default();
        let name = "x".repeat(1024);
        for number in 0..2048 {
            let vertexes = vec![step(&number.to_string(), &name, true)];
            output.of_steps(&StatusResponse {
                vertexes,
                ..StatusResponse::default()
            });
        }
        assert!(output.steps.len() < 1024);
    }
}
