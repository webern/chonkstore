//! Signing a person in to Google from an app, as a source of access tokens.
//!
//! This is OAuth 2.0 for an app on a person's device. Such an app does not have a client secret,
//! because anyone could read it out of the app.
//!
//! 1. [`SignIn::begin`] gives the address of Google's sign-in page, with a random `state` and the
//!    hash of a random verifier in it. The app opens it in the system's web sign-in sheet.
//! 2. The person approves, and Google sends the sheet to the app's address, with a one-time code in
//!    it.
//! 3. [`SignIn::finish`] checks that `state` came back, and trades the code and the verifier for a
//!    refresh token, which a [`Keep`] stores.
//! 4. [`TokenSource::token`] trades the refresh token for an access token, which lasts an hour.
//!
//! RFC 8252 describes this for any app, and RFC 7636 the verifier, which it calls PKCE. The app's
//! address has the client ID, reversed, as its URL scheme, as Google's [guide for
//! iOS](https://developers.google.com/identity/sign-in/ios/start-integrating) asks.

mod client;

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;

pub use self::client::ClientId;
use crate::crc32c::base64;
use crate::error::{Error, ErrorKind, Result, error};
use crate::token::{Token, TokenSource};
use crate::transport::Form;

/// Google's sign-in page.
const PAGE: &str = "https://accounts.google.com/o/oauth2/v2/auth";

/// Where Google gives tokens for a code or for a refresh token.
const TOKENS: &str = "https://oauth2.googleapis.com/token";

/// What the person is asked to approve: reading and writing objects in Cloud Storage. It is the
/// least that lets an object be added. The roles of their account on the bucket still decide what
/// they can do there.
const SCOPE: &str = "https://www.googleapis.com/auth/devstorage.read_write";

/// What is escaped in a query: all but the characters that RFC 3986 leaves unreserved.
const RESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Somewhere to keep the refresh token between runs of the app, such as the Keychain of a phone.
///
/// A refresh token gives access to the person's account until it expires or they withdraw it, so it
/// belongs where the system keeps passwords. An error from here is shown to a person, and must not
/// have the token in its text.
///
/// These are called with locks held. One that calls the [`SignIn`], or a bucket that uses it, waits
/// forever.
pub trait Keep {
    /// The token that was last stored, or `None` when there is none or it was forgotten.
    ///
    /// # Errors
    ///
    /// When it cannot be read. That there is none is not an error.
    fn load(&self) -> Result<Option<String>>;

    /// Keeps `secret`, in place of the one kept before.
    ///
    /// # Errors
    ///
    /// When it was not kept.
    fn store(&self, secret: String) -> Result<()>;

    /// Forgets the token that is kept, if one is.
    ///
    /// # Errors
    ///
    /// When it may still be kept. That there was none is not an error.
    fn forget(&self) -> Result<()>;
}

/// What an app opens to have the person sign in.
pub struct SignInRequest {
    /// The address of Google's sign-in page, to be opened in the system's web sign-in sheet. Google
    /// refuses to show it in a web view inside the app.
    pub address: String,
    /// The URL scheme to wait for. When Google sends the sheet to an address with this scheme, the
    /// sheet closes and gives the app that address.
    pub scheme: String,
}

/// A person's Google sign-in, which gives access tokens for Cloud Storage.
///
/// # Secrets
///
/// The refresh token, the access tokens, the code and the verifier are secrets. None is in the text
/// of an error, and the types here that hold one do not have a `Debug`. What Google says when it
/// refuses is not quoted, because it can repeat what it was sent.
pub struct SignIn<K> {
    client: ClientId,
    keep: K,
    tokens: Form,
    /// Locked while `keep` is called, and never while Google is asked.
    now: Mutex<Now>,
}

/// How a sign-in stands.
#[derive(Default)]
struct Now {
    /// The sign-in that was last begun, until it is finished or the person signs out.
    begun: Option<Begun>,
    /// Whether the kept token is not to be used, although `keep` may have failed to forget it.
    signed_out: bool,
    /// What [`TokenSource::changes`] gives.
    changes: u64,
}

