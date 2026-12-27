//! The agent dials again, for ever.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

mod common;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Server, echo};
use havn_link::{Link, stay_linked};
use tokio::io::{DuplexStream, duplex};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep};

#[tokio::test(start_paused = true)]
async fn it_waits_longer_each_time_up_to_half_a_minute() {
    let start = Instant::now();
    let dialled = Arc::new(Mutex::new(Vec::new()));
    let dial = {
        let dialled = dialled.clone();
        move || {
            let attempt = {
                let mut dialled = dialled.lock().unwrap();
                dialled.push(start.elapsed().as_secs());
                dialled.len()
            };
            async move {
                // The first one hangs, until it is given up.
                if attempt == 1 {
                    std::future::pending::<()>().await;
                }
                Err::<DuplexStream, _>(io::Error::other("no route to Havn"))
            }
        }
    };
    let agent = tokio::spawn(stay_linked(dial, Arc::new(Server::new(echo))));
    sleep(Duration::from_secs(155)).await;
    agent.abort();
    assert_eq!(
        *dialled.lock().unwrap(),
        [0, 31, 33, 37, 45, 61, 91, 121, 151]
    );
}

#[tokio::test(start_paused = true)]
async fn it_dials_soon_after_a_link_that_held_and_later_after_one_that_did_not() {
    let (accept, mut accepted) = mpsc::unbounded_channel();
    let dial = move || {
        let (near, far) = duplex(64 * 1024);
        accept.send(Link::new(far)).unwrap();
        async move { Ok(near) }
    };
    let _agent = tokio::spawn(stay_linked(dial, Arc::new(Server::new(echo))));

    // Closed as soon as it is made, as by a Havn that will not have it.
    let mut waited = Vec::new();
    for _ in 0..5 {
        accepted.recv().await.unwrap().close();
        let since = Instant::now();
        let link = accepted.recv().await.unwrap();
        waited.push(since.elapsed().as_secs());
        link.close();
    }
    assert!(waited.is_sorted(), "{waited:?}");
    assert!(waited[4] >= 16, "{waited:?}");

    let link = accepted.recv().await.unwrap();
    assert_eq!(link.host().await.unwrap(), b"a server");
    sleep(Duration::from_secs(60)).await;
    link.close();
    let since = Instant::now();
    accepted.recv().await.unwrap();
    assert_eq!(since.elapsed().as_secs(), 1);
}
