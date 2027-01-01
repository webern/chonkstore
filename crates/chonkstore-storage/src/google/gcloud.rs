//! The Google Cloud CLI as a source of access tokens.

use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, anyhow};
use tracing::debug;

use crate::error::{Error, Result, Traced, error};
use crate::token::{MARGIN, Token, TokenSource};

/// The token of the person signed in to the Google Cloud CLI on this machine, from
/// `gcloud auth print-access-token`. gcloud renews it from their sign-in without asking them
/// anything. It gives the token it has cached while that is still good, which can be part used,
/// so the tokeninfo endpoint of Google is asked how long it has left.
///
/// It runs `gcloud`, and `curl` for tokeninfo, so it is for a Mac or a Linux machine. Where
/// neither can be run, as in an app on a phone, another [`TokenSource`] is used.
pub struct Gcloud;

/// What to run to sign in, as error messages say it.
const SIGN_IN: &str = "gcloud auth login";

/// Where Google says what a token is good for and how long it has left.
const TOKENINFO: &str = "https://oauth2.googleapis.com/tokeninfo";

impl TokenSource for Gcloud {
    /// Every failure but one is [`ErrorKind::SignInNeeded`](crate::ErrorKind::SignInNeeded), and
    /// its text says what to run. The one is a `gcloud` that is installed and could not be
    /// started, which signing in does not mend.
    fn token(&self) -> Result<Token> {
        let secret = print_access_token()?;
        let expires_in = time_left(&secret);
        Ok(Token { secret, expires_in })
    }
}

/// The access token that `gcloud auth print-access-token` prints.
fn print_access_token() -> Result<String> {
    let output = Command::new("gcloud")
        .args(["auth", "print-access-token"])
        .output()
        .map_err(not_run)?;
    if !output.status.success() {
        return Err(error!(
            SignInNeeded,
            "`gcloud auth print-access-token` failed: {}\nRun `{SIGN_IN}` to sign in, and try \
             again",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    checked(String::from_utf8_lossy(&output.stdout).trim()).ok_or_else(|| {
        error!(
            SignInNeeded,
            "`gcloud auth print-access-token` did not print an access token. Run `{SIGN_IN}` to \
             sign in, and try again"
        )
    })
}

/// The error for a `gcloud` that could not be started.
fn not_run(cause: io::Error) -> Error {
    if cause.kind() == io::ErrorKind::NotFound {
        return error!(
            SignInNeeded,
            "reaching the bucket needs the Google Cloud CLI, gcloud, which is not on the PATH. \
             Install it, run `{SIGN_IN}` once, and try again"
        );
    }
    error!(Failed, source = cause, "gcloud could not be run")
}

/// How long the token `secret` has left, as tokeninfo says, or `None` when it does not say. The
/// token is then reused for [`MARGIN`] only.
fn time_left(secret: &str) -> Option<Duration> {
    let answer = ask_tokeninfo(secret)
        .inspect_err(|traced| {
            debug!(
                "tokeninfo failed, so the token is reused for {MARGIN:?}: {:#}",
                traced.error
            );
        })
        .ok()?;
    let left = expires_in(&answer);
    if left.is_none() {
        debug!("tokeninfo gave no expires_in; the token is reused for {MARGIN:?}");
    }
    left
}

/// The answer tokeninfo gives for `secret`, a JSON object.
///
/// The token goes in a form field that is sent with `POST`, in the config curl reads from
/// standard input, so it is never on a command line or in a URL. `secret` has been [`checked`],
/// so it does not need escaping inside the double quotes of the config.
fn ask_tokeninfo(secret: &str) -> Result<String, Traced> {
    let config = format!(
        "url = \"{TOKENINFO}\"\ndata-urlencode = \"access_token={secret}\"\nmax-time = 10\n"
    );
    let mut child = Command::new("curl")
        .args(["-q", "--silent", "--show-error", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl")?;
    // The config is far smaller than the buffer of a pipe, so writing it all before reading
    // cannot stall.
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(config.as_bytes())
            .context("writing the config for curl")?;
    }
    let output = child.wait_with_output().context("running curl")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("curl failed: {}", stderr.trim()).into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The longest a token from Google lasts.
const LONGEST: Duration = Duration::from_secs(60 * 60);

/// How long a token has left, from the answer `json` of tokeninfo, as in `"expires_in": "2637"`.
/// tokeninfo writes the number as a string; a bare number is read too. `None` when the answer does
/// not have that field, as when the token is not valid, or gives a value no token could have.
fn expires_in(json: &str) -> Option<Duration> {
    let after = json.split_once("\"expires_in\"")?.1.trim_start();
    let value = after.strip_prefix(':')?.trim_start();
    let digits = if let Some(quoted) = value.strip_prefix('"') {
        quoted.split_once('"')?.0
    } else {
        let end = value
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(value.len());
        let (digits, rest) = value.split_at(end);
        if !rest.trim_start().starts_with([',', '}']) {
            return None;
        }
        digits
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let left = Duration::from_secs(digits.parse().ok()?);
    (left <= LONGEST).then_some(left)
}

/// `token`, if it is one: not empty, and only printable ASCII that the config of curl can carry
/// inside double quotes without escaping.
fn checked(token: &str) -> Option<String> {
    let printable = token
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\');
    (!token.is_empty() && printable).then(|| token.to_owned())
}

#[cfg(test)]
mod test {
    use std::time::Duration;

    use super::{checked, expires_in};

    /// The answer of tokeninfo, as the real endpoint gives it, with the fields of the account
    /// left out.
    #[test]
    fn tokeninfo_answers() {
        let real = r#"{
  "scope": "email https://www.googleapis.com/auth/cloud-platform openid",
  "exp": "1797177574",
  "expires_in": "2495",
  "email_verified": "true",
  "access_type": "offline"
}"#;
        assert_eq!(expires_in(real), Some(Duration::from_secs(2495)));
        assert_eq!(
            expires_in(r#"{"expires_in": 3599}"#),
            Some(Duration::from_secs(3599))
        );
        for odd in [
            r#"{"error": "invalid_token", "error_description": "Invalid Value"}"#,
            r#"{"expires_in": "soon"}"#,
            r#"{"expires_in": "-5"}"#,
            r#"{"expires_in": "86400"}"#,
            r#"{"expires_in": 12x}"#,
            r#"{"expires_in": ""}"#,
            "",
            "<html>Bad Gateway</html>",
        ] {
            assert_eq!(expires_in(odd), None, "{odd}");
        }
    }

    #[test]
    fn tokens() {
        assert!(checked("made-up.token_1-x").is_some());
        for bad in ["", "two words", "quote\"", "back\\slash", "line\nbreak"] {
            assert!(checked(bad).is_none(), "{bad:?} was accepted");
        }
    }
}
