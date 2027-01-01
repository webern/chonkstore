//! `curl` as the transport: the config it reads on standard input, and the line it writes for
//! each request.
//!
//! Everything here but the running of the program is a pure function of its input, so that what
//! is sent and how the answers are read are tested without a network.

use std::io::{self, Write as _};
use std::process::{Command, Stdio};
use std::thread;

use anyhow::{Context, anyhow};

use super::{Action, Answer, Request, Transport};
use crate::error::{Error, ErrorKind, Result, Traced, error};

/// What `--write-out` prints after each request: a tag, the place of the request in the batch,
/// its HTTP status, the exit code curl has for it, and the message curl has for that exit code,
/// which is last because it has spaces in it. The place is written into the format of each
/// request, so the lines can be matched to requests in whatever order the requests finish.
const WRITE_OUT_TAG: &str = "chonkstore-request";

/// Where curl writes a body nobody reads.
const NULL_DEVICE: &str = "/dev/null";

/// The exit codes curl gives for a request the network failed: a name that did not resolve (5
/// and 6), no connection (7), a partial body (18), a timeout (28), a failed TLS handshake (35),
/// an empty reply (52), and a connection lost while sending (55), receiving (56) or part way
/// through an HTTP/2 stream (92). The same request may work later.
const NETWORK_EXITS: [u32; 10] = [5, 6, 7, 18, 28, 35, 52, 55, 56, 92];

/// What every request is sent with.
///
/// A connection that stalls below 1000 bytes a second for a minute is given up, and then retried.
/// `retry-all-errors` retries every failure to get an answer, a reset connection say, and not
/// only a timeout, 408, 429 or 5xx. Without `--fail` an HTTP answer is not an error to curl, so a
/// 401, 403, 404 or 412 is never retried here; the provider reads those itself.
///
/// `globoff` makes curl send the brackets and braces of a URL as they are.
const EVERY_REQUEST: &str = "connect-timeout = 30\nspeed-limit = 1000\nspeed-time = 60\n\
                             retry = 3\nretry-all-errors\ngloboff\n";

/// The `curl` program on the `PATH`, for a Mac or a Linux machine.
///
/// It sends up to 50 requests at a time. A connection that stalls below 1000 bytes a second for a
/// minute is given up, and a request that was not answered is tried three more times.
pub struct Curl;

impl Transport for Curl {
    fn send(&self, requests: &[Request]) -> Result<Vec<Result<Answer>>> {
        let stdout = run(&config(requests))
            .map_err(|e| error!(Failed, source = e, "curl did not send the requests"))?;
        Ok(parse_answers(&stdout, requests.len())
            .into_iter()
            .map(Reported::judge)
            .collect())
    }
}

/// How one request ended, as `--write-out` reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Reported {
    /// The HTTP status, or 0 when no response came.
    status: u16,
    /// The exit code curl has for this request alone, 0 when the request itself worked, whatever
    /// its HTTP status.
    exit: u32,
    /// The message curl has for `exit`, empty when it is 0.
    message: String,
}

impl Reported {
    /// Reads one line that `--write-out` printed, and gives the place of its request in the batch
    /// with the answer. `None` for a line that is not one of those, such as a warning from curl.
    fn parse(line: &str) -> Option<(usize, Self)> {
        let mut fields = line.splitn(5, ' ');
        if fields.next() != Some(WRITE_OUT_TAG) {
            return None;
        }
        let place = fields.next()?.parse().ok()?;
        let status = fields.next()?.parse().ok()?;
        let exit = fields.next()?.parse().ok()?;
        let message = fields.next().unwrap_or_default().to_owned();
        Some((
            place,
            Self {
                status,
                exit,
                message,
            },
        ))
    }