struct Begun {
    /// What Google has to give back, which shows that its answer belongs to this sign-in.
    state: String,
    /// What the code is traded with, which shows that the app that trades it is the one that opened
    /// the page. The page's address has only the verifier's hash.
    verifier: String,
}

impl<K: Keep> SignIn<K> {
    /// The sign-in of the app `client`, with its refresh token kept in `keep`. Nothing is asked of
    /// Google or of `keep` yet.
    pub fn new(client: ClientId, keep: K) -> Self {
        Self::with_tokens_from(Form::to(TOKENS), client, keep)
    }

    /// [`SignIn::new`] with the server that gives tokens at another address, which this module's
    /// tests use. The address is not a setting, since whoever chose it would be sent the secrets.
    fn with_tokens_from(tokens: Form, client: ClientId, keep: K) -> Self {
        Self {
            client,
            keep,
            tokens,
            now: Mutex::default(),
        }
    }

    /// Whether a refresh token is kept. Google is not asked, and may no longer accept it.
    ///
    /// # Errors
    ///
    /// When [`Keep::load`] fails.
    pub fn signed_in(&self) -> Result<bool> {
        Ok(self.kept(&self.now())?.is_some())
    }

    /// Begins a sign-in. It does not use the network. One that was begun earlier can then no longer
    /// be finished.
    ///
    /// # Errors
    ///
    /// When the system does not give random bytes.
    pub fn begin(&self) -> Result<SignInRequest> {
        let (state, verifier) = (random()?, random()?);
        let query = [
            ("client_id", &*self.client.text()),
            ("redirect_uri", &self.client.redirect()),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("code_challenge", &challenge(&verifier)),
            ("code_challenge_method", "S256"),
            ("state", &state),
        ]
        .map(|(name, value)| format!("{name}={}", utf8_percent_encode(value, RESERVED)))
        .join("&");
        self.now().begun = Some(Begun { state, verifier });
        Ok(SignInRequest {
            address: format!("{PAGE}?{query}"),
            scheme: self.client.scheme(),
        })
    }

    /// Finishes the sign-in that was last begun. `redirect` is the whole address that Google sent
    /// the person back to.
    ///
    /// A sign-in can be finished once, whatever comes of it. An address that belongs to another
    /// sign-in is refused, and leaves this one as it was.
    ///
    /// # Errors
    ///
    /// The kind is [`ErrorKind::SignInNeeded`] when the person did not approve, was too slow for
    /// Google, or signed out in the meantime. After any error in the trade,
    /// [`ErrorKind::Unavailable`] among them, the person has to begin again, because Google takes a
    /// code once.
    pub fn finish(&self, redirect: &str) -> Result<()> {
        let answer = self.client.read(redirect)?;
        let (begun, changes) = {
            let mut now = self.now();
            let begun = now
                .begun
                .take_if(|begun| answer.state.as_ref() == Some(&begun.state));
            (begun, now.changes)
        };
        let begun = begun.ok_or_else(|| {
            error!(
                Failed,
                "this is not the answer to the sign-in that was last begun"
            )
        })?;
        let given = self.ask(&[
            ("client_id", &self.client.text()),
            ("code", &answer.code?),
            ("code_verifier", &begun.verifier),
            ("grant_type", "authorization_code"),
            ("redirect_uri", &self.client.redirect()),
        ])?;
        let refresh = given.refresh.ok_or_else(|| {
            error!(
                Failed,
                "Google did not give a refresh token. Remove this app from the connections of your \
                 Google account, and sign in again"
            )
        })?;
        let mut now = self.now_if_still(changes)?;
        now.changes += 1;
        self.keep.store(refresh)?;
        now.signed_out = false;
        Ok(())
    }

