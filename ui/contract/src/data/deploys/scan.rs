//! What a scan of a release's image found before anything of it ran: keys
//! and tokens in its files, and known holes in its packages. And which of
//! that stops a deploy, by the rules that are on.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::{Deploy, DeployState, StepKind, StepProgress, rollback_to};
use crate::data::apps::Release;
use crate::data::system::{self, Rule};
use crate::data::{Refusal, Snapshot, Why};

/// How long a scan counts for the same image. What is in it does not change,
/// but the list of known holes does.
pub const FRESH_SECS: i64 = 24 * 60 * 60;

/// How many findings are kept with a release: the worst of them.
pub const KEPT: usize = 100;

/// What scanning asks of a server, said where a rule for it is switched on.
pub const COSTS: &str = "The first scan also fetches the scanner and its list of known holes, which takes a minute or more, and about 1.8 GB on the server's disk. The first image with Java in it fetches a second list, and then it is about 3.4 GB. Later scans take seconds.";

/// What a deploy's log says as the scanner begins with its image.
pub const BEGINS: &str = "Scanning every layer of the image for secrets and known holes.";

/// Said when the scanner is with another deploy.
pub const IN_LINE: &str = "Waiting for the scan of another deploy to end.";

/// Said after what stopped a deploy.
pub const WAY_OUT: &str =
    "A person can deploy this image anyway from the web UI, which is written to the audit log.";

/// What the audit log calls it when a person deploys an image that its scan
/// stopped. The entry's target starts with the app.
pub const PASSED: &str = "deploy_despite_scan";

/// What the audit log and the new deploy's log say of that: `by` passed what
/// stopped deploy `id`, for `reason`.
pub fn passed(by: &str, id: u32, reason: &str) -> String {
    format!("{by} chose to deploy the image that deploy {id} was stopped for: {reason}")
}

/// Worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
    /// Nobody has said yet how bad it is.
    Unknown,
}

impl Severity {
    pub const ALL: [Severity; 5] = [
        Self::Critical,
        Self::High,
        Self::Medium,
        Self::Low,
        Self::Unknown,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Critical => "Critical",
            Self::High => "High",
            Self::Medium => "Medium",
            Self::Low => "Low",
            Self::Unknown => "Not rated",
        }
    }
}

/// A key or token in a file of the image, of a kind that the scanner knows by
/// its form. The secret itself is never kept.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Secret {
    /// What it looks like: `AWS Access Key ID`.
    pub kind: String,
    pub file: String,
    pub line: Option<u32>,
}

impl Secret {
    /// Where it is: `/app/.env, line 3`.
    pub fn place(&self) -> String {
        match self.line {
            Some(line) => format!("{}, line {line}", self.file),
            None => self.file.clone(),
        }
    }
}

/// A known hole in a package of the image.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Hole {
    pub severity: Severity,
    /// The name it is known by: `CVE-2024-3094`.
    pub id: String,
    pub package: String,
    pub version: String,
    /// The version it is gone in, if there is one.
    pub fixed: Option<String>,
    pub title: String,
}

impl Hole {
    /// What it is in: `xz-utils 5.6.0, fixed in 5.6.1`.
    pub fn place(&self) -> String {
        let fixed = match &self.fixed {
            Some(fixed) => format!("fixed in {fixed}"),
            None => "no fix yet".to_owned(),
        };
        format!("{} {}, {fixed}", self.package, self.version)
    }

