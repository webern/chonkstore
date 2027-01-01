//! HTTPS sent from Rust, for a machine that cannot run `curl`.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::crypto::ring;
use ureq::config::ConfigBuilder;
use ureq::tls::TlsConfig;
use ureq::typestate::AgentScope;
use ureq::{Agent, RequestBuilder};

use super::{Action, Answer, Request, Transport};
use crate::error::{Error, ErrorKind, Result, error};

/// How long looking up the server's name may take, and then how long connecting to it may.
const TO_CONNECT: Duration = Duration::from_secs(15);

/// How long a connection may go without a byte moving before it is given up.
const STALLED: Duration = Duration::from_secs(30);

/// How long one try of a request may take in all, however steadily its bytes move. A request that is
/// sent a second time may take this long again.
const IN_ALL: Duration = Duration::from_secs(5 * 60);

/// Sends requests from Rust, without running another program.
///
/// It sends one request at a time and keeps the connection open for the next. It gives a request up
/// when the server cannot be reached, or when the connection stalls. A request whose connection was
/// lost, or could not be made, is sent once more. One that timed out is not, because it has had its
/// time.
///
/// It refuses a URL that is not `https`, because a request carries the access token. A redirect is
/// an answer like any other and is not followed.
///
/// The server's certificate is checked against root certificates that are compiled in. A request to
/// a server whose certificate is refused fails, and is not sent once more.
///
/// # Logging
///
/// `ureq` writes the bytes of each request to the `log` crate at the trace level, and the access
/// token is among them. So the cargo feature `https` has the `log` crate compile that level out.
/// This holds for the whole program: no crate in it can write a trace line through `log`. The lines
/// of the `tracing` crate are not affected.
pub struct Https {
    agent: Agent,
}

impl Default for Https {
    fn default() -> Self {
        Self {
            agent: config().https_only(true).build().new_agent(),
        }
    }
}

impl Transport for Https {
    fn send(&self, requests: &[Request]) -> Result<Vec<Result<Answer>>> {
        Ok(requests
            .iter()
            .map(|request| {
                self.once(request)
                    .or_else(|failure| match failure {
                        Failure::Unanswered(ref error @ ureq::Error::Io(_))
                            if !distrusts(error) =>
                        {
                            self.once(request)
                        }
                        failure => Err(failure),
                    })
                    .map_err(Error::from)
            })
            .collect())
    }
}

impl Https {
    /// Sends `request`, and gives how it was answered.
    fn once(&self, request: &Request) -> Result<Answer, Failure> {
        let url = &request.url;
        let answer = match &request.action {
            Action::Head => with_headers(self.agent.head(url), request).call(),
            Action::Get { .. } => with_headers(self.agent.get(url), request).call(),
            Action::Put { from } => {
                // A file gives its length, so the request has a `Content-Length`.
                let body = File::open(from).map_err(|error| Failure::file(from, &error))?;
                with_headers(self.agent.put(url), request).send(body)
            }
        }
        .map_err(Failure::Unanswered)?;
        let status = answer.status().as_u16();
        if let Action::Get { into } = &request.action {
            write_body(answer.into_body().into_reader(), into)?;
        }
        Ok(Answer::new(status))
    }
}

/// What every request is sent with, but for the rule that its URL is `https`.
pub(super) fn config() -> ConfigBuilder<AgentScope> {
    #[expect(
        deprecated,
        reason = "rustls deprecates ring for having no post-quantum key exchange, which is accepted \
                  here for now. What rustls favours, aws-lc, is a far larger build of C"
    )]
    let cryptography = ring::default_provider();
    let tls = TlsConfig::builder()
        .unversioned_rustls_crypto_provider(Arc::new(cryptography))
        .build();
    Agent::config_builder()
        .tls_config(tls)
        // The provider reads the status itself, whatever it is.
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_resolve(Some(TO_CONNECT))
        .timeout_connect(Some(TO_CONNECT))
        .timeout_per_read(Some(STALLED))
        .timeout_per_write(Some(STALLED))
        .timeout_per_call(Some(IN_ALL))
}

fn with_headers<B>(builder: RequestBuilder<B>, request: &Request) -> RequestBuilder<B> {
    request.headers.iter().fold(builder, |builder, header| {
        builder.header(header.name, &header.value)
    })
}

