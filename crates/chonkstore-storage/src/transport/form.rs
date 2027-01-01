//! A form sent over HTTPS, whose answer is kept in memory.

use std::time::Duration;

use ureq::Agent;

use super::https::{Failure, config, distrusts, kind_of};
use crate::error::{Error, ErrorKind, Result, error};

/// How long a form may take in all, from looking up the server's name to the end of its answer.
const IN_ALL: Duration = Duration::from_secs(60);

/// The longest answer that is read, in bytes.
const LONGEST: u64 = 64 * 1024;

/// Posts forms to one address, for a form or an answer that holds secrets. Neither is written to a
/// file, and an error does not quote either.
///
/// A form is sent once, because one whose answer was lost may have arrived. Each has a connection of
/// its own, so that none is lost to an old connection that the server has closed.
pub(crate) struct Form {
    url: String,
    agent: Agent,
}

impl Form {
    /// Forms for the server at `url`. One that is not `https` is refused when a form is sent.
    pub(crate) fn to(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            agent: config()
                .https_only(true)
                .timeout_per_call(Some(IN_ALL))
                .max_idle_connections(0)
                .build()
                .new_agent(),
        }
    }

    /// Forms for a test's server on this machine, which does not have a certificate.
    #[cfg(test)]
    pub(crate) fn over_plain_http(address: &str) -> Self {
        Self {
            url: format!("http://{address}/token"),
            agent: config().proxy(None).build().new_agent(),
        }
    }

    /// Sends the form with these names and values, and gives the status and the body of the answer,
    /// whatever the status is. A redirect is not followed.
    ///
    /// # Errors
    ///
    /// When there is no answer, or not a whole one. The kind is [`ErrorKind::Unavailable`] when the
    /// network is why.
    pub(crate) fn post(&self, fields: &[(&str, &str)]) -> Result<(u16, Vec<u8>)> {
        let mut answer = self
            .agent
            .post(&self.url)
            .send_form(fields.iter().copied())
            .map_err(unanswered)?;
        let body = answer
            .body_mut()
            .with_config()
            .limit(LONGEST)
            .read_to_vec()
            .map_err(unanswered)?;
        Ok((answer.status().as_u16(), body))
    }
}

/// The error for a form that was not answered. An error about what the server said can quote the
/// server, so only one that comes from the connection is shown.
fn unanswered(error: ureq::Error) -> Error {
    if kind_of(&error) == ErrorKind::Unavailable || distrusts(&error) {
        return Failure::Unanswered(error).into();
    }
    error!(
        Failed,
        "the request could not be sent, or its answer could not be read"
    )
}

#[cfg(test)]
mod test {
    use super::super::https::test::server;
    use super::Form;
    use crate::error::ErrorKind;

    #[test]
    fn a_form_is_not_sent_unencrypted() {
        let (address, requests) = server(&["HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n"]);
        let form = Form::to(&format!("http://{address}/token"));
        let error = form.post(&[("code", "made-up")]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Failed);
        assert!(requests.try_recv().is_err());
    }
}
