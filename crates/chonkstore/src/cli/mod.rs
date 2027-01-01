//! The command line of the `chonkstore` program: its arguments, its help and what each command
//! runs.

mod help;
mod run;

use std::path::PathBuf;

use chonkstore::{DEFAULT_LOCK_DIR, DEFAULT_TREE_DIR};
use clap::{Parser, Subcommand, ValueEnum};
use tracing::level_filters::LevelFilter;

pub(crate) use run::run;

/// The heading, in the help, of the options that every command takes.
const HEADING: &str = "Options of every command";

/// The arguments of the `chonkstore` program.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    version,
    about = help::ABOUT,
    long_about = help::LONG_ABOUT,
    after_long_help = help::EXAMPLES
)]
pub(crate) struct Args {
    /// Log level: off, error, warn, info, debug or trace
    ///
    /// The least severe log messages to show, which go to stderr.
    #[arg(
        long,
        value_enum,
        value_name = "LEVEL",
        default_value_t,
        hide_possible_values = true,
        global = true,
        help_heading = HEADING
    )]
    pub(crate) log_level: LogLevel,

    /// Where the lock files are in the repository
    ///
    /// The directory of the lock files, the descriptions and store.toml, relative to the top of
    /// the repository. The environment variable `CHONKSTORE_LOCK_DIR` sets it too.
    #[arg(
        long,
        value_name = "DIR",
        env = "CHONKSTORE_LOCK_DIR",
        hide_env = true,
        default_value = DEFAULT_LOCK_DIR,
        global = true,
        help_heading = HEADING
    )]
    pub(crate) lock_dir: String,

    /// Where the chonk tree is in the repository
    ///
    /// The directory the files of each chonk are fetched into, relative to the top of the
    /// repository. The environment variable `CHONKSTORE_TREE_DIR` sets it too.
    #[arg(
        long,
        value_name = "DIR",
        env = "CHONKSTORE_TREE_DIR",
        hide_env = true,
        default_value = DEFAULT_TREE_DIR,
        global = true,
        help_heading = HEADING
    )]
    pub(crate) tree_dir: String,

    #[command(subcommand)]
    pub(crate) command: Command,
}

