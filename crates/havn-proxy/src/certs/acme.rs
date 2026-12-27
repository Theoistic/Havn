//! Certificates from an ACME authority such as Let's Encrypt. A name is
//! proven with HTTP-01: the authority asks for
//! `/.well-known/acme-challenge/<token>` on it over plain HTTP, and the
//! proxy answers from [`Http01Challenges`] on every host. A wildcard is
//! proven with DNS-01: a TXT record, which whoever asks shows.
//!
//! [`AcmeClient`] runs one exchange at a time when asked: it registers an
//! account, or gets one certificate for one name. When to ask, how often
//! to try again and where the account and the certificates are kept is
//! the engine's to decide. The client is `instant-acme`, on the same
//! rustls and aws-lc-rs as the rest of the proxy.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use havn_types::tls::{IssueError, Issued};
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, ChallengeType, Identifier, KeyAuthorization,
    NewAccount, NewOrder, Order, OrderStatus, RetryPolicy,
};

/// Where ACME's HTTP-01 challenge answers are asked for.
pub const CHALLENGE_PATH: &str = "/.well-known/acme-challenge/";
/// Let's Encrypt, for certificates browsers trust.
pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
/// Let's Encrypt's staging server: generous limits, certificates no
/// browser trusts. For trying an installation out.
pub const LETS_ENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

/// How long the authority gets to look at the challenge, and then to sign.
const PATIENCE: Duration = Duration::from_secs(90);
/// The problem type an ACME server answers with when it limits a client.
const RATE_LIMITED: &str = "urn:ietf:params:acme:error:rateLimited";
const NO_ACCOUNT: &str = "urn:ietf:params:acme:error:accountDoesNotExist";

/// The answers to HTTP-01 challenges under way, by token.
#[derive(Debug, Default)]
pub struct Http01Challenges {
    answers: RwLock<HashMap<String, String>>,
}

impl Http01Challenges {
    /// Answers `token` with `key_authorization` until withdrawn.
    pub fn publish(&self, token: &str, key_authorization: &str) {
        self.answers
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(token.to_owned(), key_authorization.to_owned());
    }

    pub fn withdraw(&self, token: &str) {
        self.answers
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(token);
    }

    /// The answer for `token`, if a challenge for it is under way.
    pub fn answer(&self, token: &str) -> Option<String> {
        self.answers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(token)
            .cloned()
    }
}

/// Withdraws the answers it published when the exchange ends, however it
/// ends.
struct Published<'a> {
    challenges: &'a Http01Challenges,
    tokens: Vec<String>,
}

impl Published<'_> {
    fn publish(&mut self, token: &str, key_authorization: &str) {
        self.challenges.publish(token, key_authorization);
        self.tokens.push(token.to_owned());
    }
}

impl Drop for Published<'_> {
    fn drop(&mut self) {
        for token in &self.tokens {
            self.challenges.withdraw(token);
        }
    }
}

/// The answer to showing a TXT record: whether the world can see it now, or
/// why it cannot.
pub type Shown<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// How a name is proven.
enum Proof<'a> {
    /// HTTP-01, with what the proxy answers.
    Web(Published<'a>),
    /// DNS-01, with what shows the name and the value of a TXT record.
    Record(&'a (dyn Fn(String, String) -> Shown<'a> + Send + Sync)),
}

impl Proof<'_> {
    fn kind(&self) -> ChallengeType {
        match self {
            Proof::Web(_) => ChallengeType::Http01,
            Proof::Record(_) => ChallengeType::Dns01,
        }
    }

    fn words(&self) -> &'static str {
        match self {
            Proof::Web(_) => "a web request",
            Proof::Record(_) => "a DNS record",
        }
    }

    /// Makes `answer` to the challenge `token` visible to the authority.
    async fn show(
        &mut self,
        host: &str,
        token: &str,
        answer: &KeyAuthorization,
    ) -> Result<(), IssueError> {
        match self {
            Proof::Web(published) => {
                published.publish(token, answer.as_str());
                Ok(())
            }
            Proof::Record(show) => show(challenge_record(host), answer.dns_value())
                .await
                .map_err(IssueError::Refused),
        }
    }
}

