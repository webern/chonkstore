//! Access tokens: where they come from, and how long one is kept.
//!
//! Some storage services take a short-lived secret, a bearer token, as the proof of who is
//! asking. A [`TokenSource`] is where such a token comes from, and a provider of such a service is
//! built from one. A service that signs each request with a key does not use these.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::error::{Result, error};

/// An access token, and how long it has left, when that is known.
///
/// The secret goes into an HTTP header, so it has to be printable ASCII with no spaces. A provider
/// refuses to use a token that is not, with an error of the kind
/// [`ErrorKind::Failed`](crate::ErrorKind::Failed).
pub struct Token {
    /// The token itself. It is a secret, which is why this type has no `Debug`.
    pub secret: String,
    /// How long the token has left from when it was given, as its issuer says. `None` when that
    /// could not be learned.
    pub expires_in: Option<Duration>,
}

/// Somewhere to get a short-lived access token for a storage service: a command-line tool that
/// the person has signed in to, as [`Gcloud`](crate::Gcloud) is, or a sign-in that an app shows.
///
/// A provider keeps the token it is given and asks for a new one five minutes before it expires,
/// or when the service refuses it. A source need not cache one, but should say how long the token
/// it gives has left, since it may not be new.
pub trait TokenSource {
    /// Gives a token that the service accepts now.
    ///
    /// # Errors
    ///
    /// When no token can be had. The kind of the error tells the caller of the bucket what to do,
    /// so a source gives [`ErrorKind::SignInNeeded`](crate::ErrorKind::SignInNeeded) when the
    /// person has to sign in, and [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) when
    /// the issuer could not be reached. Its text is shown to a person as it is.
    fn token(&self) -> Result<Token>;

    /// A number that differs once the tokens given earlier are not to be used any more, as when
    /// they belong to someone who has signed out. The provider then drops the token it keeps.
    ///
    /// A source that cannot tell leaves this at 0.
    fn changes(&self) -> u64 {
        0
    }
}

/// A shared source is one too, so that an app can sign the person out of a bucket that is in use.
impl<T: TokenSource + ?Sized> TokenSource for Arc<T> {
    fn token(&self) -> Result<Token> {
        (**self).token()
    }

    fn changes(&self) -> u64 {
        (**self).changes()
    }
}

/// A boxed source is one too, so that a caller can choose its source when it runs.
impl<T: TokenSource + ?Sized> TokenSource for Box<T> {
    fn token(&self) -> Result<Token> {
        (**self).token()
    }

    fn changes(&self) -> u64 {
        (**self).changes()
    }
}

/// How long before a token expires it is replaced, and also how long a token is reused when its
/// expiry is not known.
pub(crate) const MARGIN: Duration = Duration::from_secs(5 * 60);

/// The token from a [`TokenSource`], kept in memory and reused until [`MARGIN`] before it expires,
/// or until the service refuses it or [`TokenSource::changes`] changes.
///
/// A source can take a second to give a token, as a command-line tool does, longer than a small
/// download takes otherwise. So a token is reused across runs of requests, and a process asks
/// again only as its token nears its end. The token is never written to disk.
pub(crate) struct Tokens<T> {
    pub(crate) source: T,
    held: Mutex<Option<Held>>,
}

/// A token, and until when it is reused.
struct Held {
    secret: String,
    until: Instant,
    /// What [`TokenSource::changes`] was before the source was asked for the token.
    changes: u64,
}

impl<T: TokenSource> Tokens<T> {
    pub(crate) fn new(source: T) -> Self {
        Self {
            source,
            held: Mutex::new(None),
        }
    }

    /// The token held, until [`MARGIN`] before it expires, or else a new one from the source.
    pub(crate) fn current(&self) -> Result<String> {
        self.current_at(Instant::now())
    }

    /// A new token from the source, held in place of the old one, which the service refused.
    pub(crate) fn renewed(&self) -> Result<String> {
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.current()
    }

