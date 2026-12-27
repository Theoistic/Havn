//! The web UI as files for a browser: the program compiled to WebAssembly,
//! the script that `wasm-bindgen` writes to start it, and the page around
//! them. Any web server can serve them.
//!
//! `wasm-bindgen` is used as a library, so nothing has to be installed. It
//! has to be of the version that the UI is compiled with; cargo refuses to
//! have two, so `cargo update` keeps them together.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use havn_release::Scale;
use wasm_bindgen_cli_support::Bindgen;

const PACKAGE: &str = "havn-ui-dioxus";
const TARGET: &str = "wasm32-unknown-unknown";
/// What the script and the program are called: `havn-ui.js` and
/// `havn-ui_bg.wasm`.
const NAME: &str = "havn-ui";
/// Where the page finds its files, from the root of the address.
pub const ASSETS: &str = "/assets/";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Build {
    /// Small and fast, for a program or a website.
    Release,
    /// Soon built, for whoever works on it.
    Dev,
}

/// Leaves the web UI, and nothing else, in the folder `out`.
pub fn bundle(root: &Path, out: &Path, build: Build) -> Result<(), String> {
    let failed = |what: &Path| {
        let what = what.display().to_string();
        move |error| format!("cannot write {what}: {error}")
    };
    // Cargo's folder of the profile `dev` is called `debug`.
    let (profile, folder) = match build {
        Build::Release => ("wasm-release", "wasm-release"),
        Build::Dev => ("dev", "debug"),
    };
    let args = ["build", "-p", PACKAGE, "--target", TARGET, "--profile"];
    crate::run(
        crate::cargo().args(args).arg(profile),
        "cargo build of the web UI",
    )?;
    let program = root
        .join("target")
        .join(TARGET)
        .join(folder)
        .join(format!("{PACKAGE}.wasm"));

    // Its files are in a folder that is called after what is in it, so that no
    // browser takes an old file that it kept for a new one.
    let mark = mark(
        &fs::read(&program)
            .map_err(|error| format!("cannot read {}: {error}", program.display()))?,
    );
    let page = root.join("ui/dioxus/index.html");
    let page = fs::read_to_string(&page)
        .map_err(|error| format!("cannot read {}: {error}", page.display()))?
        .replace("{{files}}", &format!("{ASSETS}{mark}"));
    // The page is written last, so with it everything is there.
    let index = out.join("index.html");
    if build == Build::Dev && fs::read_to_string(&index).is_ok_and(|there| there == page) {
        return Ok(());
    }

    // Files of an earlier bundle would be embedded or published too.
    if out.exists() {
        fs::remove_dir_all(out).map_err(failed(out))?;
    }
    let files = out.join(ASSETS.trim_matches('/')).join(&mark);
    fs::create_dir_all(&files).map_err(failed(&files))?;
    Bindgen::new()
        .input_path(&program)
        .out_name(NAME)
        .typescript(false)
        // The script finds the program beside itself.
        .omit_default_module_path(false)
        .remove_name_section(build == Build::Release)
        .remove_producers_section(build == Build::Release)
        .web(true)
        .and_then(|bindgen| bindgen.generate(&files))
        .map_err(|error| format!("wasm-bindgen cannot use {}: {error:#}", program.display()))?;

    fs::write(&index, page).map_err(failed(&index))
}

/// A short name for what `program` holds.
fn mark(program: &[u8]) -> String {
    let mut scale = Scale::default();
    scale.add(program);
    scale.program(String::new()).sha256[..16].to_owned()
}

/// Serves the web UI on the simulated cluster to this computer, and builds
/// it again, if something changed, whenever its page is loaded.
pub fn serve(root: &Path, port: u16) -> Result<(), String> {
    let out = root.join("target/ui");
    bundle(root, &out, Build::Dev)?;
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|error| format!("cannot listen on port {port}: {error}"))?;
    println!("The web UI is at http://localhost:{port}. Reload the page after a change.");
    // One at a time builds, while the others go on answering: a browser also
    // opens connections that it says nothing on.
    let building = Mutex::new(());
    std::thread::scope(|threads| {
        for stream in listener.incoming().flatten() {
            let (out, building) = (&out, &building);
            threads.spawn(move || {
                let renew = || {
                    let _one = building.lock().unwrap_or_else(PoisonError::into_inner);
                    bundle(root, out, Build::Dev)
                };
                // A browser that goes away in the middle is no trouble.
                let _ = answer(stream, out, renew);
            });
        }
    });
    Ok(())
}

/// Answers one request from the folder `out`. Before it gives the page
/// itself it calls `renew`, and shows what went wrong there instead.
fn answer(
    mut stream: TcpStream,
    out: &Path,
    renew: impl FnOnce() -> Result<(), String>,
) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    // To the end of the head: a browser may take an earlier answer for a
    // broken connection.
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let path = request.split(' ').nth(1).unwrap_or("/");
    let (status, kind, body) = match file(out, path) {
        Some(file) => ("200 OK", kind(&file), fs::read(file)?),
        None if path.starts_with(ASSETS) => ("404 Not Found", "text/plain", Vec::new()),
        // Every other address is a page of the UI.
        None => match renew() {
            Ok(()) => ("200 OK", "text/html", fs::read(out.join("index.html"))?),
            Err(why) => ("500 Internal Server Error", "text/plain", why.into_bytes()),
        },
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\
         cache-control: no-store\r\nconnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

/// The file of the bundle that `path` asks for, and none outside of it.
fn file(out: &Path, path: &str) -> Option<PathBuf> {
    let path = path.split(['?', '#']).next()?;
    let inside = path.strip_prefix(ASSETS)?;
    let plain = !inside.contains(['\\', ':', '%'])
        && inside
            .split('/')
            .all(|part| !part.is_empty() && part != ".." && part != ".");
    let file = out.join(path.trim_start_matches('/'));
    (plain && file.is_file()).then_some(file)
}

fn kind(file: &Path) -> &'static str {
    match file.extension().and_then(|end| end.to_str()) {
        Some("js") => "text/javascript",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn only_files_of_the_bundle_are_served() {
        let dir = std::env::temp_dir().join(format!("havn-xtask-ui-{}", std::process::id()));
        let out = dir.join("out");
        fs::create_dir_all(out.join("assets/1a")).unwrap();
        fs::write(out.join("assets/1a/havn-ui.js"), "").unwrap();
        fs::write(out.join("index.html"), "").unwrap();
        fs::write(dir.join("secret"), "").unwrap();
        assert!(file(&out, "/assets/1a/havn-ui.js").is_some());
        assert!(file(&out, "/assets/1a/havn-ui.js?again").is_some());
        for path in [
            "/",
            "/apps/shop",
            "/index.html",
            "/assets/1a",
            "/assets/none.js",
            "/assets/../../secret",
            "/assets/..\\..\\secret",
            "/assets//1a/havn-ui.js",
        ] {
            assert_eq!(file(&out, path), None, "{path}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_changed_program_gets_another_folder() {
        assert_eq!(mark(b"one"), mark(b"one"));
        assert_ne!(mark(b"one"), mark(b"two"));
        assert_eq!(mark(b"one").len(), 16);
    }
}