    /// Whether it stops a deploy while [`Rule::CriticalFindings`] is on. One
    /// that no version fixes does not: nobody could do anything about it.
    fn stops(&self) -> bool {
        self.severity == Severity::Critical && self.fixed.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Finding {
    Secret(Secret),
    Hole(Hole),
}

impl Finding {
    /// The place among all findings: the lowest is the worst.
    fn rank(&self) -> (Option<Severity>, bool) {
        match self {
            Self::Secret(_) => (None, false),
            Self::Hole(hole) => (Some(hole.severity), hole.fixed.is_none()),
        }
    }

    /// It in one line, for a log.
    pub fn line(&self) -> String {
        match self {
            Self::Secret(secret) => format!("Secret: {} in {}", secret.kind, secret.place()),
            Self::Hole(hole) => {
                let line = format!("{}: {} in {}", hole.severity.label(), hole.id, hole.place());
                if hole.title.is_empty() {
                    line
                } else {
                    format!("{line}: {}", hole.title)
                }
            }
        }
    }
}

/// What a scan found. The numbers count everything, the list has the worst.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub secrets: u32,
    /// How many known holes there are of each severity, in the order of
    /// [`Severity::ALL`].
    pub holes: [u32; Severity::ALL.len()],
    /// The critical ones among them that a newer version fixes.
    pub fixable: u32,
    /// The worst findings, worst first: [`KEPT`] at most, and none any more
    /// for an old release.
    pub worst: Vec<Finding>,
    /// What the scanner could not judge, in a sentence: holes that are not
    /// known are not the same as none.
    #[serde(default)]
    pub gap: Option<String>,
}

impl Found {
    pub fn of(mut findings: Vec<Finding>) -> Self {
        findings.sort_by(|a, b| (a.rank(), a).cmp(&(b.rank(), b)));
        findings.dedup();
        let mut found = Self::default();
        for finding in &findings {
            match finding {
                Finding::Secret(_) => found.secrets += 1,
                Finding::Hole(hole) => {
                    found.holes[hole.severity as usize] += 1;
                    found.fixable += u32::from(hole.stops());
                }
            }
        }
        findings.truncate(KEPT);
        found.worst = findings;
        found
    }

    /// How many known holes it has of `severity`.
    pub fn count(&self, severity: Severity) -> u32 {
        self.holes[severity as usize]
    }

    /// How many findings there are, listed or not.
    pub fn total(&self) -> u32 {
        self.secrets + self.holes.iter().sum::<u32>()
    }

    /// Whether the worst of them are still kept.
    pub fn is_listed(&self) -> bool {
        self.worst.len() == (self.total() as usize).min(KEPT)
    }

    /// Said beside the list: what it leaves out of all that was counted.
    pub fn left_out(&self) -> Option<String> {
        let (total, kept) = (self.total(), self.worst.len());
        if !self.is_listed() {
            Some("The list is no longer kept. Havn keeps it for each app's newest 20 deploys, and for the release that is live.".to_owned())
        } else if total as usize > kept {
            Some(format!(
                "These are the worst {kept} of {total}. The others are only counted."
            ))
        } else {
            None
        }
    }

    /// All of it in a line: `2 secrets. Known holes: 1 critical, 4 low.` And
    /// what is not known.
    pub fn summary(&self) -> String {
        let secrets = match self.secrets {
            0 => "No secrets of a known kind.".to_owned(),
            1 => "1 secret.".to_owned(),
            many => format!("{many} secrets."),
        };
        let holes: Vec<String> = Severity::ALL
            .into_iter()
            .filter(|severity| self.count(*severity) > 0)
            .map(|severity| {
                let label = severity.label().to_lowercase();
                format!("{} {label}", self.count(severity))
            })
            .collect();
        let holes = if holes.is_empty() {
            "No known holes.".to_owned()
        } else {
            format!("Known holes: {}.", holes.join(", "))
        };
        let mut said = vec![secrets, holes];
        said.extend(self.gap.clone());
        said.join(" ")
    }

    /// Why it stops a deploy by the rules that are on in `system`, if it
    /// does.
    pub fn stops(&self, system: &system::Data) -> Option<String> {
        let mut reasons = Vec::new();
        if self.secrets > 0 && system.rule_on(Rule::SecretScan) {
            reasons.push(self.secrets_said());
        }
        if self.fixable > 0 && system.rule_on(Rule::CriticalFindings) {
            reasons.push(self.fixable_said());
        }
        (!reasons.is_empty()).then(|| reasons.join(" "))
    }

    fn secrets_said(&self) -> String {
        let worst = self.worst.iter().find_map(|finding| match finding {
            Finding::Secret(secret) => Some(format!("{} in {}", secret.kind, secret.place())),
            Finding::Hole(_) => None,
        });
        let what = match (self.secrets, worst) {
            (1, Some(one)) => format!("There is a secret in the image: {one}."),
            (many, Some(one)) => format!("There are {many} secrets in the image, such as {one}."),
            (many, None) => format!("Secrets in the image: {many}."),
        };
        format!(
            "{what} Whoever has the image can read it, also when a later layer deletes the file: build the image without it, and replace the secret."
        )
    }

