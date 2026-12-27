//! Building images.

use futures_core::stream::BoxStream;
use havn_types::ImageId;

use crate::{ImageRef, Result};

/// An image build.
pub struct BuildContext {
    /// The files it may use.
    pub files: ArchiveStream,
    /// The Dockerfile's path among them.
    pub dockerfile: String,
    /// The name the built image gets.
    pub tag: ImageRef,
}

/// A tar, a piece at a time, so that a large one is never in memory whole.
/// An error in it fails what it is for: an archive that was cut off builds
/// nothing.
pub type ArchiveStream = BoxStream<'static, std::io::Result<Vec<u8>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildEvent {
    /// A line of build output.
    Log(String),
    /// Always the last event of a successful build.
    Built(ImageId),
}

pub type BuildStream = BoxStream<'static, Result<BuildEvent>>;
