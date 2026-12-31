//! Signing in, with a server on this machine in the place of Google's. The tokens are made up.

use std::collections::BTreeMap;
use std::error::Error as _;
use std::io::Write;
use std::net::TcpListener;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use percent_encoding::percent_decode_str;

use super::{ClientId, Keep, SignIn, challenge};
use crate::error::{Error, ErrorKind, Result};
use crate::token::{TokenSource, Tokens};
use crate::transport::Form;
use crate::transport::https::test::{logged, read_request, server};

const CLIENT: &str = "123-abc.apps.googleusercontent.com";
const REDIRECT: &str = "com.googleusercontent.apps.123-abc:/oauth2redirect";

/// What Google answers a code with.
const BOTH_TOKENS: &str = r#"{"access_token": "made-up-access", "expires_in": 3599,
    "refresh_token": "made-up/refresh+", "token_type": "Bearer"}"#;

/// What Google answers a refresh token with.
const ACCESS_TOKEN: &str = r#"{"access_token": "made-up-access", "expires_in": 3599}"#;

/// What Google answers a refresh token with once it has expired or was withdrawn.
const EXPIRED: &str = r#"{"error": "invalid_grant", "error_description": "made-up"}"#;

/// Keeps the refresh token in memory. It fails to change it while `stuck`.
#[derive(Default)]
struct Memory {
    kept: Mutex<Option<String>>,
    stuck: Mutex<bool>,
}

impl Memory {
    fn change(&self, to: Option<String>) -> Result<()> {
        if *self.stuck.lock().unwrap() {
            return Err(Error::new(ErrorKind::Unavailable, "stuck"));
        }
        *self.kept.lock().unwrap() = to;
        Ok(())
    }
}

impl Keep for Memory {
    fn load(&self) -> Result<Option<String>> {
        Ok(self.kept.lock().unwrap().clone())
    }

    fn store(&self, secret: String) -> Result<()> {
        self.change(Some(secret))
    }

    fn forget(&self) -> Result<()> {
        self.change(None)
    }
}

type Requests = Receiver<(String, Vec<u8>)>;

/// An answer with this status and body.
fn answer(status: u16, body: &str) -> &'static str {
    format!("HTTP/1.1 {status} Made Up\r\nConnection: close\r\n\r\n{body}").leak()
}

/// A sign-in that has `kept`, and that asks the server at `address` for tokens.
fn sign_in_at(address: &str, kept: Option<&str>) -> SignIn<Memory> {
    let keep = Memory::default();
    keep.change(kept.map(str::to_owned)).unwrap();
    let client = ClientId::new(CLIENT).unwrap();
    SignIn::with_tokens_from(Form::over_plain_http(address), client, keep)
}

