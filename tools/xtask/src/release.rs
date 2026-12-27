//! Releases that installations update themselves to. `release-key` makes the
//! key they are signed with, once; `release` signs what `package` built, and
//! `publish` what GitHub built from a version's tag. All of them run on the
//! owner's computer: the key goes nowhere else.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use havn_release::{LIST, Release, ReleaseKey, SIGNATURE, Scale, Source, feed_is_valid};

/// Where the public key and the feed's address are, which are built into the
/// program.
const SOURCE: &str = "packaging/release.toml";

/// The systems that `.github/workflows/release.yml` builds for. A release on
/// GitHub has a program for each.
const ON_GITHUB: [&str; 2] = ["linux-x86_64", "windows-x86_64"];

fn failed<E: std::fmt::Display>(what: &str, path: &Path) -> impl FnOnce(E) -> String {
    let what = format!("cannot {what} {}", path.display());
    move |error| format!("{what}: {error}")
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(failed("read", path))
}

/// What the program is built with. `None` before there is a key.
fn source(root: &Path) -> Result<Option<Source>, String> {
    let path = root.join(SOURCE);
    Source::parse(&read(&path)?).map_err(failed("use", &path))
}

/// Makes a release key: the private half goes to `file`, the public half and
/// the address of the feed into the repository at `root`.
pub fn make_key(root: &Path, file: &Path, feed: &str) -> Result<(), String> {
    let feed = feed.trim_end_matches('/');
    if !feed_is_valid(feed) {
        return Err(format!(
            "{feed} is not the address of a folder on a web server: give one such as https://example.com/havn"
        ));
    }
    if source(root)?.is_some() {
        return Err(format!(
            "{SOURCE} has a key already. Every Havn built with it only takes releases signed with that one: empty the file first if you mean to begin anew"
        ));
    }
    let folder = std::path::absolute(file)
        .ok()
        .and_then(|file| file.parent().map(Path::to_path_buf))
        .ok_or_else(|| format!("{} is not a file's name", file.display()))?;
    let real = |path: &Path| fs::canonicalize(path).map_err(failed("find", path));
    if real(&folder)?.starts_with(real(root)?) {
        return Err(format!(
            "{} is inside the repository, where it could be published by mistake: give a path outside it",
            file.display()
        ));
    }

    let key = ReleaseKey::generate();
    let mut options = File::options();
    // Never over a key that is there.
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(file)
        .and_then(|mut to| {
            to.write_all(key.render().as_bytes())?;
            to.sync_all()
        })
        .map_err(failed("write", file))?;
    let source = Source {
        key: key.public(),
        feed: feed.to_owned(),
    };
    let path = root.join(SOURCE);
    fs::write(&path, source.render()).map_err(failed("write", &path))
}

/// Signs the programs of `version` that are in `folder`, and leaves the list
/// and its signature beside them. Answers the files to publish.
pub fn sign(
    root: &Path,
    folder: &Path,
    version: &str,
    key: &Path,
    note: &str,
) -> Result<Vec<PathBuf>, String> {
    if note.trim().is_empty() || note.contains(['\n', '\r']) || note.chars().count() > 200 {
        return Err(
            "--note is a line of at most 200 characters on what this version brings".to_owned(),
        );
    }
    let source = source(root)?
        .ok_or_else(|| format!("{SOURCE} has no key: make one with cargo xtask release-key"))?;
    let signing = ReleaseKey::parse(&read(key)?).map_err(failed("use", key))?;
    if signing.public() != source.key {
        return Err(format!(
            "{} is not the key in {SOURCE}, so no installation would take what it signs",
            key.display()
        ));
    }

    let mut release = Release {
        version: version.to_owned(),
        note: note.trim().to_owned(),
        programs: Default::default(),
    };
    let mut publish = Vec::new();
    for (system, path) in programs(folder, version)? {
        let program = fs::read(&path).map_err(failed("read", &path))?;
        // A program built before the key was there would never update again.
        let public = source.key.to_string();
        if !contains(&program, public.as_bytes()) {
            return Err(format!(
                "{} was built without the key in {SOURCE}: build it again with cargo xtask package",
                path.display()
            ));
        }
        let mut scale = Scale::default();
        scale.add(&program);
        let file = havn_release::program_file(version, &system);
        release.programs.insert(system, scale.program(file));
        publish.push(path);
    }
    if release.programs.is_empty() {
        return Err(format!(
            "there is no program of {version} in {}: run cargo xtask package on each system, and put what it leaves there",
            folder.display()
        ));
    }
    let (list, signature) = release.sign(&signing).map_err(|error| error.to_string())?;
    for (name, contents) in [(LIST, list), (SIGNATURE, signature.into_bytes())] {
        let path = folder.join(name);
        fs::write(&path, contents).map_err(failed("write", &path))?;
        publish.push(path);
    }
    Ok(publish)
}