    fn fixable_said(&self) -> String {
        let worst = self.worst.iter().find_map(|finding| match finding {
            Finding::Hole(hole) if hole.stops() => Some(format!("{} in {}", hole.id, hole.place())),
            _ => None,
        });
        let what = match (self.fixable, worst) {
            (1, Some(one)) => format!("There is a critical hole in the image: {one}."),
            (many, Some(one)) => {
                format!(
                    "There are {many} critical holes in the image that have a fix, such as {one}."
                )
            }
            (many, None) => format!("Critical holes in the image that have a fix: {many}."),
        };
        format!("{what} Build the image with the newer version.")
    }

    /// The findings that are the reason in [`Found::stops`], as far as they
    /// are listed.
    pub fn blocking<'a>(
        &'a self,
        system: &'a system::Data,
    ) -> impl Iterator<Item = &'a Finding> + 'a {
        self.worst.iter().filter(|finding| match finding {
            Finding::Secret(_) => system.rule_on(Rule::SecretScan),
            Finding::Hole(hole) => hole.stops() && system.rule_on(Rule::CriticalFindings),
        })
    }
}

/// The scan of a release's image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scan {
    /// Exactly which image: the digest it was pulled by, or the id of what
    /// was built here. Empty when the container engine did not say.
    pub image: String,
    pub at: Timestamp,
    /// What was found, or why the image could not be scanned.
    pub result: Result<Found, String>,
}

impl Scan {
    /// Why it stops a deploy by the rules that are on in `system`, if it
    /// does. An image that could not be scanned is what a rule is there to
    /// stop.
    pub fn stops(&self, system: &system::Data) -> Option<String> {
        match &self.result {
            Ok(found) => found.stops(system),
            Err(why) => system
                .scans_images()
                .then(|| format!("The image was not scanned: {why}")),
        }
    }

    /// All of it in a line, for the step of its deploy.
    pub fn summary(&self) -> String {
        match &self.result {
            Ok(found) => found.summary(),
            Err(why) => format!("Not scanned: {why}"),
        }
    }

    /// What the log of its deploy says of it, before that carries on or says
    /// why it is stopped: each line, and whether it is one of what stops it.
    pub fn lines(&self, system: &system::Data) -> Vec<(String, bool)> {
        let mut lines = Vec::new();
        if let Ok(found) = &self.result {
            lines.push((found.summary(), false));
            lines.extend(found.blocking(system).map(|finding| (finding.line(), true)));
        }
        if self.stops(system).is_some() {
            lines.push((WAY_OUT.to_owned(), false));
        }
        lines
    }

    /// Whether it still counts at `now` for the image it was of: what was
    /// found is known, and was a short while ago.
    pub fn is_fresh(&self, now: Timestamp) -> bool {
        let known = self.result.as_ref().is_ok_and(Found::is_listed);
        known && (now.as_millis() - self.at.as_millis()) / 1_000 < FRESH_SECS
    }
}

/// What a deploy does about scanning its image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scanning {
    /// No rule asks for it, so there is no such step.
    Off,
    Needed,
    /// A rule asks for it, and this is why it is not done.
    Skipped(String),
}

impl Scanning {
    /// What a deploy from `source` that is asked for now does.
    pub fn of(system: &system::Data, source: &str) -> Self {
        if !system.scans_images() {
            Self::Off
        } else if let Some(version) = rollback_to(source) {
            Self::Skipped(format!(
                "Not scanned: v{version} ran before, and going back has to be quick"
            ))
        } else if super::is_settings_only(source) {
            Self::Skipped("Not scanned: the image is the one that is live".to_owned())
        } else {
            Self::Needed
        }
    }

