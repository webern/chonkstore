//! The app as Google knows it: its client ID, and the address that the person is sent back to.

use percent_encoding::percent_decode_str;

use crate::error::{Error, ErrorKind, Result, error};
use crate::name::InvalidName;

/// What the client ID of an iPhone or iPad app ends with.
const SUFFIX: &str = ".apps.googleusercontent.com";

/// The ID that Google gave an app when it was registered, as an OAuth client of the type iOS:
/// `<name>.apps.googleusercontent.com`. It is not a secret.
#[derive(Debug)]
pub struct ClientId {
    /// The part before [`SUFFIX`], of lowercase letters, digits and `-`.
    name: String,
}

impl ClientId {
    /// Checks that `text` is a client ID, as the type describes one.
    ///
    /// # Errors
    ///
    /// When `text` is not a client ID. The error does not quote it, since it could be a secret put
    /// in the wrong place.
    pub fn new(text: &str) -> Result<Self, InvalidName> {
        let allowed = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-');
        text.strip_suffix(SUFFIX)
            .filter(|name| !name.is_empty() && name.bytes().all(allowed))
            .map(|name| Self {
                name: name.to_owned(),
            })
            .ok_or_else(|| {
                InvalidName::new(format!(
                    "the client ID is not one that Google gives an app, which ends with `{SUFFIX}`"
                ))
            })
    }

    /// The whole ID.
    pub(super) fn text(&self) -> String {
        format!("{}{SUFFIX}", self.name)
    }

    /// The URL scheme of the app's addresses: the ID's parts, last one first.
    pub(super) fn scheme(&self) -> String {
        format!("com.googleusercontent.apps.{}", self.name)
    }

    /// The address that Google sends the person back to. After the scheme there is one slash and not
    /// two.
    pub(super) fn redirect(&self) -> String {
        format!("{}:/oauth2redirect", self.scheme())
    }

    /// Reads the address that the person was sent back to.
    ///
    /// # Errors
    ///
    /// When it is not this app's address. The error does not quote it, since it can hold a code.
    pub(super) fn read(&self, redirect: &str) -> Result<Answer> {
        let query = redirect
            .strip_prefix(&self.redirect())
            .and_then(|rest| rest.strip_prefix('?'))
            .ok_or_else(|| error!(Failed, "this is not an address that Google's sign-in gives"))?;
        let query = query.split_once('#').map_or(query, |(query, _)| query);
        let value = |wanted: &str| {
            let mut fields = query.split('&').filter_map(|field| field.split_once('='));
            let (_, value) = fields.find(|(name, _)| *name == wanted)?;
            Some(percent_decode_str(value).decode_utf8().ok()?.into_owned())
        };
        let code = match (value("error").as_deref(), value("code")) {
            (None, Some(code)) => Ok(code),
            (Some("access_denied"), _) => Err(Error::new(
                ErrorKind::SignInNeeded,
                "the sign-in was not approved",
            )),
            _ => Err(error!(Failed, "Google did not sign the person in")),
        };
        Ok(Answer {
            state: value("state"),
            code,
        })
    }
}

/// What Google's sign-in page answered. It does not have a `Debug`, because the code is a secret.
pub(super) struct Answer {
    /// The `state` that the page was opened with.
    pub(super) state: Option<String>,
    /// What can be traded for tokens, once, or why the person is not signed in.
    pub(super) code: Result<String>,
}