/// Writes all of `body` to the file `into`, replacing what is there.
fn write_body(body: impl io::Read, into: &Path) -> Result<(), Failure> {
    let on_disk = |error| Failure::file(into, &error);
    let mut file = File::create(into).map_err(on_disk)?;
    let mut body = BufReader::new(body);
    // `io::copy` would not say which side of the copy failed.
    loop {
        let bytes = body
            .fill_buf()
            .map_err(|error| Failure::Unanswered(error.into()))?;
        if bytes.is_empty() {
            return Ok(());
        }
        file.write_all(bytes).map_err(on_disk)?;
        let written = bytes.len();
        body.consume(written);
    }
}

/// Why a request does not have a status.
pub(super) enum Failure {
    /// The request was not sent, or its answer did not arrive whole.
    Unanswered(ureq::Error),
    /// A file on this machine could not be read or written, in words for a person.
    File(String),
}

impl Failure {
    fn file(path: &Path, error: &io::Error) -> Self {
        Self::File(format!("{}: {error}", path.display()))
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Unanswered(error) if distrusts(&error) => {
                error!(Failed, "the connection is not trusted: {error}")
            }
            Failure::Unanswered(error) => Error::new(
                kind_of(&error),
                format!("the request was not answered: {error}"),
            ),
            Failure::File(message) => error!(Failed, "{message}"),
        }
    }
}

/// Whether the network is why a request failed, and so whether it may work later.
pub(super) fn kind_of(error: &ureq::Error) -> ErrorKind {
    match error {
        _ if distrusts(error) => ErrorKind::Failed,
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::ConnectProxyFailed(_) => ErrorKind::Unavailable,
        _ => ErrorKind::Failed,
    }
}

/// Whether the connection ended because the server's certificate was refused.
///
/// Trying again at once does not mend that, and trying later seldom does: the server may not be the
/// one that was asked for, or the root certificates compiled in may be too old. It can pass, as on a
/// Wi-Fi network that wants a login page first, or once a wrong clock is set.
pub(super) fn distrusts(error: &ureq::Error) -> bool {
    let ureq::Error::Io(error) = error else {
        return false;
    };
    error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<rustls::Error>())
        .is_some_and(|cause| matches!(cause, rustls::Error::InvalidCertificate(_)))
}

#[cfg(test)]
pub(crate) mod test {
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::mpsc::{Receiver, channel};
    use std::sync::{Arc, Mutex, Once};
    use std::thread;

    use log::{LevelFilter, Log, Metadata, Record};
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    use rustls::sign::{CertifiedKey, Signer, SigningKey, SingleCertAndKey};
    use rustls::{ServerConfig, ServerConnection, SignatureAlgorithm, SignatureScheme, Stream};

    use super::{Https, config};
    use crate::error::{ErrorKind, Result};
    use crate::transport::{Action, Answer, Header, Request, Transport};