    /// `by` lets the image of deploy `id` through, which its scan stopped.
    pub fn accepted(data: &Snapshot, id: u32, by: &str) -> Self {
        if !data.system.scans_images() {
            return Self::Off;
        }
        let failed = data.scan_of(id).is_some_and(|scan| scan.result.is_err());
        Self::Skipped(if failed {
            format!(
                "Never scanned: the scan for deploy {id} failed, and {by} chose to deploy the image all the same"
            )
        } else {
            format!("Not scanned again: {by} chose to deploy the image that stopped deploy {id}")
        })
    }

    /// What `deploy` was asked for with.
    pub fn as_asked(deploy: &Deploy) -> Self {
        match deploy.step(StepKind::Scan) {
            None => Self::Off,
            Some(step) if step.progress == StepProgress::Skipped => {
                Self::Skipped(step.detail.clone())
            }
            Some(_) => Self::Needed,
        }
    }
}

impl Snapshot {
    /// The scan of the image that deploy `id` runs.
    pub fn scan_of(&self, id: u32) -> Option<&Scan> {
        let deploy = self.deploys.iter().find(|deploy| deploy.id == id)?;
        let release = self.app(&deploy.app)?.release(deploy.release)?;
        release.scan.as_ref()
    }

    /// The scan that stopped `deploy`, if that is why it failed. A person can
    /// deploy its image anyway.
    pub fn stopped_by_scan(&self, deploy: &Deploy) -> Option<&Scan> {
        let step = deploy.step(StepKind::Scan)?;
        let failed = matches!(deploy.state, DeployState::Failed { .. });
        if !failed || step.progress != StepProgress::Failed {
            return None;
        }
        self.scan_of(deploy.id)
    }

    /// Refuses to deploy the image of `deploy` anyway unless its scan is what
    /// stopped it. Why it was stopped, otherwise.
    pub fn check_anyway(&self, deploy: &Deploy) -> Result<String, Refusal> {
        match (&deploy.state, self.stopped_by_scan(deploy)) {
            (DeployState::Failed { reason }, Some(_)) => Ok(reason.clone()),
            _ => Refusal::err(
                Why::Conflict,
                format!(
                    "Deploy {} was not stopped by the scan of its image, so there is nothing to deploy anyway.",
                    deploy.id
                ),
            ),
        }
    }

    /// The newest scan that counts at this moment for exactly `image`, and
    /// the release it was made for.
    pub fn fresh_scan(&self, image: &str) -> Option<(&str, &Release)> {
        let releases = self.apps.iter().flat_map(|app| {
            app.releases
                .iter()
                .map(|release| (app.name.as_str(), release))
        });
        releases
            .filter(|(_, release)| {
                let scan = release.scan.as_ref();
                scan.is_some_and(|scan| scan.image == image && scan.is_fresh(self.now))
            })
            .max_by_key(|(_, release)| release.scan.as_ref().map(|scan| scan.at))
    }
}

