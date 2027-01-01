//! The `chonkstore` command: fetches and publishes the data the lock files name.

use std::error::Error;
use std::io::{self, IsTerminal};
use std::process::ExitCode;

use chonkstore::{Args, ErrorKind, LogLevel};
use clap::Parser;
use tracing::level_filters::LevelFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    init_logging(args.log_level);
    match run(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            print_error(&error, args.log_level);
            ExitCode::FAILURE
        }
    }
}

// Logs go to stderr so that stdout holds nothing but the program's output.
fn init_logging(level: LogLevel) {
    tracing_subscriber::fmt()
        .with_max_level(LevelFilter::from(level))
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .init();
}

#[expect(clippy::unused_async, reason = "TODO: await the real work here")]
async fn run(args: &Args) -> chonkstore::Result<()> {
    let total = sum(&args.numbers)?;
    println!("{total}");
    Ok(())
}

/// Adds up the whole numbers in `words`.
// TODO: placeholder that goes when the commands are written.
fn sum(words: &[String]) -> chonkstore::Result<i64> {
    let invalid = |message: String| chonkstore::Error::new(ErrorKind::InvalidInput, message);
    if words.is_empty() {
        return Err(invalid("there are no numbers to add".to_owned()));
    }
    let mut total: i64 = 0;
    for word in words {
        let number: i64 = word
            .parse()
            .map_err(|e| invalid(format!("'{word}' is not a whole number")).with_source(e))?;
        total = total
            .checked_add(number)
            .ok_or_else(|| invalid("the sum is too large".to_owned()))?;
    }
    Ok(total)
}

// At the debug and trace levels the error is printed a second time, with every field.
fn print_error(error: &chonkstore::Error, level: LogLevel) {
    eprintln!("error: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        eprintln!("  caused by: {cause}");
        source = cause.source();
    }
    eprintln!("  at {}", error.location());
    if matches!(level, LogLevel::Debug | LogLevel::Trace) {
        eprintln!("{error:#?}");
    }
}
