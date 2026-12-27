//! Hands an email to the server a person set up, over SMTP: one connection
//! for each message, encrypted before the login, and never without if it
//! was to be encrypted.
//!
//! The conversation is held here, step by step, and not by the library's
//! own `send`, because what a failure means depends on the step: a server
//! that refuses one reader works for the others, and one that has the
//! message may still deliver it.

use std::error::Error as _;
use std::time::Duration;

use havn_engine::notify::{Failure, Mail, MailAccount};
use havn_ui_contract::data::alerts::channels::Security;
use lettre::address::Envelope;
use lettre::message::header::{HeaderName, HeaderValue};
use lettre::message::{Mailbox, MultiPart};
use lettre::transport::smtp::Error;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Certificate, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail as MailFrom, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use lettre::transport::smtp::response::{Response, Severity};
use lettre::{Address, Message};

/// The ways to log in Havn knows, over an encrypted connection.
const LOGINS: [Mechanism; 2] = [Mechanism::Plain, Mechanism::Login];
/// How long the server gets to say goodbye.
const GOODBYE: Duration = Duration::from_secs(1);

/// How long the server may take.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    /// From the connection until it is ready for the message.
    pub until_handed_over: Duration,
    /// From then on until it says that it took the message.
    pub until_taken: Duration,
}

/// Sends `mail` through the server of `account`. `trusted` are certificates
/// to trust besides those the system does.
pub(super) async fn send(
    account: &MailAccount,
    mail: &Mail,
    trusted: &[Certificate],
    limits: Limits,
) -> Result<(), Failure> {
    let host = &account.server.host;
    let (message, mut refused) = compose(&account.server.from, mail)?;
    let ready = async {
        let mut connection = connect(account, trusted).await.map_err(Failure::Channel)?;
        let more = address(&mut connection, host, message.envelope()).await?;
        Ok((connection, more))
    };
    let Ok(ready) = tokio::time::timeout(limits.until_handed_over, ready).await else {
        return Err(Failure::Channel(silent(account, limits.until_handed_over)));
    };
    let (mut connection, more) = ready?;
    refused.extend(more);

    let message = message.formatted();
    let taken = tokio::time::timeout(limits.until_taken, connection.message(&message)).await;
    let Ok(taken) = taken else {
        let secs = limits.until_taken.as_secs();
        return Err(Failure::Unsure(format!(
            "{host} has the message and did not say within {secs} seconds whether it takes it, so it may have arrived"
        )));
    };
    match taken {
        Ok(answer) => expect(&answer, Severity::PositiveCompletion, host)?,
        Err(error) if error.status().is_some() => return Err(not_taken(host, &error)),
        Err(_) => {
            return Err(Failure::Unsure(format!(
                "the connection to {host} broke off before it said whether it takes the message, so it may have arrived"
            )));
        }
    }
    // The server has the message now, however the goodbye goes.
    say_goodbye(&mut connection).await;
    if refused.is_empty() {
        Ok(())
    } else {
        Err(Failure::Reader(refused.join("; ")))
    }
}

async fn say_goodbye(connection: &mut AsyncSmtpConnection) {
    let _ = tokio::time::timeout(GOODBYE, connection.quit()).await;
}

/// That the server did not answer within `longest`.
fn silent(account: &MailAccount, longest: Duration) -> String {
    let server = &account.server;
    // The most common mistake: the server waits for the other to begin.
    let hint = if server.port == 465 && server.security != Security::Tls {
        ". Port 465 is usually for TLS from the start"
    } else {
        ""
    };
    format!(
        "{} did not answer within {} seconds{hint}",
        server.host,
        longest.as_secs()
    )
}

