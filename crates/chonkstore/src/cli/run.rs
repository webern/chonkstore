//! What each command runs: the functions of the library, with their reports printed.

use std::path::Path;
use std::{env, fs, process};

use chonkstore::{
    ErrorKind, GitRecords, ListingCache, LocalStore, Locations, Progress, Result, Store,
    StoreAddress, Workspace, backup, check, copy_into_directory, copy_store, drop_fetched, fetch,
    ls, open, open_address, publish, repo_root, status,
};

use super::{Args, Command};

/// Runs the command `args` names, in the repository the current directory is in.
///
/// # Errors
///
/// Fails as the command does. A command that did part of its work, such as a fetch that could not
/// download every file, prints its report and then fails.
pub(crate) fn run(args: &Args) -> Result<()> {
    if let Command::Copy { from, to, staging } = &args.command {
        // A copy is between two stores, and does not need a repository.
        return copy(from, to, staging.as_deref());
    }
    let locations = Locations::new(&args.lock_dir, &args.tree_dir)?;
    let repo = repo_root()?;
    let records = GitRecords::new(&repo, &locations);
    let open_store = || -> Result<(Box<dyn Store>, ListingCache)> {
        let store = open(&repo, &locations)?;
        let cache = ListingCache::from_env(store.as_ref())?;
        Ok((store, cache))
    };
    let (store, cache) = match &args.command {
        Command::Ls { path, rev } => {
            // Listing the lock files does not need a store, so it is opened only when a listing
            // is to be read.
            let listed = ls(
                &records,
                &locations,
                path.as_deref(),
                rev.as_deref(),
                open_store,
            )?;
            print!("{listed}");
            return Ok(());
        }
        Command::Check {
            store: Some(directory),
            ..
        } => directory_store(directory)?,
        _ => open_store()?,
    };
    let workspace = Workspace {
        repo: &repo,
        locations: &locations,
        records: &records,
        store: store.as_ref(),
        cache: &cache,
    };
    with_store(&workspace, &args.command)
}

/// The store in `directory`, which `check --store` names, and its listing cache.
fn directory_store(directory: &Path) -> Result<(Box<dyn Store>, ListingCache)> {
    if !directory.is_dir() {
        let message = format!(
            "--store {} is not a directory. It names a directory laid out as the store is, such \
             as a backup",
            directory.display()
        );
        return Err(chonkstore::Error::new(ErrorKind::InvalidInput, message));
    }
    let store = LocalStore::new(directory);
    let cache = ListingCache::from_env(&store)?;
    Ok((Box::new(store), cache))
}

/// Copies the store `from` names into the one `to` names, and prints what it did. Each names a
/// directory or the address of a bucket.
///
/// A copy into a directory goes straight into it. A copy into a bucket goes through a staging
/// directory, which is made in `staging`, or in the system temp directory without it, and is
/// removed at the end.
fn copy(from: &Path, to: &Path, staging: Option<&Path>) -> Result<()> {
    let mut progress = |progress: &Progress| println!("{progress}");
    let from = match StoreAddress::parse(from)? {
        StoreAddress::Directory(directory) if !directory.is_dir() => {
            let message = format!(
                "{} is not a directory. The store to copy from is a directory laid out as the \
                 store is, such as a backup, or the address of a bucket, such as gs://<bucket>",
                directory.display()
            );
            return Err(chonkstore::Error::new(ErrorKind::InvalidInput, message));
        }
        address => open_address(address)?,
    };
    let report = match StoreAddress::parse(to)? {
        StoreAddress::Directory(directory) => {
            copy_into_directory(from.as_ref(), &directory, &mut progress)?
        }
        bucket @ StoreAddress::Bucket(_) => {
            let to = open_address(bucket)?;
            let staging = staging
                .map_or_else(env::temp_dir, Path::to_path_buf)
                .join(format!("chonkstore-copy.{}", process::id()));
            let copied = copy_store(from.as_ref(), to.as_ref(), &staging, &mut progress);
            // The copy removes what it stages, so only the directory is left.
            let _ = fs::remove_dir_all(&staging);
            copied?
        }
    };
    print!("{report}");
    report.result()
}

/// Runs `command` in `workspace` and prints what it did. Progress is printed as it happens, a
/// line at a time.
fn with_store(workspace: &Workspace<'_>, command: &Command) -> Result<()> {
    let mut progress = |progress: &Progress| println!("{progress}");
    match command {
        Command::Ls { .. } | Command::Copy { .. } => Err(chonkstore::Error::new(
            ErrorKind::Bug,
            "`ls` and `copy` open their own stores",
        )),
        Command::Fetch { paths, rev } => {
            let report = fetch(workspace, paths, rev.as_deref(), &mut progress)?;
            print!("{report}");
            report.result()
        }
        Command::Status { path, rehash } => {
            print!("{}", status(workspace, path.as_deref(), *rehash)?);
            Ok(())
        }
        Command::Publish { path, rehash } => {
            let report = publish(workspace, path.as_deref(), *rehash, &mut progress)?;
            print!("{report}");
            Ok(())
        }
        Command::Drop { paths, force } => {
            print!("{}", drop_fetched(workspace, paths, *force)?);
            Ok(())
        }
        Command::Check { deep, .. } => {
            let report = check(workspace, *deep)?;
            print!("{report}");
            report.result()
        }
        Command::Backup { directory } => {
            let report = backup(workspace, directory, &mut progress)?;
            print!("{report}");
            report.result()
        }
    }
}