/// What the program is asked to do.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Command {
    /// List the store by real path, with sizes and file counts
    #[command(long_about = help::LS_LONG_ABOUT, after_long_help = help::LS_EXAMPLES)]
    Ls {
        /// A chonk, or a path in one, such as `photos/album-a`; every chonk if left out
        path: Option<String>,
        /// Read the lock files at this commit instead of the working tree
        #[arg(long)]
        rev: Option<String>,
    },
    /// Download parts of the store into the chonk tree
    #[command(long_about = help::FETCH_LONG_ABOUT, after_long_help = help::FETCH_EXAMPLES)]
    Fetch {
        /// A chonk, or a cut point, directory or file in one, such as `photos/album-a`
        #[arg(required = true)]
        paths: Vec<String>,
        /// Read the lock files at this commit instead of the working tree
        #[arg(long)]
        rev: Option<String>,
    },
    /// Show what differs between the chonk tree and the lock files
    #[command(long_about = help::STATUS_LONG_ABOUT, after_long_help = help::STATUS_EXAMPLES)]
    Status {
        /// A chonk, or a path in one; every chonk if left out. A path selects whole cut points.
        path: Option<String>,
        /// Hash every file, trusting no recorded size and time
        ///
        /// Without it, a file whose size and modification time are what the local index recorded
        /// when it was fetched or published is taken as unchanged, and is not read.
        #[arg(long)]
        rehash: bool,
    },
    /// Upload what changed in the chonk tree, then rewrite the lock files to name it
    #[command(long_about = help::PUBLISH_LONG_ABOUT, after_long_help = help::PUBLISH_EXAMPLES)]
    Publish {
        /// A chonk, or a path in one; every chonk if left out. A path selects whole cut points.
        path: Option<String>,
        /// Hash every file, trusting no recorded size and time
        ///
        /// Without it, a file whose size and modification time are what the local index recorded
        /// when it was fetched or published is taken as unchanged, and is not read.
        #[arg(long)]
        rehash: bool,
    },
    /// Remove fetched files from the chonk tree, to free disk space
    #[command(long_about = help::DROP_LONG_ABOUT, after_long_help = help::DROP_EXAMPLES)]
    Drop {
        /// A chonk, or a cut point, directory or file in one, such as `photos/album-a`
        #[arg(required = true)]
        paths: Vec<String>,
        /// Drop files with unpublished changes too, throwing the changes away
        #[arg(long)]
        force: bool,
    },
    /// Confirm that the store has every listing the lock files name
    #[command(long_about = help::CHECK_LONG_ABOUT, after_long_help = help::CHECK_EXAMPLES)]
    Check {
        /// Also confirm every object those listings name, by name and size
        #[arg(long)]
        deep: bool,
        /// Check this directory, such as a backup, instead of the store
        #[arg(long, value_name = "DIR")]
        store: Option<PathBuf>,
    },
    /// Make a directory a copy of the store, copying only what it lacks
    #[command(long_about = help::BACKUP_LONG_ABOUT, after_long_help = help::BACKUP_EXAMPLES)]
    Backup {
        /// Where the copy is, such as /mnt/backup. It is created if missing.
        directory: PathBuf,
    },
    /// Copy everything in one store into another, such as a backup into a bucket
    #[command(long_about = help::COPY_LONG_ABOUT, after_long_help = help::COPY_EXAMPLES)]
    Copy {
        /// The store to copy from: a directory, or the address of a bucket, as gs://<bucket>
        from: PathBuf,
        /// The store to copy into: a directory, or the address of a bucket, as gs://<bucket>
        to: PathBuf,
        /// Stage a copy into a bucket here, and not in the system temp directory
        ///
        /// A copy into a bucket downloads a batch into a directory it makes here, uploads it,
        /// and removes it. A batch is at most 500 objects and a gibibyte, unless one object alone
        /// is larger.
        #[arg(long, value_name = "DIR")]
        staging: Option<PathBuf>,
    },
}

/// How much to log. Each level includes the ones before it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, ValueEnum)]
pub(crate) enum LogLevel {
    /// Log nothing.
    Off,
    /// Failures.
    Error,
    /// Things that look wrong but do not stop the program.
    Warn,
    /// The main steps of the program.
    #[default]
    Info,
    /// Details that help to find a problem.
    Debug,
    /// Everything.
    Trace,
}

impl From<LogLevel> for LevelFilter {
    fn from(level: LogLevel) -> Self {
        match level {
            LogLevel::Off => Self::OFF,
            LogLevel::Error => Self::ERROR,
            LogLevel::Warn => Self::WARN,
            LogLevel::Info => Self::INFO,
            LogLevel::Debug => Self::DEBUG,
            LogLevel::Trace => Self::TRACE,
        }
    }
}

#[cfg(test)]
mod test {
    use std::path::PathBuf;

    use clap::error::ErrorKind;
    use clap::{CommandFactory, Parser};

    use super::{Args, Command, LogLevel};

    #[test]
    fn command_definition_is_valid() {
        Args::command().debug_assert();
    }

    /// Checks the help of `command`, which a person runs as `name`, and of every command below
    /// it, and adds how many were checked to `seen`.
    fn check_help(name: &str, mut command: clap::Command, seen: &mut usize) {
        *seen += 1;
        let about = command
            .get_about()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(!about.is_empty(), "`{name}` has no about line");
        assert!(
            !about.contains('\n'),
            "the about line of `{name}` is more than one line"
        );
        let short = command.render_help().to_string();
        let long_line = short.lines().find(|line| line.chars().count() > 100);
        assert_eq!(long_line, None, "`{name} -h` has a line over 100 columns");
        let help = command.render_long_help().to_string();
        assert!(
            help.contains("\nExamples:\n"),
            "`{name} --help` has no Examples section"
        );
        assert!(
            help.contains(name),
            "`{name} --help` has no example of `{name}`"
        );
        let below = command.get_subcommands();
        for sub in below.filter(|sub| sub.get_name() != "help") {
            check_help(&format!("{name} {}", sub.get_name()), sub.clone(), seen);
        }
    }

