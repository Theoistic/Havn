//! Carrying the images Havn built to the servers that need them.
//!
//! No registry has such an image: the server that built it does, and those it
//! was carried to. It goes from one container engine into the other in pieces
//! and is kept nowhere on the way. A server gets it with the first container
//! that needs it, whatever that is started for, and has it from then on.
//!
//! A server can hold anything under the name of an image, so what it gives is
//! taken in only if it is the one that was built, going by its id.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt};
use havn_runtime_api::{ContainerRuntime, ImageRef, ImageUsage, RuntimeError};
use havn_types::ByteSize;
use havn_ui_contract::format;
use tokio::time::Instant;

use crate::builds::Built;
use crate::deploys;
use crate::engine::{Engine, lock};
use crate::ops::{self, Carrier};

/// Whose turn it is to bring an image to a server, by the two, and when it was
/// brought last.
pub(crate) type Turns = BTreeMap<(String, String), Arc<tokio::sync::Mutex<Option<Instant>>>>;

/// An op that may need an image Havn built.
pub(crate) struct Errand<'a> {
    pub engine: &'a Engine,
    /// The server it is for, and its runtime.
    pub server: &'a str,
    pub runtime: &'a dyn ContainerRuntime,
    pub app: String,
    pub release: u32,
}

#[async_trait]
impl Carrier for Errand<'_> {
    async fn bring(&self, image: &ImageRef) -> Result<(), String> {
        let asked = Instant::now();
        let turn = self.turn(image);
        let mut brought = turn.lock().await;
        if brought.is_some_and(|at| at >= asked) {
            // For another container of the release, while this one waited.
            return Ok(());
        }
        let app = &self.app;
        let what = "Havn built its image, which is in no registry";
        let Some(built) = self.known(image).await else {
            return Err(format!(
                "{what}, and does not know what it looks like, so it takes it from no other server. Deploy {app} again to build it anew"
            ));
        };
        let mut trouble = Vec::new();
        for source in self.sources(&built) {
            match self.carry(image, &built, &source).await {
                Ok(()) => {
                    *brought = Some(Instant::now());
                    return Ok(());
                }
                Err(None) => {}
                Err(Some(why)) => {
                    self.tell(&format!("{source} could not give it: {why}."));
                    trouble.push(format!("{source}: {why}"));
                }
            }
        }
        Err(if trouble.is_empty() {
            format!(
                "{what}, and no server that can be reached has it any more. Deploy {app} again to build it anew"
            )
        } else {
            format!(
                "{what}, and it could not be carried here from {}",
                trouble.join("; ")
            )
        })
    }
}

impl Errand<'_> {
    fn turn(&self, image: &ImageRef) -> Arc<tokio::sync::Mutex<Option<Instant>>> {
        let mut turns = lock(&self.engine.inner.carrying);
        // Those nobody holds or waits for are forgotten.
        turns.retain(|_, turn| Arc::strong_count(turn) > 1);
        let which = (self.server.to_owned(), image.to_string());
        Arc::clone(turns.entry(which).or_default())
    }

    /// What tells `image` from any other. One that was built before there was
    /// more than one server is known by what Havn's own server has.
    async fn known(&self, image: &ImageRef) -> Option<Built> {
        let own = {
            let world = self.engine.world();
            if let Some(built) = world.builds.built(image.as_str()) {
                return Some(built.clone());
            }
            world.setting.node.clone()
        };
        let runtime = self.engine.inner.servers.runtime(&own).ok()?;
        let images = runtime.disk_usage().await.ok()?.images;
        let is_it = |one: &ImageUsage| one.tags.iter().any(|tag| tag == image.as_str());
        let found = images.into_iter().find(is_it)?;
        let mut world = self.engine.world();
        world.builds.know(image.as_str(), &own, vec![found.id]);
        world.builds.built(image.as_str()).cloned()
    }

    /// The other servers that answer, those most likely to have the image
    /// first: the one that built it, then those that run the release.
    fn sources(&self, built: &Built) -> Vec<String> {
        let world = self.engine.world();
        let runs = |server: &str| {
            let mut there = world.data.cluster.on_node(server);
            there.any(|c| c.app == self.app && c.release == self.release)
        };
        let nodes = world.data.cluster.nodes.iter().map(|node| &node.name);
        let mut sources: Vec<String> = nodes
            .filter(|name| *name != self.server && world.answers(name))
            .cloned()
            .collect();
        sources.sort_by_key(|name| (*name != built.server, !runs(name)));
        sources
    }

    /// Carries `image` here from `source`, or says why it could not, which is
    /// nothing if that server does not have it.
    async fn carry(
        &self,
        image: &ImageRef,
        built: &Built,
        source: &str,
    ) -> Result<(), Option<String>> {
        let from = self.engine.inner.servers.runtime(source).map_err(Some)?;
        let archive = match from.export_image(image).await {
            Ok(archive) => archive,
            Err(RuntimeError::NotFound { .. }) => return Err(None),
            Err(error) => return Err(Some(ops::words(&error))),
        };
        self.tell(&format!(
            "Carrying the image from {source} to {}: Havn built it, so no registry has it.",
            self.server
        ));
        let began = Instant::now();
        let size = Arc::new(AtomicU64::new(0));
        let counted = archive.inspect_ok({
            let size = Arc::clone(&size);
            move |piece| {
                size.fetch_add(piece.len() as u64, Ordering::Relaxed);
            }
        });
        let taken_in = self
            .runtime
            .import_image(image, &built.ids, counted.boxed());
        let ids = taken_in.await.map_err(|error| Some(ops::words(&error)))?;
        let mut world = self.engine.world();
        world.builds.know(image.as_str(), &built.server, ids);
        drop(world);
        self.tell(&format!(
            "Carried {} to {} in {} s.",
            format::bytes(ByteSize(size.load(Ordering::Relaxed))),
            self.server,
            began.elapsed().as_secs()
        ));
        Ok(())
    }

    /// Writes `line` into the log of the deploy this is for, if it is for one.
    fn tell(&self, line: &str) {
        tracing::info!(app = %self.app, release = self.release, "{line}");
        let mut world = self.engine.world();
        let deploy = world.data.active_deploy(&self.app);
        let deploy = deploy.filter(|deploy| deploy.release == self.release);
        let step = deploy.and_then(|deploy| Some((deploy.id, deploy.current()?.kind)));
        if let Some((id, step)) = step {
            deploys::log(&mut world, id, step, line, false);
        }
        drop(world);
        self.engine.changed();
    }
}