/// Signs the draft release of `version` on GitHub and publishes it. Its
/// programs go through `folder`, which is emptied first.
///
/// Until the last step the release stays a draft, which no installation sees,
/// so this can be run again after a failure.
pub fn publish(
    root: &Path,
    folder: &Path,
    version: &str,
    key: &Path,
    note: &str,
) -> Result<(), String> {
    let tag = format!("v{version}");
    let gh = || {
        let mut gh = Command::new("gh");
        gh.current_dir(root).arg("release");
        gh
    };
    let state = gh()
        .args(["view", &tag, "--json", "isDraft", "--jq", ".isDraft"])
        .output()
        .map_err(|error| format!("cannot run gh, GitHub's program: {error}"))?;
    if !state.status.success() {
        let why = String::from_utf8_lossy(&state.stderr);
        return Err(format!("cannot look at the release {tag}: {}", why.trim()));
    }
    if String::from_utf8_lossy(&state.stdout).trim() != "true" {
        return Err(format!("{tag} is published already"));
    }

    if folder.exists() {
        fs::remove_dir_all(folder).map_err(failed("empty", folder))?;
    }
    fs::create_dir_all(folder).map_err(failed("make", folder))?;
    let mut download = gh();
    download.args(["download", &tag, "--dir"]).arg(folder);
    for system in ON_GITHUB {
        download.args(["--pattern", &havn_release::program_file(version, system)]);
    }
    crate::run(&mut download, "gh release download")?;
    let missing = missing(folder, version);
    if !missing.is_empty() {
        return Err(format!(
            "the draft {tag} has no {}: wait until the workflow release has ended, or see why it failed",
            missing.join(" and no ")
        ));
    }

    sign(root, folder, version, key, note)?;
    crate::run(
        gh().args(["upload", &tag, "--clobber"])
            .args([LIST, SIGNATURE].map(|file| folder.join(file))),
        "gh release upload",
    )?;
    crate::run(
        gh().args([
            "edit",
            &tag,
            "--draft=false",
            "--latest",
            "--notes",
            note.trim(),
        ]),
        "gh release edit",
    )
}

/// The programs of `version` that GitHub builds and that are not in `folder`.
fn missing(folder: &Path, version: &str) -> Vec<String> {
    ON_GITHUB
        .map(|system| havn_release::program_file(version, system))
        .into_iter()
        .filter(|file| !folder.join(file).is_file())
        .collect()
}

/// The bare programs of `version` in `folder`, each with its system.
fn programs(folder: &Path, version: &str) -> Result<Vec<(String, PathBuf)>, String> {
    let entries = fs::read_dir(folder).map_err(failed("look into", folder))?;
    let mut found: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?;
            let system = name.strip_prefix("havn-")?.strip_prefix(version)?;
            let system = system.strip_prefix('-')?.trim_end_matches(".exe");
            // Not the archives, whose names begin in the same way.
            (havn_release::program_file(version, system) == name && !system.contains('.'))
                .then(|| (system.to_owned(), path.clone()))
        })
        .collect();
    found.sort();
    Ok(found)
}

