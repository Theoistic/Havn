//! Scanning an image, as the simulation plays it: what its scanner finds,
//! and what that does to the deploy.

use havn_ui_core::data::apps::Release;
use havn_ui_core::data::deploys::scan::{
    BEGINS, Finding, Found, Hole, Scan, Secret, Severity, scanned_before,
};
use havn_ui_core::data::deploys::{Deploy, StepKind};

use super::{Plan, deploy, log, plan_of, release_mut};
use crate::World;

/// How the scan of deploy `id` begins, for its log.
pub fn begins(world: &World, id: u32) -> String {
    match known(world, id) {
        Some((app, release)) => scanned_before(app, release.version),
        None => BEGINS.to_owned(),
    }
}

/// The scan of deploy `id` has had its time. It is kept with the release;
/// why it stops the deploy, if it does.
pub fn ends(world: &mut World, id: u32) -> Option<String> {
    let scan = scan(world, id)?;
    for (line, is_error) in scan.lines(&world.data.system) {
        log(world, id, StepKind::Scan, &line, is_error);
    }
    let stops = scan.stops(&world.data.system);
    if let Some(release) = release_mut(world, id) {
        release.scan = Some(scan);
    }
    stops
}

/// The scan of what deploy `id` runs: the one of before, if there is one.
fn scan(world: &World, id: u32) -> Option<Scan> {
    if let Some((_, release)) = known(world, id) {
        return release.scan.clone();
    }
    Some(Scan {
        image: exactly(world, deploy(world, id)?)?,
        at: world.now(),
        result: finds(plan_of(world, id)),
    })
}

/// The app and the release that exactly the image of deploy `id` was scanned
/// for a short while ago, unless this deploy is to go another way.
fn known(world: &World, id: u32) -> Option<(&str, &Release)> {
    let image = exactly(world, deploy(world, id)?)?;
    let as_before = plan_of(world, id) == Plan::Succeeds;
    as_before.then(|| world.data.fresh_scan(&image)).flatten()
}

/// What tells the image of `deploy` from any other. Tags stay where they are
/// in the simulation.
fn exactly(world: &World, deploy: &Deploy) -> Option<String> {
    let release = world.data.app(&deploy.app)?.release(deploy.release)?;
    let named = deploy.source.strip_prefix("image ");
    Some(named.unwrap_or(&release.image).to_owned())
}

fn finds(plan: Plan) -> Result<Found, String> {
    let mut findings = usual();
    match plan {
        Plan::SecretInImage => findings.push(Finding::Secret(Secret {
            kind: "AWS Access Key ID".to_owned(),
            file: "/app/.env.production".to_owned(),
            line: Some(4),
        })),
        Plan::CriticalHole => findings.push(hole(
            Severity::Critical,
            ("CVE-2023-38545", "curl 8.3.0", Some("8.4.0")),
            "heap overflow in the SOCKS5 handshake",
        )),
        Plan::ScanFails => {
            return Err("the scanner could not fetch its list of known holes, for which this server has to reach the internet.".to_owned());
        }
        _ => {}
    }
    Ok(Found::of(findings))
}

/// What is in most images: nothing that anyone could do something about.
pub fn usual() -> Vec<Finding> {
    vec![
        hole(
            Severity::Critical,
            ("CVE-2023-45853", "zlib1g 1:1.2.13", None),
            "integer overflow in MiniZip",
        ),
        hole(
            Severity::High,
            ("CVE-2024-6119", "openssl 3.0.13", Some("3.0.15")),
            "possible denial of service in X.509 name checks",
        ),
        hole(
            Severity::Medium,
            ("CVE-2024-28085", "util-linux 2.38.1", Some("2.38.1-5")),
            "escape sequences in wall are not removed",
        ),
        hole(
            Severity::Low,
            ("CVE-2011-3374", "apt 2.6.1", None),
            "apt-key does not check keys correctly",
        ),
    ]
}

fn hole(severity: Severity, what: (&str, &str, Option<&str>), title: &str) -> Finding {
    let (id, package, fixed) = what;
    let (package, version) = package.split_once(' ').unwrap_or((package, ""));
    Finding::Hole(Hole {
        severity,
        id: id.to_owned(),
        package: package.to_owned(),
        version: version.to_owned(),
        fixed: fixed.map(str::to_owned),
        title: title.to_owned(),
    })
}