/// Speaks ACME to one directory, proving names through the proxy's
/// HTTP-01 answers or a DNS record.
#[derive(Debug)]
pub struct AcmeClient {
    directory: String,
    challenges: Arc<Http01Challenges>,
}

impl AcmeClient {
    /// A client for the authority at `directory` (such as
    /// [`LETS_ENCRYPT`]) whose challenges the proxy answers from
    /// `challenges`.
    pub fn new(directory: impl Into<String>, challenges: Arc<Http01Challenges>) -> Self {
        Self {
            directory: directory.into(),
            challenges,
        }
    }

    /// The directory it speaks to.
    pub fn directory(&self) -> &str {
        &self.directory
    }

    /// Registers a new account, agreeing to the authority's terms. Returns
    /// what proves the account later, its private key included: a secret
    /// to keep locked.
    pub async fn register(&self) -> Result<String, IssueError> {
        let builder = Account::builder().map_err(|error| no_client(&error))?;
        let new = NewAccount {
            contact: &[],
            terms_of_service_agreed: true,
            only_return_existing: false,
        };
        let (_, credentials) = builder
            .create(&new, self.directory.clone(), None)
            .await
            .map_err(|error| refused("did not open an account", &error))?;
        serde_json::to_string(&credentials).map_err(|error| {
            IssueError::Refused(format!("Havn could not keep its account: {error}"))
        })
    }

    /// Gets a certificate for `host` with the account `account` (what
    /// [`AcmeClient::register`] returned), proving the name over HTTP-01.
    /// The private key is made here and handed back with the chain.
    pub async fn issue(&self, account: &str, host: &str) -> Result<Issued, IssueError> {
        let published = Published {
            challenges: &self.challenges,
            tokens: Vec::new(),
        };
        let order = prove(account, host, Proof::Web(published)).await?;
        finish(order, host).await
    }

    /// The same for a wildcard, or any name, over DNS-01. `show` gets the
    /// name and the value of a TXT record, and returns once the world can
    /// see it or says why it cannot. The record is the caller's to take
    /// away when this is over.
    pub async fn issue_over_dns<'a>(
        &self,
        account: &str,
        host: &str,
        show: &'a (dyn Fn(String, String) -> Shown<'a> + Send + Sync),
    ) -> Result<Issued, IssueError> {
        let order = prove(account, host, Proof::Record(show)).await?;
        finish(order, host).await
    }
}

/// The name of the TXT record that proves `host`.
fn challenge_record(host: &str) -> String {
    format!("_acme-challenge.{}", host.trim_start_matches("*."))
}

async fn place_order(account: &str, host: &str) -> Result<Order, IssueError> {
    let credentials: AccountCredentials = serde_json::from_str(account).map_err(|error| {
        IssueError::Refused(format!("Havn's account could not be read: {error}"))
    })?;
    let account = Account::builder()
        .map_err(|error| no_client(&error))?
        .from_credentials(credentials)
        .await
        .map_err(|error| refused("did not recognise Havn's account", &error))?;
    let identifiers = [Identifier::Dns(host.to_owned())];
    account
        .new_order(&NewOrder::new(&identifiers))
        .await
        .map_err(|error| refused("did not take the order", &error))
}