fn contains(program: &[u8], text: &[u8]) -> bool {
    program.windows(text.len()).any(|window| window == text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository without a key, and a folder outside it.
    fn folders(test: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("havn-xtask-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (root, outside) = (dir.join("repository"), dir.join("outside"));
        fs::create_dir_all(root.join("packaging")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join(SOURCE), "").unwrap();
        (root, outside)
    }

    const FEED: &str = "https://example.com/havn/";

    #[test]
    fn a_key_is_made_once_and_outside_the_repository() {
        let (root, outside) = folders("key");
        let inside = root.join("packaging/release.key");
        let refused = make_key(&root, &inside, FEED).unwrap_err();
        assert!(refused.contains("inside the repository"), "{refused}");
        assert!(!inside.exists());
        assert!(make_key(&root, &outside.join("a.key"), "example.com").is_err());

        let file = outside.join("release.key");
        make_key(&root, &file, FEED).unwrap();
        let made = source(&root).unwrap().unwrap();
        assert_eq!(made.feed, "https://example.com/havn");
        let private = ReleaseKey::parse(&read(&file).unwrap()).unwrap();
        assert_eq!(private.public(), made.key);

        let again = make_key(&root, &outside.join("other.key"), FEED).unwrap_err();
        assert!(again.contains("has a key already"), "{again}");
        fs::write(root.join(SOURCE), "").unwrap();
        make_key(&root, &file, FEED).unwrap_err();
        assert_eq!(
            ReleaseKey::parse(&read(&file).unwrap()).unwrap().public(),
            made.key,
            "a key that is there is never written over"
        );
    }

    /// Else the installations on that system would be told of a version that
    /// they cannot install.
    #[test]
    fn a_system_that_github_did_not_build_for_is_named() {
        let (_, folder) = folders("missing");
        let windows = "havn-0.2.0-windows-x86_64.exe";
        assert_eq!(
            missing(&folder, "0.2.0"),
            ["havn-0.2.0-linux-x86_64", windows]
        );
        fs::write(folder.join("havn-0.2.0-linux-x86_64"), "").unwrap();
        assert_eq!(missing(&folder, "0.2.0"), [windows]);
        fs::write(folder.join(windows), "").unwrap();
        assert!(missing(&folder, "0.2.0").is_empty());
    }

    #[test]
    fn what_was_packaged_is_signed_for_each_system() {
        let (root, outside) = folders("sign");
        let key = outside.join("release.key");
        let sign = |note: &str| sign(&root, &outside, "0.2.0", &key, note);
        assert!(sign("A fix").unwrap_err().contains("has no key"));
        make_key(&root, &key, FEED).unwrap();
        let public = source(&root).unwrap().unwrap().key;

        let refused = sign("A fix").unwrap_err();
        assert!(refused.contains("no program of 0.2.0"), "{refused}");
        let linux = outside.join("havn-0.2.0-linux-x86_64");
        fs::write(&linux, "built before there was a key").unwrap();
        let refused = sign("A fix").unwrap_err();
        assert!(refused.contains("built without the key"), "{refused}");

        fs::write(&linux, format!("linux {public} program")).unwrap();
        fs::write(
            outside.join("havn-0.2.0-windows-x86_64.exe"),
            format!("windows {public} program"),
        )
        .unwrap();
        // Not of this release, and not programs.
        fs::write(outside.join("havn-0.2.0-linux-x86_64.tar.gz"), "").unwrap();
        fs::write(outside.join("havn-0.1.0-linux-x86_64"), "").unwrap();
        for note in ["", "two\nlines", &"long ".repeat(50)] {
            assert!(sign(note).is_err(), "{note:?}");
        }
        let publish = sign("A fix").unwrap();
        assert_eq!(publish.len(), 4, "{publish:?}");

        let list = fs::read(outside.join(LIST)).unwrap();
        let signature = read(&outside.join(SIGNATURE)).unwrap();
        let release = Release::open(&list, &signature, &public).unwrap();
        assert_eq!(release.version, "0.2.0");
        let systems: Vec<_> = release.programs.keys().collect();
        assert_eq!(systems, ["linux-x86_64", "windows-x86_64"]);
        assert_eq!(
            release.programs["linux-x86_64"].size,
            fs::metadata(&linux).unwrap().len()
        );

        make_key(&folders("sign-other").0, &outside.join("other.key"), FEED).unwrap();
        let foreign = super::sign(&root, &outside, "0.2.0", &outside.join("other.key"), "x");
        assert!(foreign.unwrap_err().contains("is not the key in"));
    }
}