    /// Signs the person out. The refresh token is forgotten, the bucket drops the access token it
    /// has, and a sign-in that was begun can no longer be finished. Google is not told, so the
    /// person's account still lists the app as approved.
    ///
    /// # Errors
    ///
    /// When [`Keep::forget`] fails. The person is signed out all the same, but the token may still be
    /// kept, and the next run of the app would then find it.
    pub fn sign_out(&self) -> Result<()> {
        let mut now = self.now();
        now.begun = None;
        now.signed_out = true;
        now.changes += 1;
        self.keep.forget()
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`SignIn::now`] once Google has answered, or an error when the person signed in or out since
    /// it was asked. `changes` is what [`Now::changes`] was then.
    fn now_if_still(&self, changes: u64) -> Result<MutexGuard<'_, Now>> {
        let now = self.now();
        if now.changes == changes {
            return Ok(now);
        }
        Err(Error::new(
            ErrorKind::SignInNeeded,
            "this sign-in was ended before Google answered",
        ))
    }

    /// The refresh token, when there is one to use.
    fn kept(&self, now: &Now) -> Result<Option<String>> {
        if now.signed_out {
            return Ok(None);
        }
        self.keep.load()
    }

    /// Sends a form to the server that gives tokens, and reads its answer.
    fn ask(&self, form: &[(&str, &str)]) -> Result<Given> {
        let (status, body) = self.tokens.post(form)?;
        // An error of the JSON reader can quote what it read, so it is dropped.
        let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
        let text = |name: &str| answer.get(name)?.as_str();
        match (status, text("error"), text("access_token")) {
            (200, _, Some(secret)) => Ok(Given {
                access: Token {
                    secret: secret.to_owned(),
                    expires_in: answer
                        .get("expires_in")
                        .and_then(Value::as_u64)
                        .map(Duration::from_secs),
                },
                refresh: text("refresh_token").map(str::to_owned),
            }),
            (_, Some("invalid_grant"), _) => Err(Error::new(
                ErrorKind::SignInNeeded,
                "Google no longer accepts this sign-in. Sign in again",
            )),
            (408 | 429 | 500..=599, ..) => Err(Error::new(
                ErrorKind::Unavailable,
                format!("Google's sign-in answered HTTP {status}"),
            )),
            _ => Err(error!(
                Failed,
                "Google did not give a token, and answered HTTP {status}"
            )),
        }
    }
}

impl<K: Keep> TokenSource for SignIn<K> {
    /// The kind of the error is [`ErrorKind::SignInNeeded`] when nobody is signed in, and when
    /// Google no longer accepts the refresh token, which is then forgotten.
    fn token(&self) -> Result<Token> {
        let (refresh, changes) = {
            let now = self.now();
            (self.kept(&now)?, now.changes)
        };
        let refresh = refresh
            .ok_or_else(|| Error::new(ErrorKind::SignInNeeded, "nobody is signed in to Google"))?;
        let given = self.ask(&[
            ("client_id", &self.client.text()),
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh),
        ]);
        let mut now = self.now_if_still(changes)?;
        match given {
            Ok(given) => {
                // RFC 6749, section 6: a new refresh token replaces the one it was given for.
                if let Some(refresh) = given.refresh {
                    self.keep.store(refresh)?;
                }
                Ok(given.access)
            }
            Err(error) => {
                if error.kind() == ErrorKind::SignInNeeded {
                    now.signed_out = true;
                    // The person has to sign in again whether or not this works, and that replaces
                    // the token.
                    let _ = self.keep.forget();
                }
                Err(error)
            }
        }
    }

    fn changes(&self) -> u64 {
        self.now().changes
    }
}

/// The tokens in an answer from Google.
struct Given {
    access: Token,
    /// Given for a code, and sometimes for an older refresh token.
    refresh: Option<String>,
}

/// 256 random bits, as 43 characters that a URL can hold. That is also the shortest verifier that
/// PKCE allows.
fn random() -> Result<String> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| error!(Failed, "the system did not give random bytes"))?;
    Ok(base64url(&bytes))
}

/// The PKCE challenge of `verifier`, by the method `S256`.
fn challenge(verifier: &str) -> String {
    base64url(digest(&SHA256, verifier.as_bytes()).as_ref())
}

/// Base64 as a URL can hold it: `-` and `_` in place of `+` and `/`, and no padding.
fn base64url(bytes: &[u8]) -> String {
    let text = base64(bytes).replace('+', "-").replace('/', "_");
    text.trim_end_matches('=').to_owned()
}

#[cfg(test)]
mod test;
