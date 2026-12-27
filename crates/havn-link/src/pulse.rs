//! What both sides send to show that they are still there.

use std::time::Duration;

use tokio::io::{AsyncWriteExt as _, copy_buf, sink};

use crate::Stream;

/// Often enough that a few may be late before the link counts as dead.
pub(crate) const EVERY: Duration = Duration::from_secs(5);

/// Sends something now and then, and drops what the other side sends: that
/// it arrived is noted for the whole link (`wire`). Ends with the stream.
pub(crate) async fn beat(stream: Stream) {
    let (mut receiving, mut sending) = stream.into_split();
    let mut nowhere = sink();
    let speak = async {
        loop {
            tokio::time::sleep(EVERY).await;
            if sending.write_all(&[0]).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        _ = copy_buf(&mut receiving, &mut nowhere) => {}
        () = speak => {}
    }
}
