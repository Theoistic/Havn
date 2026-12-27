//! The state of the simulated cluster, shared until someone changes it.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use havn_ui_core::data::Snapshot;

/// Reads and writes like the [`Snapshot`] it holds. Copying it is free: the
/// state itself is copied the first time one of the copies is written to.
/// Tests that press everything copy the cluster before every press.
#[derive(Clone, Debug)]
pub struct Shared(Arc<Snapshot>);

impl Shared {
    /// The state as it is now, for the UI to show.
    pub fn now(&self) -> Arc<Snapshot> {
        Arc::clone(&self.0)
    }
}

impl From<Snapshot> for Shared {
    fn from(data: Snapshot) -> Self {
        Self(Arc::new(data))
    }
}

impl Deref for Shared {
    type Target = Snapshot;

    fn deref(&self) -> &Snapshot {
        &self.0
    }
}

impl DerefMut for Shared {
    fn deref_mut(&mut self) -> &mut Snapshot {
        Arc::make_mut(&mut self.0)
    }
}