    /// A server on this machine that answers each connection with the next of `answers`, byte for
    /// byte, and closes it. An empty answer is a connection lost before the server said anything.
    ///
    /// It gives the server's address, and each request as it arrived: its head and its body.
    pub(crate) fn server(answers: &[&'static str]) -> (String, Receiver<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (heard, requests) = channel();
        let answers = answers.to_vec();
        thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = listener.accept().unwrap();
                heard.send(read_request(&stream)).unwrap();
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        (address, requests)
    }

    pub(crate) fn read_request(stream: &TcpStream) -> (String, Vec<u8>) {
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut head).unwrap(), 0, "{head}");
        }
        let length = head
            .to_lowercase()
            .split_once("content-length: ")
            .and_then(|(_, rest)| rest.lines().next()?.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        (head, body)
    }

    /// The transport as it is, but for sending to a server that does not have a certificate.
    fn over_plain_http() -> Https {
        Https {
            agent: config().proxy(None).build().new_agent(),
        }
    }

    fn request(url: String, action: Action) -> Request {
        Request {
            url,
            headers: vec![
                Header {
                    name: "Authorization",
                    value: "Bearer made-up".to_owned(),
                },
                Header {
                    name: "x-goog-hash",
                    value: "crc32c=4waSgw==".to_owned(),
                },
            ],
            action,
        }
    }

    fn get(url: String, into: &Path) -> Request {
        let into = into.to_owned();
        request(url, Action::Get { into })
    }

    fn only(sent: Result<Vec<Result<Answer>>>) -> Result<u16, ErrorKind> {
        let mut answers = sent.unwrap();
        assert_eq!(answers.len(), 1);
        let answer = answers.remove(0).map_err(|error| error.kind())?;
        Ok(answer.status)
    }

    /// Each action is the request it says it is, with the headers it was given, and every status is
    /// an answer. A redirect is not followed, and the file of a `GET` holds the body of an error too.
    #[test]
    fn a_batch_of_each_action() {
        let dir = tempfile::tempdir().unwrap();
        let (from, into) = (dir.path().join("from"), dir.path().join("into"));
        fs::write(&from, "a page").unwrap();
        fs::write(&into, "something longer that was there before").unwrap();
        let (address, requests) = server(&[
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 412 Precondition Failed\r\nContent-Length: 8\r\nConnection: close\r\n\r\n<Error/>",
            "HTTP/1.1 404 Not Found\r\nContent-Length: 8\r\nConnection: close\r\n\r\n<Error/>",
        ]);
        let url = format!("http://{address}/bucket/a%20page");

        let answers: Vec<_> = over_plain_http()
            .send(&[
                request(url.clone(), Action::Head),
                request(url.clone(), Action::Put { from }),
                get(url, &into),
            ])
            .unwrap()
            .into_iter()
            .map(|answer| answer.unwrap().status)
            .collect();
        assert_eq!(answers, [302, 412, 404]);
        assert_eq!(fs::read(&into).unwrap(), b"<Error/>");

        for (method, body) in [("HEAD", ""), ("PUT", "a page"), ("GET", "")] {
            let (head, sent) = requests.recv().unwrap();
            let head = head.to_lowercase();
            let first = format!("{} /bucket/a%20page http/1.1\r\n", method.to_lowercase());
            assert!(head.starts_with(&first), "{head}");
            assert!(head.contains("\r\nauthorization: bearer made-up\r\n"));
            assert!(head.contains("\r\nx-goog-hash: crc32c=4wasgw==\r\n"));
            assert_eq!(sent, body.as_bytes());
        }
    }

    /// A connection lost before the answer, or part way through it, is tried once more.
    #[test]
    fn a_lost_connection_is_tried_once_more() {
        const WHOLE: &str =
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nwhole";
        const PART: &str = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nwh";
        let dir = tempfile::tempdir().unwrap();
        let into = dir.path().join("into");
        for (answers, outcome) in [
            (["", WHOLE], Ok(200)),
            ([PART, WHOLE], Ok(200)),
            (["", PART], Err(ErrorKind::Unavailable)),
        ] {
            let (address, _requests) = server(&answers);
            let sent = over_plain_http().send(&[get(format!("http://{address}/x"), &into)]);
            assert_eq!(only(sent), outcome, "{answers:?}");
            if outcome.is_ok() {
                assert_eq!(fs::read(&into).unwrap(), b"whole");
            }
        }
    }

    /// Failures that have the network as their cause are told from those that do not.
    #[test]
    fn why_there_is_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        let into = dir.path().join("into");

        // A port that was free a moment ago, where nothing listens.
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        let refused = over_plain_http().send(&[get(format!("http://{address}/x"), &into)]);
        assert_eq!(only(refused), Err(ErrorKind::Unavailable));

        // The token does not go out unencrypted.
        let plain = Https::default().send(&[get(format!("http://{address}/x"), &into)]);
        assert_eq!(only(plain), Err(ErrorKind::Failed));

        let missing = dir.path().join("missing");
        let put = request(format!("http://{address}/x"), Action::Put { from: missing });
        assert_eq!(only(over_plain_http().send(&[put])), Err(ErrorKind::Failed));
    }

    /// A URL that is `https` is sent over TLS. The server here answers in plain text, which is not
    /// a TLS handshake.
    #[test]
    fn https_is_encrypted() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let heard = thread::spawn(move || {
            let mut first = [0; 1];
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream.read_exact(&mut first).unwrap();
                stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            }
            first
        });
        let https = Https {
            agent: config().https_only(true).proxy(None).build().new_agent(),
        };
        let sent = https.send(&[request(format!("https://{address}/x"), Action::Head)]);
        assert_eq!(only(sent), Err(ErrorKind::Unavailable));
        // 22 is the first byte of a TLS handshake.
        assert_eq!(heard.join().unwrap(), [22]);
    }

    /// A certificate for `127.0.0.1` that no root certificate vouches for, because it is signed with
    /// its own key. It ends in the year 2126. The key was not kept.
    const SELF_SIGNED: &[u8] = include_bytes!("self_signed.crt");

    /// Signs whatever it is asked to with bytes that are not a signature, so that the server does
    /// not need the certificate's key. A client that checks certificates refuses this one before it
    /// looks at the signature, and one that does not check them accepts the signature too.
    #[derive(Clone, Debug)]
    struct NoKey;

    impl SigningKey for NoKey {
        fn choose_scheme(&self, _offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
            Some(Box::new(self.clone()))
        }

        fn algorithm(&self) -> SignatureAlgorithm {
            SignatureAlgorithm::ECDSA
        }
    }

    impl Signer for NoKey {
        fn sign(&self, _message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
            Ok(b"not a signature".to_vec())
        }

        fn scheme(&self) -> SignatureScheme {
            SignatureScheme::ECDSA_NISTP256_SHA256
        }
    }

    /// A server whose certificate is not to be trusted is refused, and is not tried a second time.
    /// It would answer 200, so this fails if certificates are not checked.
    #[test]
    fn an_untrusted_certificate_is_refused_once() {
        let certificate = CertificateDer::from_pem_slice(SELF_SIGNED).unwrap();
        let certified = CertifiedKey::new(vec![certificate], Arc::new(NoKey));
        #[expect(deprecated, reason = "it is the provider that `config` uses")]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified)));
        let tls = Arc::new(tls);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (connected, connections) = channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                connected.send(()).unwrap();
                let mut stream = stream.unwrap();
                let mut server = ServerConnection::new(Arc::clone(&tls)).unwrap();
                let mut stream = Stream::new(&mut server, &mut stream);
                // The read fails when the client refuses the certificate and hangs up.
                if stream.read(&mut [0; 1024]).is_ok() {
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                        .unwrap();
                }
            }
        });

        let https = Https {
            agent: config().https_only(true).proxy(None).build().new_agent(),
        };
        let sent = https.send(&[request(format!("https://{address}/x"), Action::Head)]);
        let error = sent.unwrap().remove(0).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Failed);
        assert_eq!(
            error.to_string(),
            "the connection is not trusted: io: invalid peer certificate: UnknownIssuer"
        );
        assert_eq!(connections.try_iter().count(), 1);
    }

    /// Everything the `log` crate was given, at any level.
    struct Logged(Mutex<Vec<String>>);

    impl Log for Logged {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }

        fn log(&self, record: &Record<'_>) {
            self.0.lock().unwrap().push(record.args().to_string());
        }

        fn flush(&self) {}
    }

    /// What was logged since this was first called, at any level and by every test of the process.
    pub(crate) fn logged() -> Vec<String> {
        static LOGGED: Logged = Logged(Mutex::new(Vec::new()));
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            log::set_logger(&LOGGED).unwrap();
            log::set_max_level(LevelFilter::Trace);
        });
        LOGGED.0.lock().unwrap().clone()
    }

    /// The access token does not reach a logger, even one that takes every level.
    #[test]
    fn the_token_is_not_logged() {
        logged();
        let (address, requests) = server(&["HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n"]);
        let mut request = request(format!("http://{address}/x"), Action::Head);
        // `ureq` would log a request 16 bytes to a line, so a line of it has all of `secret-`.
        let token = "secret-".repeat(8);
        request.headers[0].value = format!("Bearer {token}");
        assert_eq!(only(over_plain_http().send(&[request])), Ok(200));
        assert!(requests.recv().unwrap().0.contains(&token));

        let logged = logged();
        // What `ureq` says at the debug level shows that the logger is in place.
        assert_ne!(logged.len(), 0);
        for line in &logged {
            assert!(!line.contains("secret-"), "{line}");
        }
    }
}
