//! `havn dns:set`: a DNS credential given and tried from a terminal.

use anyhow::bail;
use havn_client::HavnClient;
use havn_ui_contract::data::config::{Cmd, DnsCredential};

use super::{next_state, send};

/// Gives Havn the credential of `owner`, and waits until its provider has
/// said whether it is good. An error if it is not, or if that cannot be
/// known yet, so that a script notices.
pub(super) async fn set(
    client: &HavnClient,
    owner: String,
    provider: &str,
    token: String,
) -> anyhow::Result<()> {
    let command = Cmd::SetDnsCredential {
        app: owner.clone(),
        provider: provider.to_owned(),
        token,
    };
    send(client, command).await?;
    let mut seen = None;
    loop {
        let state = next_state(client, seen).await?;
        seen = Some(state.cursor);
        if let Some(outcome) = outcome(state.snapshot.config.dns_of(&owner)) {
            match outcome {
                Ok(said) => println!("{said}"),
                Err(said) => bail!("{said}"),
            }
            return Ok(());
        }
    }
}

/// What came of trying the credential that was set last; `None` while it
/// is being tried.
fn outcome(known: &DnsCredential) -> Option<Result<String, String>> {
    let before = if known.is_accepted() {
        ". The one before it stays in use"
    } else {
        ""
    };
    match known.last() {
        DnsCredential::Checking { failing: None, .. } => None,
        DnsCredential::Accepted { provider, .. } => {
            Some(Ok(format!("{provider} accepted the credential.")))
        }
        DnsCredential::Rejected { provider, reason } => Some(Err(format!(
            "{provider} rejected the credential: {reason}{before}"
        ))),
        DnsCredential::Checking {
            provider,
            failing: Some(failing),
        } => Some(Err(format!(
            "{provider} could not say whether the credential is good: {}. Havn keeps it and asks again later{before}",
            failing.reason
        ))),
        DnsCredential::None => Some(Err(
            "someone removed the credential before it was tried".to_owned()
        )),
    }
}

#[cfg(test)]
mod tests {
    use havn_types::Timestamp;
    use havn_ui_contract::data::config::Failing;

    use super::*;

    #[test]
    fn a_script_goes_on_only_with_a_credential_that_was_accepted() {
        let checking = |failing| DnsCredential::Checking {
            provider: "deSEC".to_owned(),
            failing,
        };
        assert_eq!(outcome(&checking(None)), None);
        let failing = Failing {
            since: Timestamp::from_millis(0),
            reason: "it could not be connected to".to_owned(),
            next_try: Timestamp::from_millis(600_000),
        };
        assert_eq!(
            outcome(&checking(Some(failing))),
            Some(Err(
                "deSEC could not say whether the credential is good: it could not be connected to. Havn keeps it and asks again later".to_owned()
            ))
        );
        let accepted = DnsCredential::accepted("deSEC");
        assert!(outcome(&accepted).unwrap().is_ok());
        let rejected = DnsCredential::Rejected {
            provider: "deSEC".to_owned(),
            reason: "it answered 401: Invalid token".to_owned(),
        };
        assert!(outcome(&rejected).unwrap().is_err());
        assert!(outcome(&DnsCredential::None).unwrap().is_err());

        // It is about the one that was just set, not the one in use.
        let after = |last| DnsCredential::Accepted {
            provider: "Gandi".to_owned(),
            next: Some(Box::new(last)),
        };
        assert_eq!(outcome(&after(checking(None))), None);
        assert_eq!(
            outcome(&after(rejected)),
            Some(Err(
                "deSEC rejected the credential: it answered 401: Invalid token. The one before it stays in use".to_owned()
            ))
        );
    }
}
