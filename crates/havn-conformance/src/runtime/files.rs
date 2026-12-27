//! Files on their way out of a container and into another, neither of which
//! ever runs: what is copied of a volume is all that was on it.

use std::collections::BTreeMap;
use std::io::Read;

use futures_util::{StreamExt, TryStreamExt};
use havn_runtime_api::{ArchiveStream, ContainerRuntime, Mount, MountSource};
use havn_types::ContainerId;
use tar::{Archive, Builder, EntryType, Header};

use super::volume_name;
use crate::Fixture;

/// Where the volume is in the containers, and what names in the tar begin
/// with. No image has it.
const AT: &str = "/havn-files";
const ROOT: &str = "havn-files";

/// What a tar says of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct File {
    kind: EntryType,
    owner: (u64, u64),
    mode: u32,
    modified: u64,
    link: Option<String>,
    contents: Vec<u8>,
}

fn file(kind: EntryType, owner: (u64, u64), mode: u32, contents: &[u8]) -> File {
    File {
        kind,
        owner,
        mode,
        modified: 1_700_000_000,
        link: None,
        contents: contents.to_vec(),
    }
}

/// One of each that is easily lost: owners who are nobody here, modes, a
/// link, a link to nowhere, a name too long for a plain tar, an empty folder,
/// and a file of some megabytes.
fn files() -> BTreeMap<String, File> {
    let folder = |owner, mode| file(EntryType::Directory, owner, mode, &[]);
    let link = |to: &str| File {
        link: Some(to.to_owned()),
        ..file(EntryType::Symlink, (999, 998), 0o777, &[])
    };
    let large: Vec<u8> = (0..5_000_000_u32)
        .flat_map(|n| (n % 251).to_le_bytes())
        .collect();
    let large = &large[..5_000_000];
    let long = "a-name-that-goes-on-".repeat(8);
    let plain = |owner, mode, contents| file(EntryType::Regular, owner, mode, contents);
    let at = |path: &str| format!("{ROOT}/{path}");
    BTreeMap::from([
        (ROOT.to_owned(), folder((999, 998), 0o750)),
        (at("data"), folder((999, 998), 0o700)),
        (at("data/large"), plain((999, 998), 0o600, large)),
        (at("empty"), folder((0, 1234), 0o2775)),
        (at("latest"), link("data/large")),
        (at("nowhere"), link("/not/there")),
        (at("nothing"), plain((0, 0), 0o644, b"")),
        (at("run.sh"), plain((1234, 0), 0o4755, b"#!/bin/sh\n")),
        (at(&long), plain((0, 0), 0o444, b"found")),
    ])
}

fn packed(files: &BTreeMap<String, File>) -> Vec<u8> {
    let mut tar = Builder::new(Vec::new());
    for (path, file) in files {
        let mut header = Header::new_gnu();
        header.set_entry_type(file.kind);
        header.set_mode(file.mode);
        header.set_uid(file.owner.0);
        header.set_gid(file.owner.1);
        header.set_mtime(file.modified);
        header.set_size(file.contents.len() as u64);
        match &file.link {
            Some(link) => tar.append_link(&mut header, path, link),
            None => tar.append_data(&mut header, path, &file.contents[..]),
        }
        .expect("a tar in memory");
    }
    tar.into_inner().expect("a tar in memory")
}

fn unpacked(tar: &[u8]) -> BTreeMap<String, File> {
    let mut files = BTreeMap::new();
    for entry in Archive::new(tar).entries().expect("a tar") {
        let mut entry = entry.expect("a whole tar");
        let mut contents = Vec::new();
        entry.read_to_end(&mut contents).expect("a whole file");
        let path = entry.path().expect("a name").to_string_lossy().into_owned();
        let link = entry.link_name().expect("a link");
        let header = entry.header();
        let file = File {
            kind: header.entry_type(),
            owner: (header.uid().expect("uid"), header.gid().expect("gid")),
            // Some engines say what kind of file it is there as well.
            mode: header.mode().expect("mode") & 0o7777,
            modified: header.mtime().expect("mtime"),
            link: link.map(|link| link.to_string_lossy().into_owned()),
            contents,
        };
        files.insert(path.trim_end_matches('/').to_owned(), file);
    }
    files
}

/// In pieces that have nothing to do with where its files begin.
fn stream(tar: &[u8]) -> ArchiveStream {
    let pieces: Vec<_> = tar.chunks(70_001).map(|piece| Ok(piece.to_vec())).collect();
    futures_util::stream::iter(pieces).boxed()
}

/// A container with the volume that is made and never started.
async fn holder(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
    name: &str,
    read_only: bool,
) -> ContainerId {
    let mut spec = fixture.container(name);
    spec.mounts.push(Mount {
        source: MountSource::Volume(volume_name(fixture)),
        target: AT.to_owned(),
        read_only,
    });
    runtime.create(&spec).await.expect("create")
}

pub(super) async fn survive_the_way_out_and_in(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    let files = files();
    let writer = holder(runtime, fixture, "files-in", false).await;
    let tar = packed(&files);
    runtime
        .copy_in(&writer, "/", stream(&tar))
        .await
        .expect("copy in");

    let reader = holder(runtime, fixture, "files-out", true).await;
    let read = async || {
        let tar = runtime.copy_out(&reader, AT).await.expect("copy out");
        unpacked(&tar.try_concat().await.expect("all of the tar"))
    };
    let found = read().await;
    let names: Vec<&String> = found.keys().collect();
    assert_eq!(
        names,
        files.keys().collect::<Vec<_>>(),
        "every file comes out"
    );
    for (path, file) in &files {
        // Not whole, for one of them is large.
        let shown = |file: &File| (file.kind, file.owner, file.mode, file.link.clone());
        assert_eq!(shown(&found[path]), shown(file), "{path}");
        assert!(found[path].contents == file.contents, "what is in {path}");
        if file.kind == EntryType::Regular {
            assert_eq!(found[path].modified, file.modified, "when {path} changed");
        }
    }

    // Where it is mounted to be read, nothing can be written.
    let other = BTreeMap::from([(
        format!("{ROOT}/other"),
        file(EntryType::Regular, (0, 0), 0o644, b"no"),
    )]);
    let taken = runtime.copy_in(&reader, "/", stream(&packed(&other))).await;
    assert!(
        taken.is_err(),
        "a volume that is mounted read-only takes nothing"
    );
    assert_eq!(read().await.len(), files.len());

    // A path that is not there is no empty folder.
    let missing = match runtime.copy_out(&reader, "/havn-no-such-folder").await {
        Ok(tar) => tar.try_concat().await.is_err(),
        Err(_) => true,
    };
    assert!(missing, "a path that is not there is an error");

    for container in [&writer, &reader] {
        runtime.remove(container, false).await.expect("remove");
    }
    runtime
        .remove_volume(&volume_name(fixture))
        .await
        .expect("remove the volume");
}
