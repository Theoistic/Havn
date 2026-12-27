//! Git's packets, in which Havn's lines travel after Git's own answer.
//!
//! Each begins with its length in four hex digits; `0000` ends a list of
//! them. In the answer to a push the first byte of each says what it is:
//! 1, Git's report to the client; 2, text for whoever pushes, shown as
//! `remote: …`; 3, why it ends here.

pub(super) const FLUSH: &[u8] = b"0000";

/// The most a packet may hold, by the protocol: 65520 bytes with its length
/// and the byte that says what it is.
const LONGEST: usize = 65_515;

const REPORT: u8 = 1;
const TEXT: u8 = 2;
const FATAL: u8 = 3;

pub(super) fn packet(content: &[u8]) -> Vec<u8> {
    let mut packet = format!("{:04x}", content.len() + FLUSH.len()).into_bytes();
    packet.extend_from_slice(content);
    packet
}

/// `text` in packets of `kind`.
fn say(kind: u8, text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(LONGEST)
        .flat_map(|part| packet(&[&[kind], part].concat()))
        .collect()
}

/// Passes on Git's answer to a push without the `0000` that ends it, so
/// that more can be said.
#[derive(Default)]
pub(super) struct Relay {
    /// The beginning of a packet that is not all here.
    held: Vec<u8>,
    /// Whether the packets say what they are, as the first one shows. To a
    /// client that did not ask for it, nothing can be said.
    marked: Option<bool>,
    /// Git ended its answer.
    ended: bool,
}

impl Relay {
    pub fn pass_on(&mut self, piece: &[u8]) -> Vec<u8> {
        self.held.extend_from_slice(piece);
        let mut whole = 0;
        while let Some(length) = length_at(&self.held[whole..]) {
            let packet = &self.held[whole..whole + length];
            if packet == FLUSH && self.marked == Some(true) {
                self.ended = true;
                self.held.drain(whole..whole + length);
                continue;
            }
            let marked = matches!(packet.get(4), Some(&(REPORT..=FATAL)));
            self.marked.get_or_insert(marked);
            whole += length;
        }
        self.held.drain(..whole).collect()
    }

    pub fn line(&self, line: &str) -> Vec<u8> {
        if self.marked == Some(true) {
            say(TEXT, &format!("{line}\n"))
        } else {
            Vec::new()
        }
    }

    pub fn sign_of_life(&self) -> Vec<u8> {
        if self.marked == Some(true) {
            packet(&[REPORT])
        } else {
            Vec::new()
        }
    }

    /// Every Git asks for marks. A client that did not, and to which Git has
    /// said nothing yet, takes this for nonsense and fails, as it should.
    pub fn fail(self, error: &str) -> Vec<u8> {
        if self.marked.unwrap_or(true) {
            say(FATAL, error)
        } else {
            Vec::new()
        }
    }

    pub fn end(self) -> Vec<u8> {
        let mut rest = self.held;
        if self.ended {
            rest.extend_from_slice(FLUSH);
        }
        rest
    }
}

/// How long the packet is that `bytes` begin with, if it is all there.
fn length_at(bytes: &[u8]) -> Option<usize> {
    let digits = std::str::from_utf8(bytes.get(..4)?).ok()?;
    // Below four it is a mark, such as the one that ends a list.
    let length = usize::from_str_radix(digits, 16).ok()?.max(4);
    (bytes.len() >= length).then_some(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What receive-pack answers a client that asked for marked packets:
    /// its report, itself made of packets, then the end.
    fn report() -> Vec<u8> {
        let inner = [
            packet(b"unpack ok\n"),
            packet(b"ok refs/heads/main\n"),
            FLUSH.to_vec(),
        ];
        [
            say(REPORT, &String::from_utf8(inner.concat()).unwrap()),
            FLUSH.to_vec(),
        ]
        .concat()
    }

    #[test]
    fn havn_speaks_between_git_s_report_and_its_end() {
        for cut in 0..report().len() {
            let (first, second) = (&report()[..cut], &report()[cut..]);
            let mut relay = Relay::default();
            let mut sent = relay.pass_on(first);
            sent.extend(relay.pass_on(second));
            sent.extend(relay.line("Deploying."));
            sent.extend(relay.end());
            let expected = [
                &report()[..report().len() - FLUSH.len()],
                b"0010\x02Deploying.\n",
                FLUSH,
            ];
            assert_eq!(sent, expected.concat(), "cut at {cut}");
        }
    }

    #[test]
    fn a_client_that_did_not_ask_for_marks_gets_git_s_answer_alone() {
        let plain = [packet(b"unpack ok\n"), FLUSH.to_vec()].concat();
        let mut relay = Relay::default();
        let mut sent = relay.pass_on(&plain);
        sent.extend(relay.line("Deploying."));
        sent.extend(relay.sign_of_life());
        sent.extend(relay.end());
        assert_eq!(sent, plain);
    }

    #[test]
    fn why_a_push_is_refused_is_told_before_git_said_anything() {
        assert_eq!(Relay::default().fail("Not now."), b"000d\x03Not now.");
        let mut plain = Relay::default();
        plain.pass_on(&packet(b"unpack ok\n"));
        assert_eq!(plain.fail("Not now."), b"");
    }

    #[test]
    fn a_line_longer_than_a_packet_is_sent_in_parts() {
        let relay = Relay {
            marked: Some(true),
            ..Relay::default()
        };
        let sent = relay.line(&"x".repeat(LONGEST));
        assert_eq!(length_at(&sent), Some(LONGEST + 5));
        assert_eq!(&sent[LONGEST + 5..], b"0006\x02\n");
    }
}
