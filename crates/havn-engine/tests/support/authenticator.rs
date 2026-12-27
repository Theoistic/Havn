//! A software passkey: an authenticator in the test, so the server's half
//! of every WebAuthn ceremony runs for real without a fingerprint reader.
//!
//! It does what a browser and a platform authenticator do together: reads
//! the server's options, makes an ES256 key pair, answers registration
//! with a "none" attestation and sign-ins with a signature over the
//! authenticator data and the client data, exactly as WebAuthn defines
//! them. What it cannot show is that a real browser and a real
//! authenticator accept the options and produce answers of this shape;
//! that takes a person at a real browser.

#![allow(clippy::unwrap_used)]

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn unb64(text: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).unwrap()
}

/// One authenticator holding one passkey, once it has made it.
pub struct Authenticator {
    key: SigningKey,
    credential: Vec<u8>,
    user: Option<Vec<u8>>,
    counter: u32,
    /// The address the browser has open.
    origin: String,
}

impl Authenticator {
    /// A different key for every `seed`, in a browser that is where the
    /// engine believes it is opened, as `Config::new` says.
    pub fn new(seed: &str) -> Self {
        Self::at("http://localhost:7080", seed)
    }

    /// The same in a browser at `origin`.
    pub fn at(origin: &str, seed: &str) -> Self {
        let secret = Sha256::digest(format!("havn-test-key {seed}").as_bytes());
        let credential = Sha256::digest(format!("havn-test-credential {seed}").as_bytes()).to_vec();
        Self {
            key: SigningKey::from_slice(&secret).unwrap(),
            credential,
            user: None,
            counter: 0,
            origin: origin.to_owned(),
        }
    }

    /// Answers `navigator.credentials.create` with the server's `options`.
    pub fn create(&mut self, options: &str) -> String {
        let options: Value = serde_json::from_str(options).unwrap();
        let public = &options["publicKey"];
        let rp = public["rp"]["id"].as_str().unwrap();
        self.user = Some(unb64(public["user"]["id"].as_str().unwrap()));
        let client = self.client_data("webauthn.create", public["challenge"].as_str().unwrap());

        let point = self.key.verifying_key().to_sec1_point(false);
        let point = point.as_bytes();
        let mut cose = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        cose.extend_from_slice(&point[1..33]);
        cose.extend_from_slice(&[0x22, 0x58, 0x20]);
        cose.extend_from_slice(&point[33..65]);

        // Flags: user present, user verified, attested credential data.
        let mut data = authenticator_data(rp, 0x45, 0);
        data.extend_from_slice(&[0; 16]);
        data.extend_from_slice(&u16::try_from(self.credential.len()).unwrap().to_be_bytes());
        data.extend_from_slice(&self.credential);
        data.extend_from_slice(&cose);

        let mut attestation = vec![0xa3];
        attestation.extend(text("fmt"));
        attestation.extend(text("none"));
        attestation.extend(text("attStmt"));
        attestation.push(0xa0);
        attestation.extend(text("authData"));
        attestation.extend(bytes(&data));

        json!({
            "id": b64(&self.credential),
            "rawId": b64(&self.credential),
            "type": "public-key",
            "response": {
                "attestationObject": b64(&attestation),
                "clientDataJSON": b64(client.as_bytes()),
            },
            "extensions": {},
        })
        .to_string()
    }

    /// Answers `navigator.credentials.get` with the server's `options`.
    pub fn get(&mut self, options: &str) -> String {
        let options: Value = serde_json::from_str(options).unwrap();
        let public = &options["publicKey"];
        let rp = public["rpId"].as_str().unwrap();
        let client = self.client_data("webauthn.get", public["challenge"].as_str().unwrap());
        self.counter += 1;
        // Flags: user present, user verified.
        let data = authenticator_data(rp, 0x05, self.counter);
        let mut signed = data.clone();
        signed.extend_from_slice(&Sha256::digest(client.as_bytes()));
        let signature: Signature = self.key.sign(&signed);
        json!({
            "id": b64(&self.credential),
            "rawId": b64(&self.credential),
            "type": "public-key",
            "response": {
                "authenticatorData": b64(&data),
                "clientDataJSON": b64(client.as_bytes()),
                "signature": b64(signature.to_der().as_bytes()),
                "userHandle": self.user.as_deref().map(b64),
            },
            "extensions": {},
        })
        .to_string()
    }

    fn client_data(&self, kind: &str, challenge: &str) -> String {
        json!({
            "type": kind,
            "challenge": challenge,
            "origin": self.origin,
            "crossOrigin": false,
        })
        .to_string()
    }
}

fn authenticator_data(rp: &str, flags: u8, counter: u32) -> Vec<u8> {
    let mut data = Sha256::digest(rp.as_bytes()).to_vec();
    data.push(flags);
    data.extend_from_slice(&counter.to_be_bytes());
    data
}

/// A CBOR text string.
fn text(value: &str) -> Vec<u8> {
    let mut out = vec![0x60 + u8::try_from(value.len()).unwrap()];
    out.extend_from_slice(value.as_bytes());
    out
}

/// A CBOR byte string.
fn bytes(value: &[u8]) -> Vec<u8> {
    let mut out = match value.len() {
        len if len < 24 => vec![0x40 + u8::try_from(len).unwrap()],
        len if len < 256 => vec![0x58, u8::try_from(len).unwrap()],
        len => {
            let len = u16::try_from(len).unwrap().to_be_bytes();
            vec![0x59, len[0], len[1]]
        }
    };
    out.extend_from_slice(value);
    out
}