/// Tells the server who the message is from and for, until it is ready to
/// take it. Returns why it refused each reader it did refuse, unless that
/// was every one.
async fn address(
    connection: &mut AsyncSmtpConnection,
    host: &str,
    envelope: &Envelope,
) -> Result<Vec<String>, Failure> {
    let is_ascii = |address: &Address| AsRef::<str>::as_ref(address).is_ascii();
    let from = envelope.from().cloned();
    let all_ascii = from.as_ref().is_none_or(is_ascii) && envelope.to().iter().all(is_ascii);
    let info = connection.server_info();
    let takes_any = info.supports_feature(Extension::SmtpUtfEight);
    let parameters = if takes_any && !all_ascii {
        vec![
            MailParameter::SmtpUtfEight,
            MailParameter::Body(MailBodyParameter::EightBitMime),
        ]
    } else {
        Vec::new()
    };
    let cannot_take = |address: &Address| {
        (!takes_any && !is_ascii(address)).then(|| {
            format!("{host} takes no address with letters beyond a to z, such as {address}")
        })
    };
    if let Some(why) = from.as_ref().and_then(cannot_take) {
        return Err(Failure::Channel(why));
    }
    let answer = connection.command(MailFrom::new(from, parameters)).await;
    answer.map_err(|error| not_taken(host, &error))?;

    let mut refused = Vec::new();
    for to in envelope.to() {
        if let Some(why) = cannot_take(to) {
            refused.push(why);
            continue;
        }
        let answer = connection.command(Rcpt::new(to.clone(), Vec::new())).await;
        match answer {
            Ok(_) => {}
            Err(error) if is_about_the_reader(&error) => {
                refused.push(refused_words(
                    host,
                    &format!("did not take it for {to}"),
                    &error,
                ));
            }
            Err(error) => return Err(not_taken(host, &error)),
        }
    }
    if refused.len() == envelope.to().len() {
        say_goodbye(connection).await;
        return Err(Failure::Reader(refused.join("; ")));
    }
    let answer = connection.command(Data).await;
    let answer = answer.map_err(|error| not_taken(host, &error))?;
    expect(&answer, Severity::PositiveIntermediate, host)?;
    Ok(refused)
}

/// Whether a server that refused an address refuses that one alone. One that
/// is closing, wants a login first or passes nothing on for Havn would refuse
/// every other too.
fn is_about_the_reader(error: &Error) -> bool {
    let Some(code) = error.status() else {
        return false;
    };
    let said = cause(error).to_ascii_lowercase();
    let policy = said.starts_with("5.7.") || said.contains("relay") || said.contains("authentic");
    !matches!(code.to_string().as_str(), "421" | "530") && !policy
}

/// Anything but the kind of answer that belongs here means that the two do
/// not understand each other, and nothing more is said.
fn expect(answer: &Response, severity: Severity, host: &str) -> Result<(), Failure> {
    if answer.code().severity == severity {
        Ok(())
    } else {
        Err(Failure::Channel(format!(
            "{host} gave an answer that does not belong there: {}",
            answer.code()
        )))
    }
}

/// Connects to the server of `account` and logs in.
async fn connect(
    account: &MailAccount,
    trusted: &[Certificate],
) -> Result<AsyncSmtpConnection, String> {
    let server = &account.server;
    let host = &server.host;
    let me = ClientId::default();
    let encryption = || {
        let builder = TlsParameters::builder(host.clone());
        let trusted = trusted.iter().cloned();
        trusted
            .fold(builder, |builder, one| builder.add_root_certificate(one))
            .build_rustls()
            .map_err(|error| not_encrypted(host, &error))
    };

    let from_the_start = match server.security {
        Security::Tls => Some(encryption()?),
        Security::StartTls | Security::Unencrypted => None,
    };
    let address = (host.as_str(), server.port);
    let mut connection =
        AsyncSmtpConnection::connect_tokio1(address, None, &me, from_the_start, None)
            .await
            .map_err(|error| not_connected(host, server.port, &error))?;
    if server.security == Security::StartTls {
        if !connection.can_starttls() {
            return Err(format!(
                "{host} does not offer STARTTLS on port {}, so nothing was sent to it",
                server.port
            ));
        }
        connection
            .starttls(encryption()?, &me)
            .await
            .map_err(|error| not_encrypted(host, &error))?;
    }
    if !server.user.is_empty() {
        let login = Credentials::new(server.user.clone(), account.password.clone());
        connection.auth(&LOGINS, &login).await.map_err(|error| {
            if error.is_client() {
                format!("{host} offers no way to log in with a password")
            } else {
                refused_words(host, "did not accept the user and the password", &error)
            }
        })?;
    }
    Ok(connection)
}

