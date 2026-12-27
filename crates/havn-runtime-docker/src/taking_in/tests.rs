//! Archives as Docker writes them, with either store, and what somebody who
//! has got into a server could make of them.

#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::*;

const NAMED: &str = "registry.havn.internal/shop:4f3a2b1c0d9e";
const CONFIG: &str = r#"{"architecture":"amd64","config":{"Labels":{"a":"1","A":"2"}}}"#;
const LAYER: &[u8] = b"\x1f\x8b the files of the shop";

/// The files of an archive, in order.
type Entries = Vec<(String, Vec<u8>)>;

fn blob_name(bytes: &[u8]) -> String {
    format!("blobs/{}", digest(bytes).replacen(':', "/", 1))
}

fn blob_of(bytes: &[u8]) -> (String, Vec<u8>) {
    (blob_name(bytes), bytes.to_vec())
}

fn listed(name: &str, config: &str) -> (String, Vec<u8>) {
    let list = json!([{"Config": config, "RepoTags": [name], "Layers": [blob_name(LAYER)]}]);
    ("manifest.json".to_owned(), list.to_string().into_bytes())
}

fn manifest(config: &[u8]) -> Vec<u8> {
    let manifest = json!({
        "schemaVersion": 2,
        "config": {"digest": digest(config), "size": config.len()},
        "layers": [{"digest": digest(LAYER), "size": LAYER.len()}],
    });
    manifest.to_string().into_bytes()
}

fn index(name: &str, root: &[u8]) -> (String, Vec<u8>) {
    let index = json!({"schemaVersion": 2, "manifests": [{
        "digest": digest(root),
        "annotations": {NAME: name, "org.opencontainers.image.ref.name": "4f3a2b1c0d9e"},
    }]});
    ("index.json".to_owned(), index.to_string().into_bytes())
}

/// What Docker writes since version 25.
fn image(name: &str, config: &[u8]) -> Entries {
    let manifest = manifest(config);
    vec![
        blob_of(LAYER),
        blob_of(config),
        blob_of(&manifest),
        index(name, &manifest),
        listed(name, &blob_name(config)),
        (
            "oci-layout".to_owned(),
            br#"{"imageLayoutVersion":"1.0.0"}"#.to_vec(),
        ),
    ]
}

fn header(kind: tar::EntryType, name: &str, size: usize) -> tar::Header {
    let mut header = tar::Header::new_ustar();
    header.set_path(name).unwrap();
    header.set_entry_type(kind);
    header.set_size(size as u64);
    header.set_mode(0o644);
    header.set_cksum();
    header
}

fn tar_of(entries: &Entries) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for folder in ["blobs/", "blobs/sha256/"] {
        let header = header(tar::EntryType::Directory, folder, 0);
        tar.append(&header, &[][..]).unwrap();
    }
    for (name, bytes) in entries {
        let header = header(tar::EntryType::Regular, name, bytes.len());
        tar.append(&header, &bytes[..]).unwrap();
    }
    tar.into_inner().unwrap()
}

/// What becomes of `archive` when it comes in pieces of this size.
async fn pass(archive: &[u8], piece: usize, known: &[String]) -> Result<Vec<u8>, String> {
    let pieces: Vec<_> = archive.chunks(piece).map(|p| Ok(p.to_vec())).collect();
    let known: Vec<ImageId> = known.iter().map(ImageId::new).collect();
    let name = ImageRef::parse(NAMED).unwrap();
    let (passed, verdict) = checked(stream::iter(pieces).boxed(), &name, &known);
    let passed: Result<Vec<Vec<u8>>, _> = passed.try_collect().await;
    match verdict.given().unwrap() {
        Ok(_) => Ok(passed.unwrap().concat()),
        Err(why) => {
            assert_eq!(passed.unwrap_err().to_string(), why);
            Err(why)
        }
    }
}

async fn refused(entries: &Entries, known: &[String]) -> String {
    pass(&tar_of(entries), 700, known).await.unwrap_err()
}

#[tokio::test]
async fn the_image_that_is_known_passes_as_it_is() {
    let config = CONFIG.as_bytes();
    let archive = tar_of(&image(NAMED, config));
    // By its configuration, or by its manifest.
    for known in [digest(config), digest(&manifest(config))] {
        let known = [digest(b"an older one"), known];
        for piece in [1, 511, 513, 100_000] {
            let passed = pass(&archive, piece, &known).await.unwrap();
            assert!(passed == archive, "in pieces of {piece}");
        }
    }
}

