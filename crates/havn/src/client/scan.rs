//! What the scan of a release's image found, in the words of its deploy's
//! page and log.

use anyhow::Context as _;
use havn_ui_contract::clock::iso;
use havn_ui_contract::data::Snapshot;

use super::known;

/// Prints the scan of release `version` of `app`, or of its newest one.
pub(super) fn print(data: &Snapshot, app: &str, version: Option<u32>) -> anyhow::Result<()> {
    let found = known(data, app)?;
    let release = match version {
        Some(version) => found
            .release(version)
            .with_context(|| format!("{app} has no release v{version}."))?,
        None => (found.releases.first()).with_context(|| format!("{app} has no release yet."))?,
    };
    let version = release.version;
    let Some(scan) = &release.scan else {
        println!(
            "The image of v{version} was not scanned. An image is scanned when it is deployed, while a rule asks for that."
        );
        return Ok(());
    };
    println!("v{version}, {}: {}", iso(scan.at), scan.summary());
    if let Ok(found) = &scan.result {
        for finding in &found.worst {
            println!("{}", finding.line());
        }
        if let Some(left_out) = found.left_out() {
            println!("{left_out}");
        }
    }
    Ok(())
}
