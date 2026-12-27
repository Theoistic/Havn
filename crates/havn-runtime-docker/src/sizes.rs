//! How much the volumes and the build cache hold. The engine reads through
//! every folder to find out, which takes minutes where there are many files.
//! So nobody waits for it, and it is only asked now and then.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bollard::Docker;
use bollard::errors::Error as DockerError;
use bollard::query_parameters::ExportImageOptions;
use futures_util::TryStreamExt as _;
use havn_types::ByteSize;
use hyper::Uri;
use serde::Deserialize;
use tokio::time::Instant;

/// How many times as long as it took the engine is left alone afterwards,
/// and for how long at most: what a volume holds decides whether there is
/// room for a backup of it.
const REST: u32 = 50;
const LONGEST_REST: Duration = Duration::from_secs(1800);

/// How long the engine may take.
const TIMEOUT: Duration = Duration::from_secs(1800);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Known {
    /// By name. One the engine did not measure is left out.
    pub volumes: HashMap<String, ByteSize>,
    pub build_cache: Option<ByteSize>,
}

#[derive(Clone, Default)]
pub(crate) struct Sizes(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    known: Known,
    under_way: bool,
    /// Not measured again before this.
    rests_until: Option<Instant>,
}

impl Sizes {
    /// What was measured last. If it is time, it is measured again, for
    /// whoever asks next.
    pub fn known(&self, docker: &Docker) -> Known {
        let mut state = self.state();
        let began = Instant::now();
        if !state.under_way && state.rests_until.is_none_or(|until| until <= began) {
            state.under_way = true;
            let (sizes, docker) = (self.clone(), docker.clone());
            tokio::spawn(async move {
                let measured = measure(docker).await;
                let mut state = sizes.state();
                match measured {
                    Ok(known) => state.known = known,
                    Err(error) => {
                        tracing::debug!(%error, "the engine did not say how large its volumes are")
                    }
                }
                state.under_way = false;
                let rest = (began.elapsed() * REST).min(LONGEST_REST);
                state.rests_until = Some(Instant::now() + rest);
            });
        }
        state.known.clone()
    }

    /// The volume `name` was deleted. Another may take its name, so it is
    /// measured again when somebody asks next.
    pub fn without_volume(&self, name: &str) {
        let mut state = self.state();
        state.known.volumes.remove(name);
        state.rests_until = None;
    }

    /// The build cache was emptied.
    pub fn without_build_cache(&self) {
        self.state().known.build_cache = None;
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn measure(docker: Docker) -> Result<Known, DockerError> {
    // The client cannot write this question down, and does not know the
    // answer of engines before Docker 29. An export is the one answer it
    // passes on as it comes, so this goes out as one.
    let docker = docker
        .with_timeout(TIMEOUT)
        .with_request_modifier(|mut request| {
            if let Some(uri) = instead_of_export(request.uri()) {
                *request.uri_mut() = uri;
            }
            request
        });
    let answer = docker.export_image("sizes", None::<ExportImageOptions>);
    let answer: Vec<u8> = answer
        .try_fold(Vec::new(), async |mut all, piece| {
            all.extend_from_slice(&piece);
            Ok(all)
        })
        .await?;
    read(&answer).map_err(|error| io::Error::other(error).into())
}

/// The address that asks for the sizes, at the engine and in the version of
/// its API that `export` names.
fn instead_of_export(export: &Uri) -> Option<Uri> {
    let (version, _) = export.path().split_once("/images/")?;
    let mut parts = export.clone().into_parts();
    let path = format!("{version}/system/df?type=volume&type=build-cache&verbose=true");
    parts.path_and_query = Some(path.parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// What the engine answers: since Docker 29 each list with its totals, and
/// the lists alone before.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Answer {
    volume_usage: Option<Listed<Volume>>,
    volumes: Option<Vec<Volume>>,
    build_cache_usage: Option<Listed<Cached>>,
    build_cache: Option<Vec<Cached>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Listed<T> {
    items: Option<Vec<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Volume {
    name: String,
    usage_data: Option<Used>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Used {
    /// -1 when it was not measured.
    size: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Cached {
    size: i64,
    /// Also part of an image, which has it on its account.
    #[serde(default)]
    shared: bool,
}

fn read(answer: &[u8]) -> serde_json::Result<Known> {
    let answer: Answer = serde_json::from_slice(answer)?;
    let volumes = (answer.volume_usage.and_then(|usage| usage.items)).or(answer.volumes);
    let sizes = volumes.into_iter().flatten().filter_map(|volume| {
        let size = u64::try_from(volume.usage_data?.size).ok()?;
        Some((volume.name, ByteSize(size)))
    });
    let cache = (answer.build_cache_usage.and_then(|usage| usage.items)).or(answer.build_cache);
    let own = cache.into_iter().flatten().filter(|one| !one.shared);
    let cached: u64 = own.filter_map(|one| u64::try_from(one.size).ok()).sum();
    Ok(Known {
        volumes: sizes.collect(),
        build_cache: (cached > 0).then_some(ByteSize(cached)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_old_and_new_are_understood() {
        let volumes = r#"[{"Name": "data", "Driver": "local", "UsageData": {"Size": 2048, "RefCount": 1}},
            {"Name": "nfs", "UsageData": {"Size": -1, "RefCount": 0}}, {"Name": "bare"}]"#;
        let cache = r#"[{"ID": "a", "Size": 100, "Shared": false}, {"ID": "b", "Size": 7, "Shared": true},
            {"ID": "c", "Size": 20}]"#;
        let known = Known {
            volumes: [("data".to_owned(), ByteSize(2_048))].into(),
            build_cache: Some(ByteSize(120)),
        };
        let before = format!(
            r#"{{"LayersSize": 0, "Images": null, "Volumes": {volumes}, "BuildCache": {cache}}}"#
        );
        assert_eq!(read(before.as_bytes()).unwrap(), known);
        let since = format!(
            r#"{{"VolumeUsage": {{"TotalCount": 3, "Items": {volumes}}}, "BuildCacheUsage": {{"TotalSize": 127, "Items": {cache}}}}}"#
        );
        assert_eq!(read(since.as_bytes()).unwrap(), known);
        for nothing in ["{}", r#"{"Volumes": null, "BuildCacheUsage": {}}"#] {
            assert_eq!(read(nothing.as_bytes()).unwrap(), Known::default());
        }
    }

    #[test]
    fn the_question_goes_where_the_export_would() {
        let asks = |export: &str| {
            instead_of_export(&export.parse().unwrap())
                .unwrap()
                .to_string()
        };
        let question = "/system/df?type=volume&type=build-cache&verbose=true";
        assert_eq!(
            asks("http://engine/v1.44/images/sizes/get"),
            format!("http://engine/v1.44{question}")
        );
        assert_eq!(
            asks("http://localhost:2375/images/sizes/get?"),
            format!("http://localhost:2375{question}")
        );
    }
}