#[tokio::test]
async fn every_id_of_it_is_learned() {
    let config = CONFIG.as_bytes();
    let name = ImageRef::parse(NAMED).unwrap();
    let archive = stream::iter([Ok(tar_of(&image(NAMED, config)))]).boxed();
    let known = [ImageId::new(digest(config))];
    let (passed, verdict) = checked(archive, &name, &known);
    assert_eq!(verdict.given(), None);
    passed.try_collect::<Vec<_>>().await.unwrap();
    let ids = [digest(config), digest(&manifest(config))].map(ImageId::new);
    assert_eq!(verdict.given(), Some(Ok(ids.to_vec())));
}

#[tokio::test]
async fn an_index_leads_to_the_image_of_this_system() {
    let config = CONFIG.as_bytes();
    let of_this = manifest(config);
    let all = json!({"schemaVersion": 2, "manifests": [
        {"digest": digest(b"for another system, and left out")},
        {"digest": digest(&of_this)},
    ]});
    let all = all.to_string().into_bytes();
    let mut entries = image(NAMED, config);
    entries.push(blob_of(&all));
    entries[3] = index(NAMED, &all);
    let archive = tar_of(&entries);
    assert!(pass(&archive, 700, &[digest(&all)]).await.is_ok());
    // It names more than the image that is known, so it is not known itself.
    let why = refused(&entries, &[digest(config)]).await;
    assert!(why.contains("not the image Havn knows"), "{why}");

    // An index that does not lead to what the list names.
    let other = br#"{"architecture":"arm64"}"#;
    entries.push(blob_of(other));
    entries[4] = listed(NAMED, &blob_name(other));
    let why = refused(&entries, &[digest(&all)]).await;
    assert!(why.contains("not the image Havn knows"), "{why}");
}

#[tokio::test]
async fn the_archives_of_older_versions_pass_too() {
    let config = CONFIG.as_bytes();
    let digits = |bytes: &[u8]| digest(bytes)["sha256:".len()..].to_owned();
    let (first, second) = (digits(b"first"), digits(b"second"));
    let mut tar = tar::Builder::new(Vec::new());
    let folder = header(tar::EntryType::Directory, &format!("{first}/"), 0);
    tar.append(&folder, &[][..]).unwrap();
    for (name, bytes) in [
        (format!("{first}/VERSION"), b"1.0".as_slice()),
        (format!("{first}/json"), b"{}"),
        (format!("{first}/layer.tar"), LAYER),
        (format!("{}.json", digits(config)), config),
    ] {
        let header = header(tar::EntryType::Regular, &name, bytes.len());
        tar.append(&header, bytes).unwrap();
    }
    let mut same = header(tar::EntryType::Symlink, &format!("{second}/layer.tar"), 0);
    same.set_link_name(format!("../{first}/layer.tar")).unwrap();
    same.set_cksum();
    tar.append(&same, &[][..]).unwrap();
    let (name, list) = listed(NAMED, &format!("{}.json", digits(config)));
    let last = header(tar::EntryType::Regular, &name, list.len());
    tar.append(&last, &list[..]).unwrap();
    let archive = tar.into_inner().unwrap();
    assert!(pass(&archive, 700, &[digest(config)]).await.is_ok());
    assert!(pass(&archive, 700, &[digest(b"another")]).await.is_err());
}

#[tokio::test]
async fn another_image_does_not_pass_for_it() {
    let known = [digest(CONFIG.as_bytes())];
    let evil = br#"{"architecture":"amd64","config":{"Cmd":["sh"]}}"#;
    let why = refused(&image(NAMED, evil), &known).await;
    assert_eq!(why, format!("it is not the image Havn knows as {NAMED}"));

    // What is right is there, and what counts for an engine with the other
    // store is not.
    let mut entries = image(NAMED, CONFIG.as_bytes());
    let of_evil = manifest(evil);
    entries.extend([blob_of(evil), blob_of(&of_evil)]);
    entries[3] = index(NAMED, &of_evil);
    refused(&entries, &known).await;

    // It is not what its name says.
    let mut entries = image(NAMED, CONFIG.as_bytes());
    let right = manifest(CONFIG.as_bytes());
    entries[2] = (blob_name(&right), of_evil);
    let why = refused(&entries, &known).await;
    assert!(why.contains("is something else"), "{why}");
}

