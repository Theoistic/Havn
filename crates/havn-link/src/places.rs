//! How many streams a link has at once, and for whom.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The most streams to ports of the other server.
const TO_PORTS: usize = 4096;
/// The most streams Havn opens for itself, to that server's engine and to
/// hear about it. Apart from the others, so that Havn can still stop an app
/// that has more connections than are good for it.
const OWN: usize = 1024;

/// The most streams there are. Each may hold a window of 256 KiB that nobody
/// has read yet, on either side.
pub(crate) const STREAMS: usize = TO_PORTS + OWN;

/// The places for the streams of one link.
#[derive(Clone, Default)]
pub(crate) struct Places(Arc<Mutex<Taken>>);

#[derive(Default)]
struct Taken {
    own: usize,
    /// All of `by_port` together.
    to_ports: usize,
    by_port: HashMap<u16, usize>,
}

/// A place of one stream, which is free again when this is dropped.
pub(crate) struct Place {
    places: Places,
    port: Option<u16>,
}

impl Places {
    fn lock(&self) -> MutexGuard<'_, Taken> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For a stream Havn opens for itself.
    pub fn own(&self) -> io::Result<Place> {
        let mut taken = self.lock();
        if taken.own == OWN {
            return Err(io::Error::other(format!(
                "there are {OWN} connections open to the container engine of that server already, which is the most"
            )));
        }
        taken.own += 1;
        Ok(self.place(None))
    }

    /// For a stream to `port`. A port may have as many places as are still
    /// free: one that wants everything gets half of all, the next one half
    /// of the rest. So neither one app nor a few can shut out the others.
    pub fn to_port(&self, port: u16) -> io::Result<Place> {
        let mut taken = self.lock();
        let free = TO_PORTS - taken.to_ports;
        let of_port = taken.by_port.entry(port).or_default();
        if *of_port >= free {
            return Err(io::Error::other(format!(
                "there are {of_port} connections open to port {port} of that server already, which is the most it may have now"
            )));
        }
        *of_port += 1;
        taken.to_ports += 1;
        Ok(self.place(Some(port)))
    }

    fn place(&self, port: Option<u16>) -> Place {
        Place {
            places: self.clone(),
            port,
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut taken = self.places.lock();
        let Some(port) = self.port else {
            taken.own -= 1;
            return;
        };
        taken.to_ports -= 1;
        if let Some(of_port) = taken.by_port.get_mut(&port) {
            *of_port -= 1;
            if *of_port == 0 {
                taken.by_port.remove(&port);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything `port` can get now.
    fn fill(places: &Places, port: u16) -> Vec<Place> {
        std::iter::from_fn(|| places.to_port(port).ok()).collect()
    }

    #[test]
    fn an_app_that_takes_all_it_can_leaves_room_for_the_others_and_for_havn() {
        let places = Places::default();
        let greedy: Vec<_> = (1..=5).map(|port| fill(&places, port)).collect();
        let each: Vec<_> = greedy.iter().map(Vec::len).collect();
        assert_eq!(each, [2048, 1024, 512, 256, 128]);
        assert_eq!(fill(&places, 6).len(), 64);
        let refused = places.to_port(1).err().expect("it has its share");
        assert_eq!(
            refused.to_string(),
            "there are 2048 connections open to port 1 of that server already, which is the most it may have now"
        );
        let own: Vec<_> = std::iter::from_fn(|| places.own().ok()).collect();
        assert_eq!(own.len(), OWN);

        drop((greedy, own));
        let taken = places.lock();
        assert_eq!((taken.own, taken.to_ports, taken.by_port.len()), (0, 0, 0));
    }
}