/// A sign-in that has `kept`, and whose requests are answered with `answers`.
fn sign_in(kept: Option<&str>, answers: &[&'static str]) -> (SignIn<Memory>, Requests) {
    let (address, requests) = server(answers);
    (sign_in_at(&address, kept), requests)
}

/// The names and values of a query or a form, in which every reserved character has to be escaped.
fn fields(text: &str) -> BTreeMap<String, String> {
    text.split('&')
        .map(|field| {
            let (name, value) = field.split_once('=').unwrap();
            let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~%".contains(&byte);
            assert!(value.bytes().all(plain), "{field}");
            let value = percent_decode_str(value).decode_utf8().unwrap();
            (name.to_owned(), value.into_owned())
        })
        .collect()
}

/// Begins a sign-in, and gives what Google's page is asked.
fn begin(sign_in: &SignIn<Memory>) -> BTreeMap<String, String> {
    let request = sign_in.begin().unwrap();
    assert_eq!(request.scheme, "com.googleusercontent.apps.123-abc");
    let (page, query) = request.address.split_once('?').unwrap();
    assert_eq!(page, "https://accounts.google.com/o/oauth2/v2/auth");
    fields(query)
}

/// Begins a sign-in, and gives the address that the person comes back to when they approve.
fn approved(sign_in: &SignIn<Memory>) -> String {
    let state = &begin(sign_in)["state"];
    format!("{REDIRECT}?state={state}&code=4%2Fmade-up&scope=made-up")
}

/// The form that was sent.
fn sent(requests: &Requests) -> BTreeMap<String, String> {
    let (_, body) = requests.recv().unwrap();
    fields(&String::from_utf8(body).unwrap())
}

fn expect(fields: &BTreeMap<String, String>, expected: &[(&str, &str)]) {
    let fields = fields.iter().map(|(name, value)| (&**name, &**value));
    assert_eq!(fields.collect::<Vec<_>>(), expected);
}

/// The example of RFC 7636, appendix B.
#[test]
fn the_challenge_of_a_verifier() {
    assert_eq!(
        challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn what_is_not_a_client_id() {
    for bad in [
        "",
        ".apps.googleusercontent.com",
        "123&abc.apps.googleusercontent.com",
        "made-up-secret",
    ] {
        let error = ClientId::new(bad).unwrap_err().to_string();
        assert!(!error.contains("made-up-secret"), "{error}");
    }
}

/// A person opens the page, approves, and is signed in. The answer to another sign-in does not
/// disturb this one, and its own is taken once.
#[test]
fn a_person_signs_in() {
    let (sign_in, requests) = sign_in(None, &[answer(200, BOTH_TOKENS)]);
    assert!(!sign_in.signed_in().unwrap());
    let other = approved(&sign_in);
    let asked = begin(&sign_in);
    let (state, hash) = (&asked["state"], &asked["code_challenge"]);
    expect(
        &asked,
        &[
            ("client_id", CLIENT),
            ("code_challenge", hash),
            ("code_challenge_method", "S256"),
            ("redirect_uri", REDIRECT),
            ("response_type", "code"),
            (
                "scope",
                "https://www.googleapis.com/auth/devstorage.read_write",
            ),
            ("state", state),
        ],
    );

    assert_eq!(
        sign_in.finish(&other).unwrap_err().kind(),
        ErrorKind::Failed
    );
    let redirect = format!("{REDIRECT}?state={state}&code=4%2Fmade-up#");
    sign_in.finish(&redirect).unwrap();
    assert!(sign_in.signed_in().unwrap());

    let form = sent(&requests);
    let verifier = &form["code_verifier"];
    assert_eq!(challenge(verifier), *hash);
    assert_eq!(verifier.len(), 43);
    expect(
        &form,
        &[
            ("client_id", CLIENT),
            ("code", "4/made-up"),
            ("code_verifier", verifier),
            ("grant_type", "authorization_code"),
            ("redirect_uri", REDIRECT),
        ],
    );
    let again = sign_in.finish(&redirect).unwrap_err();
    assert_eq!(again.kind(), ErrorKind::Failed);
}

/// What the person can come back with that is not an approval. No code is traded, and whoever was
/// signed in still is.
#[test]
fn an_answer_that_does_not_sign_in() {
    let (sign_in, requests) = sign_in(Some("made-up"), &[answer(200, BOTH_TOKENS)]);
    for (answer, kind) in [
        ("?error=access_denied", ErrorKind::SignInNeeded),
        ("?error=made-up&code=made-up", ErrorKind::Failed),
        ("?scope=made-up", ErrorKind::Failed),
        ("/more?code=made-up", ErrorKind::Failed),
    ] {
        let state = &begin(&sign_in)["state"];
        let redirect = format!("{REDIRECT}{answer}&state={state}");
        let error = sign_in.finish(&redirect).unwrap_err();
        assert_eq!(error.kind(), kind, "{answer}");
        assert!(!error.to_string().contains("made-up"), "{error}");
    }
    begin(&sign_in);
    let stateless = sign_in.finish(&format!("{REDIRECT}?code=made-up"));
    assert_eq!(stateless.unwrap_err().kind(), ErrorKind::Failed);
    assert!(requests.try_recv().is_err());
    assert!(sign_in.signed_in().unwrap());
}

/// The refresh token is traded for an access token each time one is asked for. When Google gives a
/// new refresh token too, that one is used from then on.
#[test]
fn a_token_is_refreshed() {
    let answers = [answer(200, BOTH_TOKENS), answer(200, ACCESS_TOKEN)];
    let (sign_in, requests) = sign_in(Some("made-up-first"), &answers);
    for refresh in ["made-up-first", "made-up/refresh+"] {
        let token = sign_in.token().unwrap();
        assert_eq!(token.secret, "made-up-access");
        assert_eq!(token.expires_in, Some(Duration::from_secs(3599)));
        expect(
            &sent(&requests),
            &[
                ("client_id", CLIENT),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
            ],
        );
    }
    assert_eq!(
        sign_in.keep.load().unwrap().as_deref(),
        Some("made-up/refresh+")
    );
}

/// Why there is no token, by what the caller can do about it. The person is signed out when Google
/// no longer accepts the refresh token, and not otherwise.
#[test]
fn a_token_that_cannot_be_had() {
    for (answer, expected) in [
        (answer(400, EXPIRED), ErrorKind::SignInNeeded),
        ("", ErrorKind::Unavailable),
        (answer(503, "<html>"), ErrorKind::Unavailable),
        (answer(401, "{\"error\": \"made-up\"}"), ErrorKind::Failed),
        (answer(200, "<html>"), ErrorKind::Failed),
    ] {
        let (sign_in, _requests) = sign_in(Some("made-up"), &[answer]);
        assert_eq!(sign_in.token().err().unwrap().kind(), expected, "{answer}");
        let signed_in = expected != ErrorKind::SignInNeeded;
        assert_eq!(sign_in.signed_in().unwrap(), signed_in, "{answer}");
        assert_eq!(sign_in.keep.load().unwrap().is_some(), signed_in);
    }
}

/// A sign-in whose refresh token was not given, or could not be kept, did not happen.
#[test]
fn a_sign_in_that_does_not_last() {
    let answers = [answer(200, ACCESS_TOKEN), answer(200, BOTH_TOKENS)];
    let (sign_in, _requests) = sign_in(None, &answers);
    for (stuck, kind) in [(false, ErrorKind::Failed), (true, ErrorKind::Unavailable)] {
        *sign_in.keep.stuck.lock().unwrap() = stuck;
        let error = sign_in.finish(&approved(&sign_in)).unwrap_err();
        assert_eq!(error.kind(), kind, "{error}");
        assert!(!sign_in.signed_in().unwrap());
    }
}

/// A bucket that shares the sign-in drops its access token when someone signs in, and when they sign
/// out, even if the refresh token could not be forgotten. A sign-in begun before then cannot be
/// finished, and a new one can.
#[test]
fn a_bucket_follows_who_is_signed_in() {
    for stuck in [false, true] {
        let answers = [
            answer(200, ACCESS_TOKEN),
            answer(200, BOTH_TOKENS),
            answer(200, r#"{"access_token": "made-up-second"}"#),
            answer(200, BOTH_TOKENS),
        ];
        let (sign_in, _requests) = sign_in(Some("made-up"), &answers);
        let sign_in = Arc::new(sign_in);
        let bucket = Tokens::new(Arc::clone(&sign_in));
        assert_eq!(bucket.current().unwrap(), "made-up-access");
        sign_in.finish(&approved(&sign_in)).unwrap();
        assert_eq!(bucket.current().unwrap(), "made-up-second");

        let begun = approved(&sign_in);
        *sign_in.keep.stuck.lock().unwrap() = stuck;
        assert_eq!(sign_in.sign_out().is_err(), stuck);
        let error = bucket.current().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::SignInNeeded);
        assert!(!sign_in.signed_in().unwrap());
        assert_eq!(
            sign_in.finish(&begun).unwrap_err().kind(),
            ErrorKind::Failed
        );

        *sign_in.keep.stuck.lock().unwrap() = false;
        sign_in.finish(&approved(&sign_in)).unwrap();
        assert!(sign_in.signed_in().unwrap());
    }
}

/// Signing out while Google is asked wins over what Google then answers, for a code and for a
/// refresh token.
#[test]
fn signing_out_while_google_is_asked() {
    for finishing in [true, false] {
        let google = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = google.local_addr().unwrap().to_string();
        let sign_in = sign_in_at(&address, Some("made-up"));
        let redirect = approved(&sign_in);
        let outcome = thread::scope(|scope| {
            let asking = scope.spawn(|| {
                if finishing {
                    sign_in.finish(&redirect)
                } else {
                    sign_in.token().map(drop)
                }
            });
            let (mut stream, _) = google.accept().unwrap();
            read_request(&stream);
            sign_in.sign_out().unwrap();
            let both = answer(200, BOTH_TOKENS);
            stream.write_all(both.as_bytes()).unwrap();
            drop(stream);
            asking.join().unwrap()
        });
        assert_eq!(outcome.unwrap_err().kind(), ErrorKind::SignInNeeded);
        assert!(sign_in.keep.load().unwrap().is_none());
    }
}

/// Everything that the error of `failed` shows: its text, its `Debug` and its source.
fn shown_by(failed: Result<()>) -> String {
    let error = failed.unwrap_err();
    format!("{error} {error:?} {:?}", error.source())
}

/// No secret is in an error or in the log, whatever the server says and wherever it repeats what it
/// was sent. The log is read at every level.
#[test]
fn secrets_are_not_shown() {
    // `ureq` would log what it sends and receives 16 bytes to a line, so a line of it has all of
    // `hidden-`. Every secret here is made of that word, but for the verifiers.
    const HIDDEN: &str = "hidden-hidden-hidden-";
    let answers = [
        answer(
            400,
            r#"{"error": "invalid_grant", "error_description": "hidden-hidden-hidden-"}"#,
        ),
        answer(400, r#"{"error": "hidden-hidden-hidden-"}"#),
        "HTTP/1.1 500 hidden-hidden-hidden-\r\nConnection: close\r\n\r\nhidden-hidden-hidden-",
        "HTTP/1.1 302 Found\r\nLocation: http://hidden-hidden-hidden-/\r\nConnection: close\r\n\r\n",
        "HTTP/1.1 307 Found\r\nLocation: hidden-hidden-hidden-:\r\nConnection: close\r\n\r\n",
        answer(200, HIDDEN),
        answer(200, r#"{"access_token": ["hidden-hidden-hidden-"]}"#),
        "HTTP/1.1 200 OK\r\nContent-Length: 99\r\nConnection: close\r\n\r\nhidden-hidden-hidden-",
        "hidden-hidden-hidden-\r\n\r\n",
    ];
    logged();
    let mut shown = Vec::new();
    let mut secrets = vec!["hidden-".to_owned()];
    for answer in answers {
        let (sign_in, requests) = sign_in(Some(HIDDEN), &[answer, answer]);
        let redirect = approved(&sign_in).replace("4%2Fmade-up", HIDDEN);
        shown.push(shown_by(sign_in.finish(&redirect)));
        shown.push(shown_by(sign_in.token().map(drop)));
        let form = sent(&requests);
        assert_eq!(form["code"], HIDDEN);
        // The start of the verifier, since `ureq` would break it across lines.
        secrets.push(form["code_verifier"].get(..8).unwrap().to_owned());
        assert_eq!(sent(&requests)["refresh_token"], HIDDEN);
    }
    let both = answer(
        200,
        r#"{"access_token": "hidden-hidden-hidden-", "refresh_token": "hidden-hidden-hidden-"}"#,
    );
    let (sign_in, _requests) = sign_in(None, &[both]);
    sign_in.finish(&approved(&sign_in)).unwrap();

    let logged = logged();
    // What `ureq` says at the debug level shows that the logger is in place.
    assert_ne!(logged.len(), 0);
    for line in shown.iter().chain(&logged) {
        let found = secrets.iter().find(|secret| line.contains(*secret));
        assert_eq!(found, None, "{line}");
    }
}
