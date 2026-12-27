//! Carries whole files to and from storage on another server: S3-compatible
//! storage (Amazon, MinIO, Backblaze, Hetzner and the like) and SFTP
//! servers.
//!
//! It is the engine's [`Remote`], and knows no more than that asks: put,
//! get, list and delete files under names. What is in them, when they are
//! copied and how long they are kept is the engine's.
//!
//! A file is carried a piece at a time, whatever its size. What may work a
//! moment later (no answer, a busy server) is tried again a few times
//! ([`Patience`]); what would fail again is said at once.
//!
//! There is no AWS SDK: the five requests Havn makes are small, and the SDK
//! is not. [`sign`] has the signature, which the binary needs for
//! Amazon's DNS service too.

mod retry;
mod s3;
mod sftp;
pub mod sign;

use async_trait::async_trait;
use havn_engine::Remote;
use havn_engine::remote::{Opened, Place};

pub use crate::retry::Patience;

/// Opens places for the engine.
#[derive(Clone, Debug, Default)]
pub struct Carrier {
    pub patience: Patience,
}

#[async_trait]
impl Remote for Carrier {
    async fn open(&self, place: &Place) -> Result<Opened, String> {
        match place {
            Place::S3 { .. } => Ok(Opened {
                files: Box::new(s3::Bucket::new(place, self.patience.clone())?),
                host_key: None,
            }),
            Place::Sftp { .. } => {
                let (files, host_key) = sftp::connect(place, &self.patience).await?;
                Ok(Opened {
                    files: Box::new(files),
                    host_key: Some(host_key),
                })
            }
        }
    }
}
