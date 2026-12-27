pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

pub type Result<T, E = RuntimeError> = std::result::Result<T, E>;

/// Why a runtime call failed.
///
/// Backends translate their engine's errors into these variants. Callers
/// branch on the variant, never on an engine-specific message.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RuntimeError {
    #[error("{kind} `{id}` not found")]
    NotFound { kind: &'static str, id: String },

    /// The request clashes with current state: a name is taken, a running
    /// container was asked to be removed without force, and so on.
    #[error("conflict: {0}")]
    Conflict(String),

    #[error("invalid spec: {0}")]
    InvalidSpec(String),

    /// The backend does not offer this operation. [`crate::RuntimeCaps`]
    /// reports the same fact up front.
    #[error("`{0}` is not supported by this runtime")]
    Unsupported(&'static str),

    /// The engine cannot be reached. Retrying later may work.
    #[error("container engine unavailable: {0}")]
    Unavailable(String),

    /// Any other engine failure.
    #[error("container engine error: {0}")]
    Engine(#[source] BoxError),
}

impl RuntimeError {
    pub fn not_found(kind: &'static str, id: impl Into<String>) -> Self {
        Self::NotFound {
            kind,
            id: id.into(),
        }
    }

    pub fn engine(error: impl Into<BoxError>) -> Self {
        Self::Engine(error.into())
    }
}