    /// [`Tokens::current`] as it would be at `now`.
    fn current_at(&self, now: Instant) -> Result<String> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let changes = self.source.changes();
        if let Some(held) = held.as_ref()
            && now < held.until
            && changes == held.changes
        {
            return Ok(held.secret.clone());
        }
        let token = self.source.token()?;
        if token.secret.is_empty() || !token.secret.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(error!(
                Failed,
                "the token source gave something that is not an access token"
            ));
        }
        let reuse = token
            .expires_in
            .map_or(MARGIN, |left| left.saturating_sub(MARGIN));
        // The clock cannot count to a moment too far off, and no real token lasts that long, so
        // its expiry is then taken as not known.
        let until = now
            .checked_add(reuse)
            .or_else(|| now.checked_add(MARGIN))
            .unwrap_or(now);
        *held = Some(Held {
            secret: token.secret.clone(),
            until,
            changes,
        });
        Ok(token.secret)
    }
}

#[cfg(test)]
mod test {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result};

    use super::{MARGIN, Token, TokenSource, Tokens};
    use crate::error::{self, ErrorKind};

    /// What a test says when the machine's clock, which starts when it boots, has not yet run for
    /// as long as the test steps back from a later moment.
    const TOO_EARLY: &str = "the moment is before the clock began";

    /// Gives `token-1`, `token-2` and so on, one more each time it is asked, each with `left`
    /// to live.
    struct Counter {
        given: Cell<u32>,
        left: Option<Duration>,
    }

    impl Counter {
        fn new(left: Option<Duration>) -> Self {
            Self {
                given: Cell::new(0),
                left,
            }
        }
    }

    impl TokenSource for Counter {
        fn token(&self) -> error::Result<Token> {
            self.given.set(self.given.get() + 1);
            Ok(Token {
                secret: format!("token-{}", self.given.get()),
                expires_in: self.left,
            })
        }
    }

    /// A token is reused until [`MARGIN`] before it expires, however much it had left when it was
    /// given, and replaced on demand.
    #[test]
    fn a_token_is_reused_until_near_its_end() -> Result<()> {
        let left = Duration::from_secs(2637);
        let tokens = Tokens::new(Counter::new(Some(left)));
        let start = Instant::now();
        let end = (start + left).checked_sub(MARGIN).context(TOO_EARLY)?;
        let almost = end.checked_sub(Duration::from_secs(1)).context(TOO_EARLY)?;
        assert_eq!(tokens.current_at(start)?, "token-1");
        assert_eq!(tokens.current_at(almost)?, "token-1");
        assert_eq!(tokens.current_at(end)?, "token-2");
        assert_eq!(tokens.renewed()?, "token-3");
        assert_eq!(tokens.current()?, "token-3");
        assert_eq!(tokens.source.given.get(), 3);
        Ok(())
    }

    /// A token whose expiry is not known is reused for [`MARGIN`] only, and so is one that says it
    /// lasts longer than the clock can count.
    #[test]
    fn a_token_of_unknown_age_is_reused_briefly() -> Result<()> {
        for left in [
            None,
            Some(Duration::from_secs(u64::MAX)),
            Some(Duration::MAX),
        ] {
            let tokens = Tokens::new(Counter::new(left));
            let start = Instant::now();
            assert_eq!(tokens.current_at(start)?, "token-1");
            let almost = (start + MARGIN)
                .checked_sub(Duration::from_secs(1))
                .context(TOO_EARLY)?;
            assert_eq!(tokens.current_at(almost)?, "token-1");
            assert_eq!(tokens.current_at(start + MARGIN)?, "token-2");
        }
        Ok(())
    }

    /// A source that gives text no header could carry is refused, and nothing is held.
    #[test]
    fn a_token_that_is_not_one_is_refused() {
        struct Odd;
        impl TokenSource for Odd {
            fn token(&self) -> error::Result<Token> {
                Ok(Token {
                    secret: "two\r\nlines".to_owned(),
                    expires_in: None,
                })
            }
        }
        let refused = Tokens::new(Odd).current();
        assert_eq!(
            refused.err().map(|error| error.kind()),
            Some(ErrorKind::Failed)
        );
    }
}