    /// The status of `answer`, or why there is none: curl said nothing about the request, or
    /// failed to carry it out.
    fn judge(answer: Option<Self>) -> Result<Answer> {
        let Some(answer) = answer else {
            return Err(error!(Failed, "curl reported nothing for this transfer"));
        };
        if answer.exit == 0 {
            return Ok(Answer::new(answer.status));
        }
        let after = match answer.status {
            0 => String::new(),
            status => format!(" after HTTP {status}"),
        };
        let kind = if NETWORK_EXITS.contains(&answer.exit) {
            ErrorKind::Unavailable
        } else {
            ErrorKind::Failed
        };
        Err(Error::new(
            kind,
            format!(
                "curl failed with exit code {}{after}: {}",
                answer.exit, answer.message
            ),
        ))
    }
}

/// Runs curl with `config` on standard input and gives what it wrote to standard output.
///
/// `-q` must come first, and makes curl skip `~/.curlrc`, so that the curl settings of the person
/// do not change what is sent. The config, which holds the authorization of each request, is read
/// from standard input so that no secret is on a command line where other processes can see it.
/// Each request is judged by the line curl printed for it, so the exit status of curl is read
/// only when curl did not print a line for any request.
fn run(config: &str) -> Result<String, Traced> {
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--show-error",
            "--parallel",
            "--parallel-max",
            "50",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl, which sends the requests to the bucket; is it installed?")?;
    let stdin = child.stdin.take();
    // The config is written from another thread, so that curl filling its output pipe cannot
    // stall both sides.
    let output = thread::scope(|scope| {
        let writer = scope.spawn(move || match stdin {
            Some(mut stdin) => stdin.write_all(config.as_bytes()),
            None => Ok(()),
        });
        let output = child.wait_with_output();
        let written = writer.join().unwrap_or_else(|_| {
            Err(io::Error::other(
                "the thread writing the config for curl stopped",
            ))
        });
        output.and_then(|output| written.map(|()| output))
    })
    .context("running curl")?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !stdout.contains(WRITE_OUT_TAG) && !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(anyhow!(
            "curl failed before any transfer: {}",
            stderr.trim()
        ))?;
    }
    Ok(stdout)
}

/// The config for curl to send `requests`, one block per request, separated by `next`.
fn config(requests: &[Request]) -> String {
    let blocks: Vec<String> = requests
        .iter()
        .enumerate()
        .map(|(place, request)| block(place, request))
        .collect();
    blocks.join("next\n")
}

/// The block of curl's config for `request`, which is at `place` in its batch.
fn block(place: usize, request: &Request) -> String {
    let option = |name: &str, value: &str| format!("{name} = {}\n", quote(value));
    let mut text = option("url", &request.url);
    for header in &request.headers {
        text.push_str(&option(
            "header",
            &format!("{}: {}", header.name, header.value),
        ));
    }
    text.push_str(&option(
        "write-out",
        &format!("{WRITE_OUT_TAG} {place} %{{http_code}} %{{exitcode}} %{{errormsg}}\\n"),
    ));
    match &request.action {
        Action::Head => {
            text.push_str("head\n");
            text.push_str(&option("output", NULL_DEVICE));
        }
        Action::Get { into } => text.push_str(&option("output", &into.to_string_lossy())),
        Action::Put { from } => {
            text.push_str(&option("upload-file", &from.to_string_lossy()));
            text.push_str(&option("output", NULL_DEVICE));
        }
    }
    text.push_str(EVERY_REQUEST);
    text
}

/// Reads the line `--write-out` printed for each of `count` requests. A request with no line
/// gets `None`.
fn parse_answers(stdout: &str, count: usize) -> Vec<Option<Reported>> {
    let mut answers = vec![None; count];
    for (place, answer) in stdout.lines().filter_map(Reported::parse) {
        if let Some(slot) = answers.get_mut(place) {
            *slot = Some(answer);
        }
    }
    answers
}