#[tokio::test]
async fn it_brings_no_other_name_and_no_other_image() {
    let config = CONFIG.as_bytes();
    let known = [digest(config)];
    let right = image(NAMED, config);
    let with = |at: usize, bytes: String| {
        let mut entries = right.clone();
        entries[at].1 = bytes.into_bytes();
        entries
    };
    let config = blob_name(config);
    let root = digest(&manifest(CONFIG.as_bytes()));
    let one = json!({"Config": config, "RepoTags": [NAMED]});
    let postgres = json!({"Config": config, "RepoTags": ["postgres:17.2"]});
    let list = |all: &[&Value]| with(4, json!(all).to_string());
    let of_index = |names: Value| {
        let one = json!({"digest": root, "annotations": names});
        with(3, json!({"manifests": [one]}).to_string())
    };
    for (what, entries) in [
        ("another name", list(&[&postgres])),
        ("a second image", list(&[&one, &postgres])),
        ("none", list(&[])),
        (
            "a second name",
            with(
                4,
                json!([{"Config": config, "RepoTags": [NAMED, "postgres:17.2"]}]).to_string(),
            ),
        ),
        (
            "a second name, written otherwise",
            with(
                4,
                format!(
                    r#"[{{"Config":"{config}","RepoTags":["{NAMED}"],"repotags":["postgres:17.2"]}}]"#
                ),
            ),
        ),
        (
            "another name in the index",
            of_index(json!({NAME: "docker.io/library/postgres:17.2"})),
        ),
        (
            "only the short name in the index",
            of_index(json!({"org.opencontainers.image.ref.name": "postgres:17.2"})),
        ),
        (
            "a second one in the index",
            with(
                3,
                json!({"manifests": [
                    {"digest": root, "annotations": {NAME: NAMED}},
                    {"digest": root, "annotations": {NAME: "postgres:17.2"}},
                ]})
                .to_string(),
            ),
        ),
    ] {
        let passed = pass(&tar_of(&entries), 700, &known).await;
        assert!(passed.is_err(), "{what}");
    }
}

#[tokio::test]
async fn nothing_passes_that_an_engine_could_read_otherwise() {
    let config = CONFIG.as_bytes();
    let known = [digest(config)];
    let right = image(NAMED, config);

    let mut twice = right.clone();
    twice.push(listed("postgres:17.2", &blob_name(config)));
    assert!(refused(&twice, &known).await.contains("twice"));

    for name in ["etc/passwd", "./manifest.json", "blobs/sha256/x", "../up"] {
        let mut tar = tar_of(&right);
        tar.truncate(tar.len() - END.len());
        let mut odd = header(tar::EntryType::Regular, "x", 0);
        odd.as_mut_bytes()[..100].fill(0);
        odd.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        tar.extend_from_slice(odd.as_bytes());
        tar.extend_from_slice(&END);
        let why = pass(&tar, 700, &known).await.unwrap_err();
        assert!(why.contains("does not belong"), "{why}");
    }

    // More about a file than its header says.
    let mut tar = tar::Builder::new(Vec::new());
    let extras = b"30 path=blobs/sha256/elsewhere\n";
    let more = header(
        tar::EntryType::XHeader,
        "PaxHeaders.0/manifest.json",
        extras.len(),
    );
    tar.append(&more, &extras[..]).unwrap();
    let why = pass(&tar.into_inner().unwrap(), 9, &known).await;
    assert!(why.unwrap_err().contains("not what it seems"));

    // Links that lead anywhere else.
    let layer = format!("{}/layer.tar", "a".repeat(64));
    let mut link = header(tar::EntryType::Symlink, &layer, 0);
    link.set_link_name("/etc/passwd").unwrap();
    let mut tar = link.as_bytes().to_vec();
    tar.extend_from_slice(&END);
    assert!(pass(&tar, 700, &known).await.is_err());

    let why = pass(b"BZh91AY&SY is no tar", 700, &known).await;
    assert_eq!(why.unwrap_err(), "it was cut off");
}

#[tokio::test]
async fn what_breaks_off_or_never_ends_does_not_pass() {
    let config = CONFIG.as_bytes();
    let known = [digest(config)];
    let whole = tar_of(&image(NAMED, config));
    for end in [0, 700, whole.len() / 2, whole.len() - END.len()] {
        let why = pass(&whole[..end], 700, &known).await.unwrap_err();
        assert_eq!(why, "it was cut off", "after {end}");
    }
    let many: Entries = (0..3_000_u32)
        .map(|n| (blob_name(&n.to_le_bytes()), Vec::new()))
        .collect();
    assert!(refused(&many, &known).await.contains("more files"));
    let mut large = image(NAMED, config);
    large.push(blob_of(&[b'{'; 9 * 1024 * 1024]));
    assert!(refused(&large, &known).await.contains("says more"));
}
