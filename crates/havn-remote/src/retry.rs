//! Trying again what may work a moment later.

use std::time::Duration;

/// How long to wait, and how often to try.
#[derive(Clone, Debug)]
pub struct Patience {
    /// How often a request is made before its failure counts.
    pub tries: u32,
    /// The wait before the second try. Each one after that waits twice as
    /// long.
    pub first_wait: Duration,
    /// How long a server may take to answer, the time to send it a file or
    /// read one from it aside.
    pub answer: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            tries: 5,
            first_wait: Duration::from_secs(1),
            answer: Duration::from_secs(60),
        }
    }
}

/// Why something did not work, in words for a person.
#[derive(Debug)]
pub(crate) struct Trouble {
    pub why: String,
    /// Whether it may work a moment later.
    pub passing: bool,
}

impl Trouble {
    pub fn passing(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            passing: true,
        }
    }

    pub fn lasting(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            passing: false,
        }
    }
}

impl Patience {
    /// Does `work` until it works, fails for good, or was tried enough.
    pub(crate) async fn retry<T, F>(&self, mut work: impl FnMut() -> F) -> Result<T, String>
    where
        F: Future<Output = Result<T, Trouble>>,
    {
        let mut wait = self.first_wait;
        for _ in 1..self.tries {
            match work().await {
                Err(trouble) if trouble.passing => tokio::time::sleep(wait).await,
                other => return other.map_err(|trouble| trouble.why),
            }
            wait *= 2;
        }
        work().await.map_err(|trouble| trouble.why)
    }
}
