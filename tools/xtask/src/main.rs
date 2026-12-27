//! `cargo xtask <task>`: chores that take more than one command.
//!
//! - `dist`: the single executable. Bundles the web UI ([`ui`]) into
//!   `ui/dist/public`, then builds `havn` in release mode with the
//!   `embed-ui` feature, which puts that directory inside the binary. The
//!   result, `target/release/havn` (`havn.exe` on Windows), needs no other
//!   file.
//! - `ui`: serves the web UI on the simulated cluster, for whoever works on
//!   it, and builds it again when its page is loaded.
//! - `package`: `dist`, and then the archive people install from, in
//!   `target/package`: the program, its example settings and, for Linux,
//!   the installer and the service it sets up. The bare program is left
//!   beside it, for a release.
//! - `release-key` and `release`: the key releases are signed with, and a
//!   signed release of what `package` left ([`release`]).
//! - `publish`: signs the draft release that the workflow `release.yml` made
//!   on GitHub, and publishes it. It needs GitHub's program `gh`, signed in.
//! - `site`: the website, into `target/site` ([`site`]). With
//!   `--without-demo` it leaves the web UI out, which takes a second.
//! - `check`: everything a change must pass: the format, both lints (this
//!   system's code and the web UI's) and every test. The automatic checks
//!   run this too.

mod release;
mod site;
mod ui;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "usage: cargo xtask check | dist | package | ui
       cargo xtask site [--without-demo]
       cargo xtask release-key <file> --feed <address>
       cargo xtask release --key <file> --note <line>
       cargo xtask publish --key <file> --note <line>";

/// Where `ui` serves the web UI.
const UI_PORT: u16 = 8642;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["check"] => check(),
        ["dist"] => dist().map(drop),
        ["package"] => package(),
        ["ui"] => ui::serve(&root(), UI_PORT),
        ["site"] => bundle_ui().and_then(|bundle| website(Some(&bundle))),
        ["site", "--without-demo"] => website(None),
        ["release-key", file, "--feed", feed] => release_key(Path::new(file), feed),
        ["release", "--key", key, "--note", note] => release(Path::new(key), note),
        ["publish", "--key", key, "--note", note] => publish(Path::new(key), note),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The repository: two levels above this crate.
fn root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .ancestors()
        .nth(2)
        .unwrap_or(manifest)
        .to_path_buf()
}

fn cargo() -> Command {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut command = Command::new(cargo);
    command.current_dir(root());
    command
}

/// Runs every check, also after one that failed, and names those that did.
fn check() -> Result<(), String> {
    const WARNINGS_FAIL: [&str; 3] = ["--", "-D", "warnings"];
    let web = ["havn-ui-dioxus", "havn-ui-core", "havn-ui-contract"];
    let steps = [
        ("the format", vec!["fmt", "--all", "--check"]),
        (
            "the lint",
            [
                &["clippy", "--workspace", "--all-targets"][..],
                &WARNINGS_FAIL,
            ]
            .concat(),
        ),
        (
            "the lint of the web UI",
            [
                &["clippy", "--target", "wasm32-unknown-unknown"][..],
                &web.map(|package| ["-p", package]).concat(),
                &WARNINGS_FAIL,
            ]
            .concat(),
        ),
        ("the tests", vec!["test", "--workspace", "--no-fail-fast"]),
    ];
    let failed: Vec<&str> = steps
        .into_iter()
        .filter_map(|(what, args)| {
            println!("== {what}");
            run(cargo().args(args), what)
                .inspect_err(|error| eprintln!("{error}"))
                .err()
                .map(|_| what)
        })
        .collect();
    if failed.is_empty() {
        println!("everything passed");
        Ok(())
    } else {
        Err(format!("these failed: {}", failed.join(", ")))
    }
}

/// Where `package` leaves what it made, and `release` finds it.
fn packages() -> PathBuf {
    root().join("target/package")
}

fn release_key(file: &Path, feed: &str) -> Result<(), String> {
    release::make_key(&root(), file, feed)?;
    println!(
        "The private key is in {}. Keep a copy: without it no installation takes another release.",
        file.display()
    );
    println!("The public key is in packaging/release.toml: commit it, and build the next version.");
    Ok(())
}

fn release(key: &Path, note: &str) -> Result<(), String> {
    let version = env!("CARGO_PKG_VERSION");
    let files = release::sign(&root(), &packages(), version, key, note)?;
    println!("Signed {version}. Publish these files in the feed's folder, in this order:");
    for file in files {
        println!("  {}", file.display());
    }
    Ok(())
}

fn publish(key: &Path, note: &str) -> Result<(), String> {
    let version = env!("CARGO_PKG_VERSION");
    // Apart from what was built here: only what GitHub built is published.
    release::publish(&root(), &packages().join("github"), version, key, note)?;
    println!("Published {version}. Installations find it within a day.");
    Ok(())
}

/// Builds the program and packs what is needed to install it.
fn package() -> Result<(), String> {
    let binary = dist()?;
    let root = root();
    let (version, system) = (env!("CARGO_PKG_VERSION"), havn_release::system());
    let name = format!("havn-{version}-{system}");
    let out = packages();
    // What goes into the archive, in a folder of its name.
    let staging = out.join("archive");
    let folder = staging.join(&name);
    let said = |what: &Path| {
        let what = what.display().to_string();
        move |error| format!("cannot write {what}: {error}")
    };
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(said(&staging))?;
    }
    std::fs::create_dir_all(&folder).map_err(said(&folder))?;
    let bare = out.join(havn_release::program_file(version, &system));
    std::fs::copy(&binary, &bare).map_err(said(&bare))?;
    let mut files = vec![binary, root.join("crates/havn/havn.example.toml")];
    if cfg!(target_os = "linux") {
        files.push(root.join("packaging/install.sh"));
        files.push(root.join("packaging/havn.service"));
        files.push(root.join("packaging/havn-agent.service"));
    }
    for file in files {
        // A copy keeps what may be run.
        let to = folder.join(file.file_name().unwrap_or_default());
        std::fs::copy(&file, &to).map_err(said(&to))?;
    }
    let archive = format!("{name}.tar.gz");
    run(
        Command::new("tar")
            .args(["-czf", &archive, "-C", "archive", &name])
            .current_dir(&out),
        "tar",
    )?;
    println!("packed {}", out.join(archive).display());
    println!("the program by itself: {}", bare.display());
    Ok(())
}

/// Makes the website, and leaves it in `target/site`.
fn website(demo: Option<&Path>) -> Result<(), String> {
    let out = root().join("target/site");
    site::write(&site::build(&root().join("website"), demo)?, &out)?;
    println!("made {}", out.join("index.html").display());
    Ok(())
}

/// Bundles the web UI, and says where the bundle is.
fn bundle_ui() -> Result<PathBuf, String> {
    let bundle = root().join("ui/dist/public");
    ui::bundle(&root(), &bundle, ui::Build::Release)?;
    Ok(bundle)
}

/// Builds the program with the UI inside, and says where it is.
fn dist() -> Result<PathBuf, String> {
    bundle_ui()?;
    run(
        cargo().args(["build", "-p", "havn", "--release", "--features", "embed-ui"]),
        "cargo build -p havn --release --features embed-ui",
    )?;
    let binary = root()
        .join("target/release")
        .join(format!("havn{}", std::env::consts::EXE_SUFFIX));
    println!("built {}", binary.display());
    Ok(binary)
}

fn run(command: &mut Command, what: &str) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|error| format!("cannot run {what}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what} failed ({status})"))
    }
}
