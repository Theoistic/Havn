//! Amazon Route 53's API: XML, signed with an access key, all records of a
//! name and type together.
//! <https://docs.aws.amazon.com/Route53/latest/APIReference/>

use async_trait::async_trait;
use havn_engine::remote::utc_stamp;
use havn_engine::tls::{DnsError, TxtRecord};
use havn_engine::{Clock as _, SystemClock};
use havn_remote::sign::{Request, Signer, encoded_query, hash};
use havn_ui_contract::data::config::access_key;
use reqwest::Method;
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};

use super::http::{Answer, Http, not_understood};
use super::{Provider, no_zone, possible_zones, reaches_nothing, with, without};

/// Route 53 is one service for the whole world, signed for in this region.
const REGION: &str = "us-east-1";
const SERVICE: &str = "route53";
const VERSION: &str = "/2013-04-01";
/// Seconds a new record may be remembered.
const TTL: u32 = 60;

#[derive(Debug)]
pub struct Route53 {
    http: Http,
    base: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Zones {
    hosted_zones: ZoneList,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct ZoneList {
    hosted_zone: Vec<Zone>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Zone {
    /// `/hostedzone/Z111111QQQQQQQ`
    id: String,
    name: String,
    #[serde(default)]
    config: ZoneConfig,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct ZoneConfig {
    /// Seen only inside a private network, so by no authority.
    private_zone: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Sets {
    resource_record_sets: SetList,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct SetList {
    resource_record_set: Vec<Set>,
}

#[derive(Deserialize)]
struct Set {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "TTL", default)]
    ttl: Option<u32>,
    #[serde(rename = "ResourceRecords", default)]
    records: Values,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Values {
    resource_record: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Value {
    value: String,
}

/// The answer to a change.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Changed {
    #[serde(rename = "ChangeInfo")]
    _info: IgnoredAny,
}

/// A "no": `ErrorResponse`, or `InvalidChangeBatch` with its messages.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Refused {
    error: Code,
    messages: Messages,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Code {
    code: String,
    message: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Messages {
    message: Vec<String>,
}

/// The TXT records of one name as they are now.
struct Current {
    values: Vec<String>,
    ttl: u32,
}

impl Route53 {
    pub fn new(http: Http, base: &str) -> Self {
        Self {
            http,
            base: base.to_owned(),
        }
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        token: &str,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: String,
    ) -> Result<T, DnsError> {
        let (id, secret) = access_key(token).ok_or_else(|| {
            DnsError::Rejected(
                "the credential is not an access key id and its secret with a colon between them, the id first"
                    .to_owned(),
            )
        })?;
        let path = format!("{VERSION}{path}");
        let query = encoded_query(query);
        let hash = hash(body.as_bytes());
        let at = utc_stamp(SystemClock.now());
        let host = self.base.split_once("://").map_or("", |(_, host)| host);
        let signed = Signer {
            access_key: id,
            secret_key: secret,
            region: REGION,
            service: SERVICE,
        }
        .authorization(&Request {
            method: method.as_str(),
            host,
            path: &path,
            query: &query,
            body: &hash,
            at: &at,
        });
        let request = self
            .http
            .client
            .request(method, format!("{}{path}?{query}", self.base))
            .header("x-amz-date", at)
            .header("x-amz-content-sha256", hash)
            .header("Authorization", signed)
            .body(body);
        let answer = self.http.ask(request).await?;
        if !answer.status.is_success() {
            return Err(refusal(&answer, token));
        }
        read(&answer.body).ok_or_else(not_understood)
    }

    /// The path of the public zone the record `name` is in.
    async fn zone(&self, token: &str, name: &str) -> Result<Option<String>, DnsError> {
        for wanted in possible_zones(name) {
            // They are listed in order, beginning with this name.
            let query = [("dnsname", wanted), ("maxitems", "10")];
            let zones: Zones = self
                .ask(
                    token,
                    Method::GET,
                    "/hostedzonesbyname",
                    &query,
                    String::new(),
                )
                .await?;
            let zones = zones.hosted_zones.hosted_zone.into_iter();
            let mut here =
                zones.filter(|zone| is_name(&zone.name, wanted) && !zone.config.private_zone);
            if let Some(zone) = here.next() {
                let id = zone.id.rsplit('/').next().unwrap_or_default();
                return Ok(Some(format!("/hostedzone/{id}")));
            }
        }
        Ok(None)
    }

    async fn current(&self, token: &str, zone: &str, name: &str) -> Result<Current, DnsError> {
        let query = [("maxitems", "1"), ("name", name), ("type", "TXT")];
        let sets: Sets = self
            .ask(
                token,
                Method::GET,
                &format!("{zone}/rrset"),
                &query,
                String::new(),
            )
            .await?;
        // When there is none, the next one in the zone is listed.
        let set = sets
            .resource_record_sets
            .resource_record_set
            .into_iter()
            .find(|set| is_name(&set.name, name) && set.kind == "TXT");
        Ok(match set {
            Some(set) => Current {
                ttl: set.ttl.unwrap_or(TTL),
                values: set
                    .records
                    .resource_record
                    .into_iter()
                    .map(|record| record.value)
                    .collect(),
            },
            None => Current {
                values: Vec::new(),
                ttl: TTL,
            },
        })
    }

    /// `UPSERT` replaces all values of `name`, `DELETE` wants them named as
    /// they are.
    async fn change(
        &self,
        token: &str,
        zone: &str,
        action: &str,
        name: &str,
        set: &Current,
    ) -> Result<(), DnsError> {
        let values: String = set
            .values
            .iter()
            .map(|value| {
                let value = quick_xml::escape::escape(value.as_str());
                format!("<ResourceRecord><Value>{value}</Value></ResourceRecord>")
            })
            .collect();
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ChangeResourceRecordSetsRequest xmlns=\"https://route53.amazonaws.com/doc/2013-04-01/\"><ChangeBatch><Changes><Change><Action>{action}</Action><ResourceRecordSet><Name>{name}.</Name><Type>TXT</Type><TTL>{}</TTL><ResourceRecords>{values}</ResourceRecords></ResourceRecordSet></Change></Changes></ChangeBatch></ChangeResourceRecordSetsRequest>",
            set.ttl
        );
        let path = format!("{zone}/rrset/");
        self.ask::<Changed>(token, Method::POST, &path, &[], body)
            .await
            .map(|_| ())
    }
}

/// Whether `listed`, a full name with a dot at its end, is `name`.
fn is_name(listed: &str, name: &str) -> bool {
    listed.strip_suffix('.').unwrap_or(listed) == name
}

fn read<T: DeserializeOwned>(body: &[u8]) -> Option<T> {
    quick_xml::de::from_reader(body).ok()
}

/// Why it said no, in Havn's own words where Havn knows the reason.
fn refusal(answer: &Answer, token: &str) -> DnsError {
    let refused: Refused = read(&answer.body).unwrap_or_default();
    let rejected = |why: &str| DnsError::Rejected(why.to_owned());
    match refused.error.code.as_str() {
        "InvalidClientTokenId" => rejected("it does not know the access key id"),
        "IncompleteSignature" | "MissingAuthenticationToken" => {
            rejected("it could not read what was signed with this access key")
        }
        "SignatureDoesNotMatch" => rejected(
            "it refused the signature: the secret does not belong to the access key id, or this server's clock is wrong",
        ),
        "AccessDenied" | "AccessDeniedException" => rejected(
            "the access key may not do this: it needs route53:ListHostedZonesByName, route53:ListResourceRecordSets and route53:ChangeResourceRecordSets",
        ),
        "PriorRequestNotComplete" | "Throttling" => {
            DnsError::Failed("it is still busy with earlier requests".to_owned())
        }
        _ => {
            let messages = refused.messages.message;
            let said = messages.first().unwrap_or(&refused.error.message);
            answer.refusal(Some(said), token)
        }
    }
}

#[async_trait]
impl Provider for Route53 {
    async fn check(&self, token: &str) -> Result<(), DnsError> {
        let query = [("maxitems", "1")];
        let zones: Zones = self
            .ask(
                token,
                Method::GET,
                "/hostedzonesbyname",
                &query,
                String::new(),
            )
            .await?;
        if zones.hosted_zones.hosted_zone.is_empty() {
            return Err(reaches_nothing(
                "the account has no hosted zone in Route 53",
            ));
        }
        Ok(())
    }

    async fn put(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError> {
        let zone = self.zone(token, &record.name).await?;
        let zone = zone.ok_or_else(|| no_zone(&record.name))?;
        let current = self.current(token, &zone, &record.name).await?;
        let Some(values) = with(&current.values, &record.value) else {
            return Ok(());
        };
        let set = Current { values, ..current };
        self.change(token, &zone, "UPSERT", &record.name, &set)
            .await
    }

    async fn take_away(&self, token: &str, record: &TxtRecord) -> Result<(), DnsError> {
        let zone = self.zone(token, &record.name).await?;
        let zone = zone.ok_or_else(|| no_zone(&record.name))?;
        let current = self.current(token, &zone, &record.name).await?;
        let Some(values) = without(&current.values, &record.value) else {
            return Ok(());
        };
        let (action, set) = if values.is_empty() {
            ("DELETE", current)
        } else {
            ("UPSERT", Current { values, ..current })
        };
        self.change(token, &zone, action, &record.name, &set).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::super::fake::{
        Asked, copes_with_a_provider_that_is_not_well, fake, keeps_the_credential_to_itself,
        record, says_that_there_is_no_zone,
    };
    use super::*;

    const ID: &str = "AKIAIOSFODNN7EXAMPLE";
    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const SETS: &str = "/2013-04-01/hostedzone/ZPUBLIC/rrset";

    fn token() -> String {
        format!("{ID}:{SECRET}")
    }

    fn client(base: &str) -> Route53 {
        Route53::new(Http::new().unwrap(), base)
    }

    fn no(status: u16, code: &str, message: &str) -> (u16, String) {
        (
            status,
            format!(
                r#"<?xml version="1.0"?><ErrorResponse xmlns="https://route53.amazonaws.com/doc/2013-04-01/"><Error><Type>Sender</Type><Code>{code}</Code><Message>{message}</Message></Error><RequestId>1</RequestId></ErrorResponse>"#
            ),
        )
    }

    fn set(name: &str, kind: &str, values: &[String]) -> String {
        let values: String = values
            .iter()
            .map(|value| format!("<ResourceRecord><Value>{value}</Value></ResourceRecord>"))
            .collect();
        format!(
            "<ResourceRecordSet><Name>{name}</Name><Type>{kind}</Type><TTL>300</TTL><ResourceRecords>{values}</ResourceRecords></ResourceRecordSet>"
        )
    }

    /// What signs as the credential does, over the request as it came in.
    fn expected_signature(asked: &Asked) -> String {
        Signer {
            access_key: ID,
            secret_key: SECRET,
            region: REGION,
            service: SERVICE,
        }
        .authorization(&Request {
            method: &asked.method,
            host: asked.header("host"),
            path: &asked.path,
            query: &asked.query,
            body: &hash(asked.body.as_bytes()),
            at: asked.header("x-amz-date"),
        })
    }

    /// Holds a public and a private zone example.com, with these values at
    /// the record's name.
    fn holds(records: &'static [&'static str]) -> impl Fn(&Asked) -> (u16, String) {
        let records = Mutex::new(
            records
                .iter()
                .map(|value| format!("\"{value}\""))
                .collect::<Vec<_>>(),
        );
        move |asked| {
            if asked.header("authorization") != expected_signature(asked) {
                return no(403, "SignatureDoesNotMatch", "The signature does not match");
            }
            let mut records = records.lock().unwrap();
            match (asked.method.as_str(), asked.path.trim_end_matches('/')) {
                ("GET", "/2013-04-01/hostedzonesbyname") => (
                    200,
                    r#"<?xml version="1.0"?><ListHostedZonesByNameResponse xmlns="https://route53.amazonaws.com/doc/2013-04-01/"><HostedZones><HostedZone><Id>/hostedzone/ZPRIVATE</Id><Name>example.com.</Name><Config><PrivateZone>true</PrivateZone></Config></HostedZone><HostedZone><Id>/hostedzone/ZPUBLIC</Id><Name>example.com.</Name><Config><PrivateZone>false</PrivateZone></Config></HostedZone></HostedZones><IsTruncated>false</IsTruncated><MaxItems>10</MaxItems></ListHostedZonesByNameResponse>"#
                        .to_owned(),
                ),
                ("GET", SETS) => {
                    let listed = if records.is_empty() {
                        set("another.example.com.", "A", &["192.0.2.1".to_owned()])
                    } else {
                        set("_acme-challenge.apps.example.com.", "TXT", &records)
                    };
                    (
                        200,
                        format!(
                            "<ListResourceRecordSetsResponse><ResourceRecordSets>{listed}</ResourceRecordSets><IsTruncated>false</IsTruncated></ListResourceRecordSetsResponse>"
                        ),
                    )
                }
                ("POST", SETS) => {
                    let named: Vec<String> = asked
                        .body
                        .split("<Value>")
                        .skip(1)
                        .map(|rest| rest.split("</Value>").next().unwrap().replace("&quot;", "\""))
                        .collect();
                    if asked.body.contains("<Action>DELETE</Action>") {
                        if named != *records || !asked.body.contains("<TTL>300</TTL>") {
                            return no(400, "InvalidChangeBatch", "not found");
                        }
                        records.clear();
                    } else {
                        *records = named;
                    }
                    (
                        200,
                        "<ChangeResourceRecordSetsResponse><ChangeInfo><Id>/change/C1</Id><Status>PENDING</Status></ChangeInfo></ChangeResourceRecordSetsResponse>"
                            .to_owned(),
                    )
                }
                _ => no(404, "NoSuchHostedZone", "No hosted zone found"),
            }
        }
    }

    #[tokio::test]
    async fn a_record_is_put_beside_others_and_only_it_is_taken_away() {
        for (others, last) in [(&["theirs"][..], "UPSERT"), (&[][..], "DELETE")] {
            let fake = fake(holds(others)).await;
            let client = client(&fake.base);
            let token = token();
            assert_eq!(client.check(&token).await, Ok(()));
            assert_eq!(client.put(&token, &record("ours")).await, Ok(()));
            assert!(fake.last().body.contains("<Action>UPSERT</Action>"));
            assert_eq!(client.put(&token, &record("ours")).await, Ok(()), "twice");
            assert_eq!(fake.last().method, "GET", "it is there already");
            assert_eq!(client.take_away(&token, &record("ours")).await, Ok(()));
            let body = fake.last().body;
            assert!(body.contains(&format!("<Action>{last}</Action>")), "{body}");
            assert_eq!(client.take_away(&token, &record("ours")).await, Ok(()));
            assert_eq!(fake.last().method, "GET", "it is gone already");
        }
    }

    #[tokio::test]
    async fn a_credential_that_is_wrong_or_reaches_nothing_is_rejected_in_plain_words() {
        let good = fake(holds(&[])).await;
        let rejected = |why: &str| Err(DnsError::Rejected(why.to_owned()));
        assert_eq!(
            client(&good.base).check(&format!("{ID}:another")).await,
            rejected(
                "it refused the signature: the secret does not belong to the access key id, or this server's clock is wrong"
            )
        );
        assert_eq!(
            client(&good.base).check("no colon").await,
            rejected(
                "the credential is not an access key id and its secret with a colon between them, the id first"
            )
        );
        let unknown = fake(|_| no(403, "InvalidClientTokenId", "The token is invalid")).await;
        assert_eq!(
            client(&unknown.base).check(&token()).await,
            rejected("it does not know the access key id")
        );
        let forbidden = fake(|_| no(403, "AccessDenied", "User is not authorized")).await;
        assert_eq!(
            client(&forbidden.base).put(&token(), &record("ours")).await,
            rejected(
                "the access key may not do this: it needs route53:ListHostedZonesByName, route53:ListResourceRecordSets and route53:ChangeResourceRecordSets"
            )
        );
        let empty = fake(|_| {
            (
                200,
                "<ListHostedZonesByNameResponse><HostedZones/></ListHostedZonesByNameResponse>"
                    .to_owned(),
            )
        })
        .await;
        assert_eq!(
            client(&empty.base).check(&token()).await,
            rejected(
                "it takes the credential, but that reaches no zone: the account has no hosted zone in Route 53"
            )
        );
        says_that_there_is_no_zone(client(&empty.base), &token()).await;
    }

    #[tokio::test]
    async fn a_secret_typed_before_its_id_is_never_sent() {
        let fake = fake(holds(&[])).await;
        let swapped = format!("{SECRET}:{ID}");
        let answer = client(&fake.base).check(&swapped).await;
        assert!(matches!(answer, Err(DnsError::Rejected(_))), "{answer:?}");
        assert!(fake.lines().is_empty());
    }

    #[test]
    fn a_change_that_was_refused_says_what_amazon_said() {
        let answer = Answer {
            status: reqwest::StatusCode::BAD_REQUEST,
            body: br#"<InvalidChangeBatch xmlns="https://route53.amazonaws.com/doc/2013-04-01/"><Messages><Message>Tried to delete resource record set, but it was not found</Message></Messages></InvalidChangeBatch>"#.to_vec(),
        };
        assert_eq!(
            refusal(&answer, &token()),
            DnsError::Failed(
                "it answered 400: Tried to delete resource record set, but it was not found"
                    .to_owned()
            )
        );
    }

    #[tokio::test]
    async fn it_copes_with_a_provider_that_is_not_well() {
        copes_with_a_provider_that_is_not_well(Route53::new, &token()).await;
        for code in ["IncompleteSignature", "SomethingNew"] {
            let says = move |said: &str| no(400, code, said).1;
            keeps_the_credential_to_itself(Route53::new, &token(), says).await;
        }
    }
}
