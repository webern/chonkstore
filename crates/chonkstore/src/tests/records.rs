//! Records of the chonks that are not files in git: the commands run on an implementation of
//! [`Records`] that keeps the descriptions and the lock lines in memory, does not keep history,
//! and refuses a write whose lines someone else has changed.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use super::fixture::Fixture;
use crate::cache::ListingCache;
use crate::commands::{backup, check, fetch, ls, publish, status};
use crate::error::InContext;
use crate::model::{Change, ChonkName, CutPoint, Description, LockFile, LockLine, Sha256Hash};
use crate::records::{Exported, Records, Revision};
use crate::store::Store;
use crate::survey::Workspace;
use crate::{Error, ErrorKind};

/// The records of the chonks in memory, as a table in a database would hold them: a description
/// per chonk and a lock line per cut point, with no earlier states.
#[derive(Default)]
struct Memory {
    descriptions: BTreeMap<ChonkName, Description>,
    lines: RefCell<BTreeMap<ChonkName, LockFile>>,
    /// A lock line that someone else writes to `photos` just before the next write here is
    /// checked, as another writer to a shared database could.
    meanwhile: RefCell<Option<(CutPoint, LockLine)>>,
}

impl Memory {
    /// Records with the description of `photos`, cut at every top directory, and no lock lines.
    fn new() -> Result<Self> {
        let description = Description::parse("about = \"a\"\nsource = \"b\"\ncut = [\"*\"]\n")?;
        Ok(Self {
            descriptions: BTreeMap::from([(photos()?, description)]),
            ..Self::default()
        })
    }

    /// The lock line of `cut_point` of `photos`, if it has one.
    fn line(&self, cut_point: &str) -> Result<Option<LockLine>> {
        let lines = self.lines.borrow();
        let lock = lines.get(&photos()?);
        Ok(lock.and_then(|lock| lock.lines.get(&CutPoint::parse(cut_point).ok()?).copied()))
    }
}

impl Records for Memory {
    fn shown(&self) -> String {
        "the table".to_owned()
    }

    fn origin(&self, _at: Option<&Revision>) -> String {
        self.shown()
    }

    fn lines_shown(&self, chonk: &ChonkName) -> String {
        format!("lock lines of {chonk}")
    }

    fn description_shown(&self, chonk: &ChonkName) -> String {
        format!("the description of {chonk}")
    }

    fn chonks(&self, _at: Option<&Revision>) -> crate::Result<Vec<ChonkName>> {
        Ok(self.lines.borrow().keys().cloned().collect())
    }

    fn lines(&self, chonk: &ChonkName, _at: Option<&Revision>) -> crate::Result<Option<LockFile>> {
        Ok(self.lines.borrow().get(chonk).cloned())
    }

    fn described(&self) -> crate::Result<Vec<ChonkName>> {
        Ok(self.descriptions.keys().cloned().collect())
    }

    fn description(&self, chonk: &ChonkName) -> crate::Result<Option<Description>> {
        Ok(self.descriptions.get(chonk).cloned())
    }

    fn write(&self, chonk: &ChonkName, changes: &[Change]) -> crate::Result<()> {
        let mut all = self.lines.borrow_mut();
        let mut lock = all.get(chonk).cloned().unwrap_or_default();
        if let Some((cut_point, line)) = self.meanwhile.take() {
            lock.lines.insert(cut_point, line);
            all.insert(chonk.clone(), lock.clone());
        }
        lock.apply(changes).in_context(|| self.lines_shown(chonk))?;
        all.insert(chonk.clone(), lock);
        Ok(())
    }

    fn after_write(&self, _chonks: &[ChonkName]) -> Option<String> {
        None
    }

    fn state(&self) -> crate::Result<String> {
        Ok("table-v1".to_owned())
    }

    fn export(&self, into: &Path) -> crate::Result<Exported> {
        for (chonk, lock) in self.lines.borrow().iter() {
            fs::write(into.join(format!("{chonk}.lock")), lock.to_bytes())
                .map_err(|e| Error::new(ErrorKind::Unavailable, "exporting").with_source(e))?;
        }
        Ok(Exported {
            shown: self.shown(),
            warning: None,
        })
    }
}

fn photos() -> crate::Result<ChonkName> {
    ChonkName::new("photos")
}

/// A line that names a listing no store has, as someone else's publish would leave one.
fn someone_elses(cut_point: &str) -> Result<(CutPoint, LockLine)> {
    let line = LockLine {
        listing: Sha256Hash::of_bytes(cut_point.as_bytes()),
        bytes: 1,
        files: 1,
        changed: "2026-12-12".parse()?,
    };
    Ok((CutPoint::parse(cut_point)?, line))
}

/// The fixture with two files of `photos` in its chonk tree, and the workspace that keeps the
/// records of its chonks in `memory`.
fn workspace<'a>(fixture: &'a Fixture, memory: &'a Memory) -> Result<Workspace<'a>> {
    fixture.write("photos/album-a/p1.jpg", "page one")?;
    fixture.write("photos/album-b/meta.json", "{}")?;
    Ok(Workspace {
        records: memory,
        ..fixture.workspace()
    })
}

