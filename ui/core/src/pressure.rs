use crate::kit::Tone;

/// How close something runs to its limit. Drives the colour coding.
///
/// Ordered from least to most urgent, so the hottest rows sort first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Pressure {
    /// No limit set, or no measurement yet.
    Unknown,
    Calm,
    Busy,
    Hot,
}

impl Pressure {
    const BUSY_FROM: f64 = 0.60;
    const HOT_FROM: f64 = 0.85;

    /// `ratio` is use divided by limit.
    pub fn of(ratio: Option<f64>) -> Self {
        match ratio {
            None => Self::Unknown,
            Some(r) if r >= Self::HOT_FROM => Self::Hot,
            Some(r) if r >= Self::BUSY_FROM => Self::Busy,
            Some(_) => Self::Calm,
        }
    }

    /// What the pressure means on screen.
    pub const fn tone(self) -> Tone {
        match self {
            Self::Unknown => Tone::Quiet,
            Self::Calm => Tone::Plain,
            Self::Busy => Tone::Warn,
            Self::Hot => Tone::Bad,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_by_share_of_limit() {
        assert_eq!(Pressure::of(None), Pressure::Unknown);
        assert_eq!(Pressure::of(Some(0.2)), Pressure::Calm);
        assert_eq!(Pressure::of(Some(0.6)), Pressure::Busy);
        assert_eq!(Pressure::of(Some(0.85)), Pressure::Hot);
        assert_eq!(Pressure::of(Some(1.4)), Pressure::Hot);
    }

    #[test]
    fn hotter_sorts_higher() {
        assert!(Pressure::Hot > Pressure::Busy);
        assert!(Pressure::Busy > Pressure::Calm);
        assert!(Pressure::Calm > Pressure::Unknown);
    }
}