/// A value for curl's config, in double quotes, with `\` and `"` escaped and line breaks written
/// as escapes so that a value cannot end its line.
fn quote(value: &str) -> String {
    let mut quoted = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod test {
    use std::path::PathBuf;

    use super::{Reported, config, parse_answers};
    use crate::error::ErrorKind;
    use crate::transport::{Action, Answer, Header, Request};

    fn request(url: &str, headers: &[(&'static str, &str)], action: Action) -> Request {
        Request {
            url: url.to_owned(),
            headers: headers
                .iter()
                .map(|(name, value)| Header {
                    name,
                    value: (*value).to_owned(),
                })
                .collect(),
            action,
        }
    }

    /// The whole config for a batch of each kind of request, written out by hand.
    #[test]
    fn a_batch_of_each_action() {
        let requests = [
            request(
                "https://h/b/o1",
                &[("Authorization", "Bearer tok")],
                Action::Get {
                    into: PathBuf::from("/t/a \"b\"\\c"),
                },
            ),
            request(
                "https://h/b/o2",
                &[
                    ("Authorization", "Bearer tok"),
                    ("x-goog-if-generation-match", "0"),
                    ("x-goog-hash", "crc32c=4waSgw=="),
                ],
                Action::Put {
                    from: PathBuf::from("/src/f"),
                },
            ),
            request(
                "https://h/b/o3",
                &[("Authorization", "Bearer tok")],
                Action::Head,
            ),
        ];
        let expected = r#"url = "https://h/b/o1"
header = "Authorization: Bearer tok"
write-out = "chonkstore-request 0 %{http_code} %{exitcode} %{errormsg}\\n"
output = "/t/a \"b\"\\c"
connect-timeout = 30
speed-limit = 1000
speed-time = 60
retry = 3
retry-all-errors
globoff
next
url = "https://h/b/o2"
header = "Authorization: Bearer tok"
header = "x-goog-if-generation-match: 0"
header = "x-goog-hash: crc32c=4waSgw=="
write-out = "chonkstore-request 1 %{http_code} %{exitcode} %{errormsg}\\n"
upload-file = "/src/f"
output = "/dev/null"
connect-timeout = 30
speed-limit = 1000
speed-time = 60
retry = 3
retry-all-errors
globoff
next
url = "https://h/b/o3"
header = "Authorization: Bearer tok"
write-out = "chonkstore-request 2 %{http_code} %{exitcode} %{errormsg}\\n"
head
output = "/dev/null"
connect-timeout = 30
speed-limit = 1000
speed-time = 60
retry = 3
retry-all-errors
globoff
"#;
        assert_eq!(config(&requests), expected);
    }

    #[test]
    fn answers_in_any_order() {
        let stdout = "chonkstore-request 2 412 0 \n\
                      curl: (6) Could not resolve host\n\
                      chonkstore-request 0 200 0 \n\
                      chonkstore-request 3 000 6 Could not resolve host: x\n\
                      chonkstore-request 9 200 0 \n\
                      chonkstore-request x 200 0 \n";
        assert_eq!(
            parse_answers(stdout, 5),
            [
                Some(answer(200, 0, "")),
                None,
                Some(answer(412, 0, "")),
                Some(answer(0, 6, "Could not resolve host: x")),
                None,
            ]
        );
    }

    fn answer(status: u16, exit: u32, message: &str) -> Reported {
        Reported {
            status,
            exit,
            message: message.to_owned(),
        }
    }

    /// Any HTTP status is an answer. A request curl could not carry out is an error, which says
    /// whether the network was why.
    #[test]
    fn what_answers_mean() {
        let judged = |answer: Option<Reported>| {
            Reported::judge(answer).map_err(|error| (error.kind(), error.to_string()))
        };
        assert_eq!(judged(Some(answer(412, 0, ""))), Ok(Answer::new(412)));
        assert_eq!(judged(Some(answer(500, 0, ""))), Ok(Answer::new(500)));
        assert_eq!(
            judged(None),
            Err((
                ErrorKind::Failed,
                "curl reported nothing for this transfer".to_owned()
            ))
        );
        assert_eq!(
            judged(Some(answer(0, 6, "Could not resolve host: x"))),
            Err((
                ErrorKind::Unavailable,
                "curl failed with exit code 6: Could not resolve host: x".to_owned()
            ))
        );
        assert_eq!(
            judged(Some(answer(200, 23, "Failure writing output"))),
            Err((
                ErrorKind::Failed,
                "curl failed with exit code 23 after HTTP 200: Failure writing output".to_owned()
            ))
        );
    }
}