/// The message as it goes over the wire, and why each address it cannot go
/// to is left out, unless that is every one.
fn compose(from: &str, mail: &Mail) -> Result<(Message, Vec<String>), Failure> {
    let parsed = |text: &str| {
        text.parse::<Address>()
            .map_err(|_| format!("{text} is not an address email can go to"))
    };
    let (to, refused): (Vec<_>, Vec<_>) =
        mail.to.iter().map(|to| parsed(to)).partition(Result::is_ok);
    let refused: Vec<String> = refused.into_iter().filter_map(Result::err).collect();
    if to.is_empty() {
        return Err(Failure::Reader(refused.join("; ")));
    }
    let host = from.rsplit_once('@').map_or("havn", |(_, host)| host);
    let from = parsed(from).map_err(Failure::Channel)?;
    let mut message = Message::builder()
        .from(Mailbox::new(Some("Havn".to_owned()), from))
        .subject(mail.subject.clone())
        .message_id(Some(format!("<{}.havn@{host}>", mail.id)))
        // So that nobody's "I am on holiday" answers an alert.
        .raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("Auto-Submitted"),
            "auto-generated".to_owned(),
        ));
    for to in to.into_iter().flatten() {
        message = message.to(Mailbox::new(None, to));
    }
    let body = MultiPart::alternative_plain_html(mail.text.clone(), mail.html.clone());
    match message.multipart(body) {
        Ok(message) => Ok((message, refused)),
        Err(error) => Err(Failure::Channel(format!(
            "the message could not be written: {error}"
        ))),
    }
}

/// What is behind `error`, without the library's own words around it nor
/// the system's number after it.
fn cause(error: &Error) -> String {
    let mut cause = error.source();
    while let Some(deeper) = cause.and_then(std::error::Error::source) {
        cause = Some(deeper);
    }
    let cause = cause.map_or_else(|| error.to_string(), ToString::to_string);
    let words = cause.split(" (os error ").next().unwrap_or(&cause);
    words.trim_end_matches('.').to_owned()
}

fn not_connected(host: &str, port: u16, error: &Error) -> String {
    if error.is_tls() {
        return not_encrypted(host, error);
    }
    if let Some(code) = error.status() {
        return format!("{host} turned Havn away: {code} {}", cause(error));
    }
    format!(
        "{host} could not be reached on port {port}: {}",
        cause(error)
    )
}

fn not_encrypted(host: &str, error: &Error) -> String {
    format!(
        "no encrypted connection to {host} came about: {}",
        cause(error)
    )
}

fn not_taken(host: &str, error: &Error) -> Failure {
    Failure::Channel(refused_words(host, "did not take the message", error))
}