#[test]
fn the_commands_run_on_records_that_are_not_files() -> Result<()> {
    let (fixture, memory) = (Fixture::new()?, Memory::new()?);
    let workspace = workspace(&fixture, &memory)?;
    let new = status(&workspace, None, false)?.to_string();
    assert!(new.starts_with("photos (new): 2 added"), "{new}");

    let published = publish(&workspace, None, false, &mut |_| {})?;
    assert_eq!(published.rewritten, ["lock lines of photos"]);
    assert!(published.to_string().ends_with("\npublished\n"));
    assert!(memory.line("album-a")?.is_some());
    // Nothing of the records is in the lock directory of the repository.
    assert_eq!(fs::read_dir(fixture.repo.join("chonkstore"))?.count(), 0);
    let unchanged = status(&workspace, None, false)?.to_string();
    assert_eq!(unchanged, "photos: no changes\n");

    let list = |path: Option<&str>| -> crate::Result<String> {
        let open = || -> crate::Result<(Box<dyn Store>, ListingCache)> {
            Ok((Box::new(fixture.store.clone()), fixture.cache.clone()))
        };
        Ok(ls(&memory, &fixture.locations, path, None, open)?.to_string())
    };
    assert!(list(None)?.ends_with("2 cut points  photos\n"));
    assert_eq!(
        list(Some("photos/album-a/p1.jpg"))?,
        "       8 B  photos/album-a/p1.jpg\n"
    );
    let unknown = list(Some("drafts")).err().context("it listed drafts")?;
    assert!(
        unknown
            .to_string()
            .ends_with(": the table has no lock lines of drafts"),
        "{unknown}"
    );
    check(&workspace, true)?.result()?;

    fs::remove_dir_all(fixture.tree().root())?;
    fetch(&workspace, &["photos"], None, &mut |_| {})?.result()?;
    assert_eq!(fixture.read("photos/album-a/p1.jpg")?, "page one");

    // A backup holds the records as the files git would have kept them in.
    let directory = fixture.beside("backup");
    let report = backup(&workspace, &directory, &mut |_| {})?;
    report.result()?;
    let snapshot = report.snapshot.context("no snapshot")?;
    assert!(snapshot.to_string_lossy().ends_with("-table-v1"));
    let exported = LockFile::parse(&fs::read(snapshot.join("photos.lock"))?)?;
    assert_eq!(memory.lines(&photos()?, None)?, Some(exported));
    Ok(())
}

/// A publish changes only the lines it read. A line someone else changed in between refuses the
/// write, and a line of another cut point that someone else wrote does not.
#[test]
fn a_line_someone_else_changed_is_not_overwritten() -> Result<()> {
    let (fixture, memory) = (Fixture::new()?, Memory::new()?);
    let workspace = workspace(&fixture, &memory)?;
    let publish = || publish(&workspace, None, false, &mut |_| {});
    publish()?;

    fixture.write("photos/album-a/p2.jpg", "page two")?;
    let elsewhere = someone_elses("album-z")?;
    memory.meanwhile.replace(Some(elsewhere.clone()));
    publish()?;
    assert_eq!(memory.line("album-z")?, Some(elsewhere.1));
    assert_eq!(memory.line("album-a")?.map(|line| line.files), Some(2));

    fixture.write("photos/album-a/p3.jpg", "page three")?;
    let theirs = someone_elses("album-a")?;
    memory.meanwhile.replace(Some(theirs.clone()));
    let refused = publish().err().context("it overwrote the line")?;
    assert_eq!(refused.kind(), ErrorKind::Conflict);
    assert!(
        refused
            .to_string()
            .contains("lock lines of photos: someone else changed album-a"),
        "{refused}"
    );
    assert_eq!(memory.line("album-a")?, Some(theirs.1));

    // From here it is a chonk tree older than its lock lines, which a person is told how to mend.
    let stale = publish().err().context("it published a stale tree")?;
    assert_eq!(stale.kind(), ErrorKind::InvalidInput);
    assert!(
        stale
            .to_string()
            .contains("`chonkstore fetch photos/album-a`"),
        "{stale}"
    );
    Ok(())
}

#[test]
fn records_without_history_refuse_a_revision() -> Result<()> {
    let (fixture, memory) = (Fixture::new()?, Memory::new()?);
    let workspace = workspace(&fixture, &memory)?;
    publish(&workspace, None, false, &mut |_| {})?;

    let fetched = fetch(&workspace, &["photos"], Some("HEAD"), &mut |_| {});
    let refused = fetched.err().context("it fetched from a revision")?;
    assert_eq!(refused.kind(), ErrorKind::Unsupported);
    assert!(
        refused
            .to_string()
            .contains("the table does not keep the lock lines as they were"),
        "{refused}"
    );
    let never = || -> crate::Result<(Box<dyn Store>, ListingCache)> {
        Err(Error::new(ErrorKind::Bug, "the store was opened"))
    };
    let listed = ls(&memory, &fixture.locations, None, Some("HEAD"), never);
    assert_eq!(listed.err().map(|e| e.kind()), Some(ErrorKind::Unsupported));
    Ok(())
}
