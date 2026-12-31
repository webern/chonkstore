//! What each command runs: the functions of the library, with their reports printed.

use std::path::Path;

use chonkstore::{
    ErrorKind, ListingCache, LocalStore, Locations, Progress, Result, Store, Workspace, backup,
    check, drop_fetched, fetch, ls, open, publish, repo_root, status,
};

use super::{Args, Command};

/// Runs the command `args` names, in the repository the current directory is in.
///
/// # Errors
///
/// Fails as the command does. A command that did part of its work, such as a fetch that could not
/// download every file, prints its report and then fails.
pub(crate) fn run(args: &Args) -> Result<()> {
    let locations = Locations::new(&args.lock_dir, &args.tree_dir)?;
    let repo = repo_root()?;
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
                &repo,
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

/// Runs `command` in `workspace` and prints what it did. Progress is printed as it happens, a
/// line at a time.
fn with_store(workspace: &Workspace<'_>, command: &Command) -> Result<()> {
    let mut progress = |progress: &Progress| println!("{progress}");
    match command {
        Command::Ls { .. } => Err(chonkstore::Error::new(
            ErrorKind::Bug,
            "`ls` opens its own store",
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