/// What the server answered, or that it did not.
fn refused_words(host: &str, what: &str, error: &Error) -> String {
    match error.status() {
        Some(code) => format!("{host} {what}: {code} {}", cause(error)),
        // It was not even asked: it lacks something the message needs.
        None if error.is_client() => format!("{host} {what}: {}", cause(error)),
        None => format!("the connection to {host} broke off"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use havn_ui_contract::data::alerts::channels::MailServer;
    use rcgen::{CertifiedKey, generate_simple_self_signed};
    use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufStream};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::rustls::pki_types::PrivateKeyDer;

    use super::*;

    const PASSWORD: &str = "correct horse";
    /// `\0havn\0correct horse`, as AUTH PLAIN sends it.
    const LOGIN: &str = "AGhhdm4AY29ycmVjdCBob3JzZQ==";

    /// How the test's server behaves.
    #[derive(Clone, Copy, Default, PartialEq)]
    struct Manner {
        no_starttls: bool,
        no_login: bool,
        /// Which address it refuses, and in which words.
        refuses: Option<(&'static str, &'static str)>,
        refuses_the_message: bool,
        /// How long it looks at the message before it answers.
        ponders: Duration,
        /// Leaves when it is to take the message, or once it has it.
        breaks_off: bool,
        breaks_off_late: bool,
        silent: bool,
        /// Never answers QUIT.
        lingers: bool,
    }

    /// Speaks SMTP on `stream` until the client leaves, or asks for TLS.
    /// Writes down every line it hears.
    async fn speak<S: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut BufStream<S>,
        manner: Manner,
        encrypted: bool,
        greet: bool,
        heard: &mut Vec<String>,
    ) -> bool {
        let mut in_message = false;
        if greet {
            say(stream, "220 test ready").await;
        }
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return false;
            }
            let line = line.trim_end().to_owned();
            heard.push(line.clone());
            if in_message {
                if line == "." {
                    in_message = false;
                    tokio::time::sleep(manner.ponders).await;
                    if manner.breaks_off_late {
                        return false;
                    }
                    let answer = if manner.refuses_the_message {
                        "554 5.7.1 looks like spam"
                    } else {
                        "250 taken"
                    };
                    say(stream, answer).await;
                }
                continue;
            }
            let answer = match line.split([' ', ':']).next().unwrap_or_default() {
                "EHLO" if encrypted || manner.no_starttls => {
                    if manner.no_login {
                        "250 test"
                    } else {
                        "250-test\r\n250 AUTH PLAIN LOGIN"
                    }
                }
                "EHLO" => "250-test\r\n250 STARTTLS",
                "STARTTLS" => {
                    say(stream, "220 go on").await;
                    return true;
                }
                "AUTH" if line.ends_with(LOGIN) => "235 welcome",
                "AUTH" => "535 5.7.8 bad credentials",
                "RCPT" => match manner.refuses {
                    Some((address, words)) if line.contains(address) => words,
                    _ => "250 ok",
                },
                "DATA" if manner.breaks_off => return false,
                "DATA" => {
                    in_message = true;
                    "354 go on"
                }
                "QUIT" if manner.lingers => continue,
                "QUIT" => "221 bye",
                _ => "250 ok",
            };
            say(stream, answer).await;
        }
    }

    async fn say<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut BufStream<S>, answer: &str) {
        let _ = stream.write_all(format!("{answer}\r\n").as_bytes()).await;
        let _ = stream.flush().await;
    }

    /// A mail server in this process, for one connection.
    struct TestServer {
        account: MailAccount,
        trusted: Vec<Certificate>,
        /// Every line it heard, once the client is gone.
        heard: JoinHandle<Vec<String>>,
    }

    impl TestServer {
        async fn start(security: Security, manner: Manner) -> Self {
            // The first address of that name, which is also tried first:
            // Windows takes two seconds to refuse a connection.
            let listener = TcpListener::bind("localhost:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let CertifiedKey { cert, signing_key } =
                generate_simple_self_signed(["localhost".to_owned()]).unwrap();
            let key = PrivateKeyDer::Pkcs8(signing_key.serialize_der().into());
            let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
            let config = ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert.der().clone()], key)
                .unwrap();
            let acceptor = TlsAcceptor::from(Arc::new(config));
            let heard = tokio::spawn(async move {
                let mut heard = Vec::new();
                let (stream, _) = listener.accept().await.unwrap();
                if manner.silent {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
                let mut greet = true;
                let stream = if security == Security::Tls {
                    stream
                } else {
                    let mut plain = BufStream::new(stream);
                    if !speak(&mut plain, manner, false, true, &mut heard).await {
                        return heard;
                    }
                    greet = false;
                    plain.into_inner()
                };
                if let Ok(stream) = acceptor.accept(stream).await {
                    heard.push("(encrypted)".to_owned());
                    speak(&mut BufStream::new(stream), manner, true, greet, &mut heard).await;
                }
                heard
            });
            let user = if security == Security::Unencrypted {
                ""
            } else {
                "havn"
            };
            Self {
                account: MailAccount {
                    server: MailServer {
                        host: "localhost".to_owned(),
                        port,
                        security,
                        user: user.to_owned(),
                        from: "havn@example.com".to_owned(),
                    },
                    password: PASSWORD.to_owned(),
                },
                trusted: vec![Certificate::from_der(cert.der().to_vec()).unwrap()],
                heard,
            }
        }

        async fn send(&self) -> Result<(), Failure> {
            self.send_mail(&mail(), LIMITS).await
        }

        async fn send_mail(&self, mail: &Mail, limits: Limits) -> Result<(), Failure> {
            send(&self.account, mail, &self.trusted, limits).await
        }
    }

    const LIMITS: Limits = Limits {
        until_handed_over: Duration::from_secs(5),
        until_taken: Duration::from_secs(5),
    };

    fn mail() -> Mail {
        Mail {
            to: vec!["tora@example.com".to_owned()],
            id: "1797695880000.7".to_owned(),
            subject: "[prod] Critical: Tórshavn\r\nBcc: everyone@example.com".to_owned(),
            text: "It is down.\n.\nSince 15:52.".to_owned(),
            html: "<p>It is down.</p>".to_owned(),
        }
    }

    /// Why a message to a server of that manner does not arrive.
    async fn failure(security: Security, manner: Manner) -> Failure {
        let server = TestServer::start(security, manner).await;
        let failure = server.send().await.unwrap_err();
        let why = failure.why();
        assert!(!why.contains(PASSWORD) && !why.contains(LOGIN), "{why}");
        assert!(!why.ends_with('.'), "{why}");
        failure
    }

    fn channel(why: &str) -> Failure {
        Failure::Channel(why.to_owned())
    }

    #[tokio::test]
    async fn a_message_arrives_encrypted_either_way() {
        for security in [Security::StartTls, Security::Tls] {
            let server = TestServer::start(security, Manner::default()).await;
            server.send().await.unwrap();
            let heard = server.heard.await.unwrap();
            let at = |what: &str| heard.iter().position(|line| line.starts_with(what));
            let encrypted = at("(encrypted)").unwrap();
            assert!(encrypted < at("AUTH PLAIN").unwrap(), "{heard:#?}");
            assert!(encrypted < at("MAIL FROM:<havn@example.com>").unwrap());
            assert!(at("RCPT TO:<tora@example.com>").is_some());
            assert!(at("From: Havn <havn@example.com>").is_some(), "{heard:#?}");
            assert!(at("Message-ID: <1797695880000.7.havn@example.com>").is_some());
            assert!(at("Auto-Submitted: auto-generated").is_some());
            assert!(at("Content-Type: multipart/alternative").is_some());
            assert!(at("QUIT").is_some());
        }
    }

    #[tokio::test]
    async fn a_header_cannot_be_slipped_in_and_a_dot_does_not_end_the_message() {
        let server = TestServer::start(Security::Tls, Manner::default()).await;
        server.send().await.unwrap();
        let heard = server.heard.await.unwrap();
        assert!(
            !heard.iter().any(|line| line.starts_with("Bcc")),
            "{heard:#?}"
        );
        let readers = heard.iter().filter(|line| line.starts_with("RCPT"));
        assert_eq!(readers.count(), 1);
        assert!(heard.contains(&"..".to_owned()), "{heard:#?}");
        assert!(heard.contains(&"Since 15:52.".to_owned()));
    }

    #[tokio::test]
    async fn a_relay_of_ones_own_takes_it_without_a_login() {
        let manner = Manner {
            no_starttls: true,
            no_login: true,
            lingers: true,
            ..Manner::default()
        };
        let server = TestServer::start(Security::Unencrypted, manner).await;
        server.send().await.unwrap();
        server.heard.abort();
    }

    #[tokio::test]
    async fn a_wrong_password_and_every_refusal_say_what_the_server_said() {
        let mut server = TestServer::start(Security::StartTls, Manner::default()).await;
        server.account.password = "wrong".to_owned();
        assert_eq!(
            server.send().await.unwrap_err(),
            channel(
                "localhost did not accept the user and the password: 535 5.7.8 bad credentials"
            )
        );
        let manner = Manner {
            refuses_the_message: true,
            ..Manner::default()
        };
        assert_eq!(
            failure(Security::Tls, manner).await,
            channel("localhost did not take the message: 554 5.7.1 looks like spam")
        );
        let manner = Manner {
            no_login: true,
            ..Manner::default()
        };
        assert_eq!(
            failure(Security::Tls, manner).await,
            channel("localhost offers no way to log in with a password")
        );
        let manner = Manner {
            breaks_off: true,
            ..Manner::default()
        };
        assert_eq!(
            failure(Security::Tls, manner).await,
            channel("the connection to localhost broke off")
        );
    }

    #[tokio::test]
    async fn a_reader_the_server_refuses_is_named_and_the_others_get_it() {
        let gone = Manner {
            refuses: Some(("marin@", "550 5.1.1 no such user")),
            ..Manner::default()
        };
        let refusal = |why: &str| Err(Failure::Reader(why.to_owned()));
        let server = TestServer::start(Security::Tls, gone).await;
        let mut both = mail();
        both.to = vec![
            "marin@example.com".to_owned(),
            "nobody".to_owned(),
            "tora@example.com".to_owned(),
        ];
        assert_eq!(
            server.send_mail(&both, LIMITS).await,
            refusal(
                "nobody is not an address email can go to; localhost did not take it for marin@example.com: 550 5.1.1 no such user"
            )
        );
        let heard = server.heard.await.unwrap();
        assert!(heard.contains(&"RCPT TO:<tora@example.com>".to_owned()));
        assert!(heard.contains(&"Since 15:52.".to_owned()), "{heard:#?}");

        // With nobody left there is nothing to hand over.
        let server = TestServer::start(Security::Tls, gone).await;
        both.to.truncate(1);
        assert_eq!(
            server.send_mail(&both, LIMITS).await,
            refusal("localhost did not take it for marin@example.com: 550 5.1.1 no such user")
        );
        let heard = server.heard.await.unwrap();
        assert!(!heard.contains(&"DATA".to_owned()), "{heard:#?}");
        assert!(heard.contains(&"QUIT".to_owned()), "{heard:#?}");
        both.to = vec!["mæri@example.com".to_owned()];
        let server = TestServer::start(Security::Tls, Manner::default()).await;
        assert_eq!(
            server.send_mail(&both, LIMITS).await,
            refusal(
                "localhost takes no address with letters beyond a to z, such as mæri@example.com"
            )
        );
    }

    #[tokio::test]
    async fn a_server_that_passes_nothing_on_fails_for_everyone() {
        for words in [
            "554 5.7.1 <tora@example.com>: Relay access denied",
            "550 relay not permitted",
            "530 5.5.1 log in first",
            "421 4.3.2 closing",
        ] {
            let manner = Manner {
                refuses: Some(("tora@", words)),
                ..Manner::default()
            };
            assert_eq!(
                failure(Security::Tls, manner).await,
                channel(&format!("localhost did not take the message: {words}"))
            );
        }
    }

    #[tokio::test]
    async fn a_server_may_look_at_the_message_for_longer_than_it_may_be_silent() {
        let manner = Manner {
            ponders: Duration::from_secs(4),
            ..Manner::default()
        };
        let limits = |until_taken| Limits {
            until_handed_over: Duration::from_secs(3),
            until_taken: Duration::from_secs(until_taken),
        };
        let server = TestServer::start(Security::Unencrypted, manner).await;
        server.send_mail(&mail(), limits(9)).await.unwrap();

        // It has the message, so nobody says that it did not arrive.
        let server = TestServer::start(Security::Unencrypted, manner).await;
        assert_eq!(
            server.send_mail(&mail(), limits(1)).await.unwrap_err(),
            Failure::Unsure(
                "localhost has the message and did not say within 1 seconds whether it takes it, so it may have arrived"
                    .to_owned()
            )
        );
        let manner = Manner {
            breaks_off_late: true,
            ..Manner::default()
        };
        assert_eq!(
            failure(Security::Tls, manner).await,
            Failure::Unsure(
                "the connection to localhost broke off before it said whether it takes the message, so it may have arrived"
                    .to_owned()
            )
        );
    }

    #[tokio::test]
    async fn without_encryption_nothing_is_said_to_the_server() {
        let manner = Manner {
            no_starttls: true,
            ..Manner::default()
        };
        let server = TestServer::start(Security::StartTls, manner).await;
        let failure = server.send().await.unwrap_err();
        assert!(
            failure
                .why()
                .starts_with("localhost does not offer STARTTLS"),
            "{failure:?}"
        );
        let heard = server.heard.await.unwrap();
        assert!(
            heard.iter().all(|line| line.starts_with("EHLO")),
            "{heard:#?}"
        );

        // Nor to one whose certificate nobody vouches for.
        let mut server = TestServer::start(Security::StartTls, Manner::default()).await;
        server.trusted.clear();
        let failure = server.send().await.unwrap_err();
        assert!(
            failure
                .why()
                .starts_with("no encrypted connection to localhost came about: "),
            "{failure:?}"
        );
        let heard = server.heard.await.unwrap();
        assert!(
            !heard.iter().any(|line| line.starts_with("AUTH")),
            "{heard:#?}"
        );
    }

    #[tokio::test]
    async fn a_server_that_is_slow_or_down_is_given_up_on() {
        let manner = Manner {
            silent: true,
            ..Manner::default()
        };
        let server = TestServer::start(Security::StartTls, manner).await;
        let limits = Limits {
            until_handed_over: Duration::from_millis(1_100),
            ..LIMITS
        };
        assert_eq!(
            server.send_mail(&mail(), limits).await.unwrap_err(),
            channel("localhost did not answer within 1 seconds")
        );
        server.heard.abort();

        // Nothing listens on a port that was just let go.
        let mut account = server.account.clone();
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
        account.server.port = free.local_addr().unwrap().port();
        drop(free);
        let limits = Limits {
            until_handed_over: Duration::from_secs(9),
            ..LIMITS
        };
        let failure = send(&account, &mail(), &[], limits).await.unwrap_err();
        let why = failure.why();
        assert!(
            why.starts_with("localhost could not be reached on port"),
            "{why}"
        );
        assert!(!why.contains("os error") && !why.ends_with('.'), "{why}");
    }
}
