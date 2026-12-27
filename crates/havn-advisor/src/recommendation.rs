use havn_types::{ByteSize, MilliCpu};

/// A suggestion, with the figures a person needs to accept or reject it.
#[derive(Clone, Debug, PartialEq)]
pub struct Recommendation {
    pub rule: Rule,
    /// The figures the rule looked at.
    pub evidence: Vec<Evidence>,
    pub action: Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rule {
    ScaleOut,
    ScaleIn,
    RightSizeMemory,
    RightSizeCpu,
    RestartLoop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub label: String,
    pub value: String,
}

impl Evidence {
    pub(crate) fn new(label: &str, value: impl Into<String>) -> Self {
        Self {
            label: label.to_owned(),
            value: value.into(),
        }
    }
}

/// What applying a recommendation would change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    SetReplicas(u32),
    SetMemoryLimit(ByteSize),
    SetCpuLimit(MilliCpu),
    /// Nothing to apply; a person has to look.
    Investigate,
}
