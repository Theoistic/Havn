//! Trivy, the scanner: which image it is, how it is started, and how what it
//! says is read. The one place that knows it by name.

use havn_ui_contract::data::deploys::scan::{Finding, Found, Hole, Secret, Severity};
use serde::Deserialize;

/// Trivy 0.76.2, its signature checked when it was put here.
///
/// It is named by its digest, and must stay so: some releases of 0.69 were
/// malicious (March 2026, GHSA-69fq-xp46-6x23), and a tag, `latest` above
/// all, can be made to point at such an image at any time.
pub const IMAGE: &str = "ghcr.io/aquasecurity/trivy@sha256:8f6bb947dbc528902e11f2f5be52f7b519f6a39d5d148f41166f2040499768fb";

/// The report this module reads.
const SCHEMA: u32 = 2;
/// The class of its result for the packages of the system in the image.
const SYSTEM: &str = "os-pkgs";

/// The longest a text from the image or the report is kept.
const LONGEST_TEXT: usize = 300;

/// What it says nothing about to its makers.
pub const ENV: [(&str, &str); 2] = [
    ("TRIVY_DISABLE_TELEMETRY", "true"),
    ("TRIVY_SKIP_VERSION_CHECK", "true"),
];

/// Scans the image in the file `archive` and prints a report. Its list of
/// known holes is in the folder `cache`, and fetched there when it is missing
/// or old. Nothing else may stay there: what it learns of each layer would add
/// up for ever. It gives up after `minutes`.
pub fn command(archive: &str, cache: &str, minutes: i64) -> Vec<String> {
    let timeout = format!("{minutes}m");
    [
        "trivy",
        "image",
        "--quiet",
        "--cache-dir",
        cache,
        "--cache-backend",
        "memory",
        "--timeout",
        &timeout,
        "--scanners",
        "vuln,secret",
        "--format",
        "json",
        "--input",
        archive,
    ]
    .map(str::to_owned)
    .to_vec()
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Report {
    schema_version: u32,
    #[serde(default)]
    metadata: Metadata,
    /// Absent when there was nothing to look at.
    results: Option<Vec<Target>>,
}

#[derive(Default, Deserialize)]
struct Metadata {
    /// The system in the image. Absent when there is none, and also when it
    /// is one that the scanner does not know.
    #[serde(rename = "OS")]
    system: Option<System>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct System {
    family: String,
    #[serde(default)]
    name: String,
    /// Its makers fix nothing in it any more.
    #[serde(default, rename = "EOSL")]
    is_over: bool,
}

/// A file, or the packages of the system in the image.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Target {
    target: String,
    #[serde(default)]
    class: String,
    vulnerabilities: Option<Vec<Vulnerability>>,
    secrets: Option<Vec<Match>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Vulnerability {
    #[serde(rename = "VulnerabilityID")]
    id: String,
    pkg_name: String,
    #[serde(default)]
    installed_version: String,
    #[serde(default)]
    fixed_version: String,
    #[serde(default)]
    severity: String,
    #[serde(default)]
    title: String,
}

/// A secret. The report also has the line it is on, with the secret itself
/// blotted out. That is not read: nothing of a secret is kept, whoever did
/// the blotting.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Match {
    #[serde(rename = "RuleID")]
    rule: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    start_line: u32,
}

/// What a report found.
pub fn found(report: &[u8]) -> Result<Found, String> {
    let report: Report = serde_json::from_slice(report)
        .map_err(|_| "what the scanner answered could not be read.".to_owned())?;
    if report.schema_version != SCHEMA {
        return Err(format!(
            "the scanner answered in version {} of its report, and Havn reads version {SCHEMA}.",
            report.schema_version
        ));
    }
    let results = report.results.unwrap_or_default();
    let looked_at = results.iter().any(|target| target.class == SYSTEM);
    let gap = gap(report.metadata.system, looked_at);
    let mut findings = Vec::new();
    for target in results {
        let holes = target.vulnerabilities.unwrap_or_default();
        findings.extend(holes.into_iter().map(|hole| {
            Finding::Hole(Hole {
                severity: severity(&hole.severity),
                id: clean(&hole.id),
                package: clean(&hole.pkg_name),
                version: clean(&hole.installed_version),
                fixed: (!hole.fixed_version.is_empty()).then(|| clean(&hole.fixed_version)),
                title: clean(&hole.title),
            })
        }));
        let secrets = target.secrets.unwrap_or_default();
        findings.extend(secrets.into_iter().map(|secret| {
            Finding::Secret(Secret {
                kind: clean(if secret.title.is_empty() {
                    &secret.rule
                } else {
                    &secret.title
                }),
                file: clean(&target.target),
                line: (secret.start_line > 0).then_some(secret.start_line),
            })
        }));
    }
    Ok(Found {
        gap,
        ..Found::of(findings)
    })
}

/// What the scanner could not judge about the `system` in the image, whose
/// packages were `looked_at` or not. It says so itself only in a warning, and
/// otherwise answers as if there were no holes.
fn gap(system: Option<System>, looked_at: bool) -> Option<String> {
    let Some(System {
        family,
        name,
        is_over,
    }) = system
    else {
        return Some("The scanner found no system in the image that it knows. If there is one, holes in its packages are missing here.".to_owned());
    };
    let system = clean(format!("{family} {name}").trim());
    if is_over {
        Some(format!(
            "{system} gets no security updates any more, so holes in its packages may be missing here."
        ))
    } else if looked_at {
        None
    } else {
        Some(format!(
            "The scanner has no list of holes for {system}, so those in its packages are missing here."
        ))
    }
}

fn severity(name: &str) -> Severity {
    match name {
        "CRITICAL" => Severity::Critical,
        "HIGH" => Severity::High,
        "MEDIUM" => Severity::Medium,
        "LOW" => Severity::Low,
        _ => Severity::Unknown,
    }
}

/// Why it failed, from what it wrote as it did: a line such as
/// `2026-12-19T15:58:00Z FATAL Fatal error run error: …`. When it tried in
/// several places, the lines below it say what each of them said.
pub fn failure(wrote: &str) -> Option<String> {
    let said = match wrote.rsplit_once("FATAL") {
        Some((_, fatal)) => fatal.trim().trim_start_matches("Fatal error").trim(),
        None => last_line(wrote)?,
    };
    let list = ["DB error", "download vulnerability DB", "download Java DB"];
    if !list.iter().any(|part| said.contains(part)) {
        return Some(clean(said));
    }
    let why = clean(last_line(said)?.trim_start_matches("* "));
    Some(format!(
        "the scanner could not fetch its list of known holes, for which this server has to reach the internet: {why}"
    ))
}

fn last_line(text: &str) -> Option<&str> {
    text.trim().lines().next_back().map(str::trim)
}

/// `text` from the image or the report, fit to be shown: a file in an image
/// can have any name, and that must not write to a terminal.
fn clean(text: &str) -> String {
    let shown = |c: char| if c.is_control() { ' ' } else { c };
    let mut kept: String = text.trim().chars().take(LONGEST_TEXT).map(shown).collect();
    if text.trim().chars().nth(LONGEST_TEXT).is_some() {
        kept.push('…');
    }
    kept
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// What a report looks like, cut down to one of each.
    const REPORT: &str = r#"{
        "SchemaVersion": 2,
        "CreatedAt": "2026-12-19T15:58:00Z",
        "ArtifactName": "/tmp/image.tar",
        "ArtifactType": "container_image",
        "Metadata": {"OS": {"Family": "alpine", "Name": "3.20.1"}},
        "Results": [
            {
                "Target": "/tmp/image.tar (alpine 3.20.1)",
                "Class": "os-pkgs",
                "Type": "alpine",
                "Vulnerabilities": [
                    {
                        "VulnerabilityID": "CVE-2024-3094",
                        "PkgID": "xz-libs@5.6.0-r0",
                        "PkgName": "xz-libs",
                        "InstalledVersion": "5.6.0-r0",
                        "FixedVersion": "5.6.1-r2",
                        "Status": "fixed",
                        "Severity": "CRITICAL",
                        "Title": "xz: malicious code in distributed source"
                    },
                    {
                        "VulnerabilityID": "CVE-2025-1",
                        "PkgName": "busybox",
                        "InstalledVersion": "1.36.1-r28",
                        "Severity": "SOMETHING NEW"
                    }
                ]
            },
            {"Target": "Node.js", "Class": "lang-pkgs", "Type": "node-pkg"},
            {
                "Target": "/app/.env",
                "Class": "secret",
                "Secrets": [
                    {
                        "RuleID": "aws-access-key-id",
                        "Category": "AWS",
                        "Severity": "CRITICAL",
                        "Title": "AWS Access Key ID",
                        "StartLine": 3,
                        "EndLine": 3,
                        "Code": {"Lines": [{"Number": 3, "Content": "KEY=AKIAIOSFODNN7EXAMPLE"}]},
                        "Match": "KEY=AKIAIOSFODNN7EXAMPLE",
                        "Layer": {"DiffID": "sha256:ab"}
                    }
                ]
            }
        ]
    }"#;

    #[test]
    fn a_report_is_read_and_nothing_of_a_secret_is_kept() {
        let found = found(REPORT.as_bytes()).unwrap();
        let lines: Vec<String> = found.worst.iter().map(Finding::line).collect();
        assert_eq!(
            lines,
            [
                "Secret: AWS Access Key ID in /app/.env, line 3",
                "Critical: CVE-2024-3094 in xz-libs 5.6.0-r0, fixed in 5.6.1-r2: xz: malicious code in distributed source",
                "Not rated: CVE-2025-1 in busybox 1.36.1-r28, no fix yet",
            ]
        );
        assert_eq!(found.gap, None);
        assert!(!format!("{found:?}").contains("AKIA"));
    }

    #[test]
    fn a_report_of_nothing_is_not_the_same_as_no_report() {
        for nothing in [
            r#"{"SchemaVersion": 2}"#,
            r#"{"SchemaVersion": 2, "Results": null}"#,
        ] {
            assert_eq!(found(nothing.as_bytes()).unwrap().total(), 0);
        }
        let half = &REPORT.as_bytes()[..REPORT.len() / 2];
        for nonsense in [&b""[..], b"null", b"{}", b"Killed", half] {
            assert!(found(nonsense).is_err(), "{nonsense:?}");
        }
        let newer = found(br#"{"SchemaVersion": 3}"#).unwrap_err();
        assert!(newer.contains("version 3"), "{newer}");
    }

    #[test]
    fn what_the_scanner_cannot_judge_is_not_taken_for_an_image_without_holes() {
        let gap = |system: &str, results: &str| {
            let report = format!(
                r#"{{"SchemaVersion": 2, "Metadata": {{{system}}}, "Results": [{results}]}}"#
            );
            found(report.as_bytes()).unwrap().gap
        };
        let packages = r#"{"Target": "/tmp/image.tar", "Class": "os-pkgs"}"#;
        let debian = r#""OS": {"Family": "debian", "Name": "12.9"}"#;
        assert_eq!(gap(debian, packages), None);
        assert_eq!(
            gap(debian, "").unwrap(),
            "The scanner has no list of holes for debian 12.9, so those in its packages are missing here."
        );
        let old = r#""OS": {"Family": "debian", "Name": "8.11", "EOSL": true}"#;
        assert_eq!(
            gap(old, packages).unwrap(),
            "debian 8.11 gets no security updates any more, so holes in its packages may be missing here."
        );
        let unknown = gap("", "").unwrap();
        assert!(unknown.contains("no system in the image that it knows"));
    }

    #[test]
    fn a_file_name_cannot_write_to_a_terminal_and_nothing_is_endless() {
        assert_eq!(clean("/app/\u{1b}[2Jkey\n"), "/app/ [2Jkey");
        let long = clean(&"\u{f8}".repeat(10_000));
        assert_eq!(long.chars().count(), LONGEST_TEXT + 1);
    }

    #[test]
    fn a_failure_is_told_by_the_last_line_without_the_clutter() {
        let offline = "2026-12-19T15:58:00Z\tFATAL\tFatal error\trun error: init error: DB error: failed to download vulnerability DB: dial tcp: lookup mirror.gcr.io: no such host\n";
        let why = failure(offline).unwrap();
        assert!(
            why.starts_with("the scanner could not fetch its list of known holes")
                && why.contains("no such host")
                && !why.contains("FATAL"),
            "{why}"
        );
        assert_eq!(
            failure("one\ntwo\n\n"),
            Some("two".to_owned()),
            "another program's last words"
        );
        assert_eq!(failure("\n"), None);

        let several = "2026-12-19T15:58:00Z\tFATAL\tFatal error\trun error: init error: DB error: failed to download vulnerability DB: 2 errors occurred:\n\t* Get \"https://mirror.gcr.io/v2/\": dial tcp: i/o timeout\n\t* Get \"https://ghcr.io/v2/\": dial tcp: i/o timeout\n\n";
        let why = failure(several).unwrap();
        assert!(why.starts_with("the scanner could not fetch its list of known holes"));
        assert!(why.ends_with(": Get \"https://ghcr.io/v2/\": dial tcp: i/o timeout"));
    }
}