    /// The `--help` of every command, from `chonkstore` down, says what it is for in one line and
    /// ends in examples, because an agent new to chonkstore learns it from `--help`. Its `-h`
    /// fits in 100 columns.
    #[test]
    fn every_command_has_a_one_line_about_and_examples() {
        let mut seen = 0;
        check_help("chonkstore", Args::command(), &mut seen);
        assert_eq!(seen, 9);
    }

    #[test]
    fn the_defaults() {
        let args = Args::try_parse_from(["chonkstore", "status"]).expect("status takes no path");
        assert_eq!(args.log_level, LogLevel::Info);
        let expected = Command::Status {
            path: None,
            rehash: false,
        };
        assert_eq!(args.command, expected);
    }

    /// The options of the program are taken before the command and after it.
    #[test]
    fn global_options_go_on_either_side_of_the_command() {
        let before = [
            "chonkstore",
            "--lock-dir",
            "data/locks",
            "--tree-dir",
            "data/tree",
            "--log-level",
            "debug",
            "fetch",
            "photos/album-a",
            "photos/album-b",
            "--rev",
            "HEAD~3",
        ];
        let before = Args::try_parse_from(before).expect("the arguments are valid");
        assert_eq!(before.lock_dir, "data/locks");
        assert_eq!(before.tree_dir, "data/tree");
        assert_eq!(before.log_level, LogLevel::Debug);
        let expected = Command::Fetch {
            paths: vec!["photos/album-a".to_owned(), "photos/album-b".to_owned()],
            rev: Some("HEAD~3".to_owned()),
        };
        assert_eq!(before.command, expected);

        let after = ["chonkstore", "check", "--deep", "--lock-dir", "data/locks"];
        let after = Args::try_parse_from(after).expect("the arguments are valid");
        assert_eq!(after.lock_dir, "data/locks");
        let expected = Command::Check {
            deep: true,
            store: None,
        };
        assert_eq!(after.command, expected);
    }

    #[test]
    fn each_command_takes_its_arguments() {
        let parse = |words: &[&str]| {
            let words = [&["chonkstore"], words].concat();
            Args::try_parse_from(words).map(|args| args.command)
        };
        let expected = Command::Drop {
            paths: vec!["photos".to_owned()],
            force: true,
        };
        assert_eq!(parse(&["drop", "--force", "photos"]).ok(), Some(expected));
        let expected = Command::Backup {
            directory: PathBuf::from("/mnt/backup"),
        };
        assert_eq!(parse(&["backup", "/mnt/backup"]).ok(), Some(expected));
        let expected = Command::Publish {
            path: Some("photos".to_owned()),
            rehash: true,
        };
        assert_eq!(
            parse(&["publish", "photos", "--rehash"]).ok(),
            Some(expected)
        );
        let expected = Command::Ls {
            path: None,
            rev: Some("origin/main".to_owned()),
        };
        assert_eq!(parse(&["ls", "--rev", "origin/main"]).ok(), Some(expected));
        let expected = Command::Copy {
            from: PathBuf::from("/mnt/backup"),
            to: PathBuf::from("gs://example-bucket"),
            staging: Some(PathBuf::from("/mnt/scratch")),
        };
        let copy = ["copy", "/mnt/backup", "gs://example-bucket", "--staging"];
        let copy = [&copy[..], &["/mnt/scratch"]].concat();
        assert_eq!(parse(&copy).ok(), Some(expected));

        let kind = |words: &[&str]| parse(words).err().map(|error| error.kind());
        assert_eq!(kind(&["fetch"]), Some(ErrorKind::MissingRequiredArgument));
        assert_eq!(kind(&["drop"]), Some(ErrorKind::MissingRequiredArgument));
        let one_store = kind(&["copy", "/mnt/backup"]);
        assert_eq!(one_store, Some(ErrorKind::MissingRequiredArgument));
        assert_eq!(
            kind(&["status", "--log-level", "loud"]),
            Some(ErrorKind::InvalidValue)
        );
    }
}