/// The line of a log that says why an image is not scanned again.
pub fn scanned_before(app: &str, version: u32) -> String {
    format!(
        "This exact image was scanned less than 24 hours ago, for v{version} of {app}. It is not scanned again."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(kind: &str, file: &str) -> Finding {
        Finding::Secret(Secret {
            kind: kind.into(),
            file: file.into(),
            line: Some(3),
        })
    }

    fn hole(severity: Severity, id: &str, fixed: Option<&str>) -> Finding {
        Finding::Hole(Hole {
            severity,
            id: id.into(),
            package: "openssl".into(),
            version: "3.1.4".into(),
            fixed: fixed.map(str::to_owned),
            title: String::new(),
        })
    }

    fn with(rules: &[Rule]) -> system::Data {
        system::Data {
            rules_on: rules.to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn everything_is_counted_and_the_worst_is_kept() {
        let mut findings: Vec<Finding> = (0..150)
            .map(|n| hole(Severity::Low, &format!("CVE-{n}"), None))
            .collect();
        findings.push(hole(Severity::Critical, "CVE-no-fix", None));
        findings.push(hole(Severity::Critical, "CVE-fix", Some("3.1.5")));
        findings.push(secret("AWS Access Key ID", "/app/.env"));
        // The same one twice, as when two layers hold the file.
        findings.push(secret("AWS Access Key ID", "/app/.env"));
        let found = Found::of(findings);
        assert_eq!((found.secrets, found.fixable), (1, 1));
        assert_eq!(found.holes, [2, 0, 0, 150, 0]);
        assert_eq!(found.total(), 153);
        assert_eq!(found.worst.len(), KEPT);
        assert_eq!(
            found.left_out().unwrap(),
            "These are the worst 100 of 153. The others are only counted."
        );
        let old = Found {
            worst: Vec::new(),
            ..found.clone()
        };
        assert!(old.left_out().unwrap().contains("no longer kept"));
        assert_eq!(Found::default().left_out(), None);
        let worst: Vec<String> = found.worst.iter().take(3).map(Finding::line).collect();
        assert_eq!(
            worst,
            [
                "Secret: AWS Access Key ID in /app/.env, line 3",
                "Critical: CVE-fix in openssl 3.1.4, fixed in 3.1.5",
                "Critical: CVE-no-fix in openssl 3.1.4, no fix yet",
            ]
        );
        assert_eq!(
            found.summary(),
            "1 secret. Known holes: 2 critical, 150 low."
        );
        assert_eq!(
            Found::default().summary(),
            "No secrets of a known kind. No known holes.",
            "said, not left out"
        );
        let unsure = Found {
            gap: Some("debian 8 is too old.".into()),
            ..Found::default()
        };
        assert_eq!(
            unsure.summary(),
            "No secrets of a known kind. No known holes. debian 8 is too old."
        );
    }

    #[test]
    fn only_a_rule_that_is_on_stops_a_deploy() {
        let both = Found::of(vec![
            secret("Private Key", "/root/.ssh/id_rsa"),
            hole(Severity::Critical, "CVE-1", Some("3.1.5")),
        ]);
        assert_eq!(both.stops(&with(&[])), None);
        let secrets = both.stops(&with(&[Rule::SecretScan])).unwrap();
        assert!(
            secrets.contains("Private Key in /root/.ssh/id_rsa, line 3")
                && !secrets.contains("CVE-1"),
            "{secrets}"
        );
        let holes = both.stops(&with(&[Rule::CriticalFindings])).unwrap();
        assert!(
            holes.contains("CVE-1 in openssl 3.1.4, fixed in 3.1.5")
                && !holes.contains("Private Key"),
            "{holes}"
        );
        let all = with(&[Rule::SecretScan, Rule::CriticalFindings]);
        assert_eq!(both.blocking(&all).count(), 2);
        assert_eq!(both.blocking(&with(&[Rule::SecretScan])).count(), 1);
    }

    #[test]
    fn what_nobody_can_fix_and_what_is_not_critical_stop_nothing() {
        let found = Found::of(vec![
            hole(Severity::Critical, "CVE-1", None),
            hole(Severity::High, "CVE-2", Some("3.1.5")),
        ]);
        let rules = with(&[Rule::SecretScan, Rule::CriticalFindings]);
        assert_eq!(found.stops(&rules), None);
        assert_eq!(found.blocking(&rules).count(), 0);
    }

    #[test]
    fn an_image_that_could_not_be_scanned_is_stopped_while_a_rule_asks() {
        let scan = Scan {
            image: String::new(),
            at: Timestamp::from_millis(0),
            result: Err("there is no internet.".into()),
        };
        for rule in [Rule::SecretScan, Rule::CriticalFindings] {
            let why = scan.stops(&with(&[rule])).unwrap();
            assert_eq!(why, "The image was not scanned: there is no internet.");
        }
        assert_eq!(scan.stops(&with(&[Rule::SecondAdmin])), None);
        assert!(!scan.is_fresh(scan.at), "it says nothing about the image");
    }

    #[test]
    fn what_ran_before_is_not_scanned_and_says_so() {
        let on = with(&[Rule::SecretScan]);
        assert_eq!(Scanning::of(&on, "git main"), Scanning::Needed);
        for source in ["rollback to v3", "config: LOG_LEVEL", super::super::RESTART] {
            let scanning = Scanning::of(&on, source);
            assert!(
                matches!(&scanning, Scanning::Skipped(why) if why.starts_with("Not scanned")),
                "{source}: {scanning:?}"
            );
            assert_eq!(Scanning::of(&with(&[]), source), Scanning::Off);
        }
    }
}