/// Orders a certificate for `host` and proves the name: each answer is
/// visible before the authority is told to look, until it has looked.
async fn prove(account: &str, host: &str, mut proof: Proof<'_>) -> Result<Order, IssueError> {
    let mut order = place_order(account, host).await?;
    let mut authorizations = order.authorizations();
    while let Some(authorization) = authorizations.next().await {
        let mut authorization =
            authorization.map_err(|error| refused("did not say what to prove", &error))?;
        match authorization.status {
            AuthorizationStatus::Valid => continue,
            AuthorizationStatus::Pending => {}
            other => {
                return Err(IssueError::Refused(format!(
                    "Let's Encrypt says the proof for {host} is {other:?}, so it cannot be proven now"
                )));
            }
        }
        let mut challenge = authorization.challenge(proof.kind()).ok_or_else(|| {
            IssueError::Refused(format!(
                "Let's Encrypt offered no way to prove {host} by {}",
                proof.words()
            ))
        })?;
        let answer = challenge.key_authorization();
        proof.show(host, &challenge.token, &answer).await?;
        challenge
            .set_ready()
            .await
            .map_err(|error| refused("did not look at the proof", &error))?;
    }

    let status = order
        .poll_ready(&retries())
        .await
        .map_err(|error| refused("did not finish looking at the proof", &error))?;
    if status != OrderStatus::Ready {
        return Err(IssueError::Refused(
            why_not_proven(&mut order, host, &proof).await,
        ));
    }
    Ok(order)
}

fn retries() -> RetryPolicy {
    RetryPolicy::new().timeout(PATIENCE)
}

/// Gets the certificate of an `order` whose names are proven. Its private
/// key is made here.
async fn finish(mut order: Order, host: &str) -> Result<Issued, IssueError> {
    let key = rcgen::KeyPair::generate()
        .map_err(|error| IssueError::Refused(format!("Havn could not make a key: {error}")))?;
    let mut params = rcgen::CertificateParams::new(vec![host.to_owned()]).map_err(|error| {
        IssueError::Refused(format!("{host} cannot be put in a certificate: {error}"))
    })?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    let request = params.serialize_request(&key).map_err(|error| {
        IssueError::Refused(format!("Havn could not make the request: {error}"))
    })?;
    order
        .finalize_csr(request.der())
        .await
        .map_err(|error| refused("did not sign the certificate", &error))?;
    let chain = order
        .poll_certificate(&retries())
        .await
        .map_err(|error| refused("did not hand over the certificate", &error))?;
    Ok(Issued {
        chain,
        key: key.serialize_pem(),
    })
}

/// What the authority said about the proof of `host` that failed, in its
/// own words when it gave some.
async fn why_not_proven(order: &mut Order, host: &str, proof: &Proof<'_>) -> String {
    let mut authorizations = order.authorizations();
    while let Some(Ok(authorization)) = authorizations.next().await {
        let said = authorization
            .challenges
            .iter()
            .filter_map(|challenge| challenge.error.as_ref())
            .find_map(|problem| problem.detail.clone());
        if let Some(detail) = said {
            return format!("{host} could not be proven: {detail}");
        }
    }
    match proof {
        Proof::Web(_) => format!(
            "{host} could not be proven: the authority could not fetch the answer from this server at http://{host}{CHALLENGE_PATH}"
        ),
        Proof::Record(_) => format!(
            "{host} could not be proven: the authority did not find the record {}",
            challenge_record(host)
        ),
    }
}

/// Havn could not set up its HTTPS client for the authority.
fn no_client(error: &instant_acme::Error) -> IssueError {
    IssueError::Refused(format!(
        "Havn could not set up its connection to Let's Encrypt ({error})"
    ))
}

/// The authority answered `error` to the step that `did`; a rate limit and
/// an unknown account are told apart, everything else is a refusal in its
/// words.
fn refused(did: &str, error: &instant_acme::Error) -> IssueError {
    match error {
        instant_acme::Error::Api(problem) if problem.r#type.as_deref() == Some(RATE_LIMITED) => {
            IssueError::RateLimited { until: None }
        }
        instant_acme::Error::Api(problem) if problem.r#type.as_deref() == Some(NO_ACCOUNT) => {
            IssueError::NoAccount
        }
        instant_acme::Error::Api(problem) => IssueError::Refused(format!(
            "Let's Encrypt {did}: {}",
            problem
                .detail
                .clone()
                .or_else(|| problem.r#type.clone())
                .unwrap_or_else(|| "it gave no reason".to_owned())
        )),
        other => IssueError::Refused(format!(
            "Let's Encrypt {did}: it could not be reached, or did not answer as an ACME server ({other})"
        )),
    }
}
