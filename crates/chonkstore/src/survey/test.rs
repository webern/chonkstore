//! Surveys of a chonk tree against a local store, with no network.

use std::fs;

use anyhow::{Context, Result};

use super::{Survey, queries};
use crate::ErrorKind;
use crate::model::{ChonkName, ChonkPath, CutPoint, Query, Sha256Hash, Within};
use crate::store::Store;
use crate::tests::fixture::Fixture;

/// The files of the chonk `photos` that most tests publish.
const PHOTOS: [(&str, &[u8]); 4] = [
    ("album-a/meta.json", b"{}"),
    ("album-a/pages/p1.jpg", b"page one"),
    ("album-b/meta.json", b"{\"b\": 1}"),
    ("README.txt", b"read me"),
];

/// A survey of what `path` names in the repository of `fixture`.
fn survey(fixture: &Fixture, path: &str, rehash: bool) -> crate::Result<Survey> {
    let query = Query::parse(path, &fixture.locations)?
        .ok_or_else(|| crate::Error::new(ErrorKind::InvalidInput, "the path names no chonk"))?;
    Survey::new(&fixture.workspace(), &query, rehash)
}

fn paths(texts: &[&str]) -> Result<Vec<ChonkPath>> {
    Ok(texts
        .iter()
        .map(|text| ChonkPath::new(text))
        .collect::<crate::Result<_>>()?)
}

/// Does the part of a publish that a later survey sees: keeps the new listings in the cache,
/// writes the lock file, and records what was published in the local index.
fn carry_out(fixture: &Fixture, survey: &mut Survey) -> Result<()> {
    for listing in survey.new_listings() {
        fixture.cache.put(listing)?;
    }
    let lock = fixture.locations.lock_path(&survey.chonk);
    fs::write(fixture.repo.join(lock), survey.lock.to_bytes())?;
    let tree = fixture.tree();
    survey.record_published(&tree, fixture.store.identity());
    tree.save_index(&survey.chonk, &survey.index)?;
    Ok(())
}

/// A chonk with a description and files, and no lock file yet, is all new.
#[test]
fn a_new_chonk_is_surveyed_from_scratch() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    fixture.write("photos/album-a/meta.json", "{}")?;
    fixture.write("photos/album-a/copy.json", "{}")?;
    fixture.write("photos/album-a/.DS_Store", "ignored")?;
    fixture.write("photos/README.txt", "read me")?;
    assert_eq!(fixture.lock_bytes("photos")?, None);

    let survey = survey(&fixture, "photos", false)?;
    assert!(survey.is_new && survey.has_changes());
    assert_eq!(
        survey.added,
        paths(&["README.txt", "album-a/copy.json", "album-a/meta.json"])?
    );
    assert!(survey.changed.is_empty() && survey.deleted.is_empty());
    let cut_points: Vec<&CutPoint> = survey.lock.lines.keys().collect();
    assert_eq!(cut_points, [&CutPoint::Root, &CutPoint::parse("album-a")?]);
    assert_eq!(survey.new_listings().count(), 2);
    // Two files hold the same bytes, which are one object, and each file that was hashed has the
    // CRC-32C its upload needs.
    let objects: Vec<Sha256Hash> = survey.new_objects().into_keys().collect();
    let mut expected = vec![
        Sha256Hash::of_bytes(b"{}"),
        Sha256Hash::of_bytes(b"read me"),
    ];
    expected.sort();
    assert_eq!(objects, expected);
    assert!(survey.disk.values().all(|seen| seen.crc32c.is_some()));
    assert_eq!(survey.other_store, None);
    Ok(())
}

/// Files that were never fetched here stay in the chonk, and only what is on disk is compared.
#[test]
fn never_fetched_files_are_carried_over() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    let published = fixture.publish("photos", &["*"], &PHOTOS)?;
    assert_eq!(fixture.objects()?, 4);
    fixture.write("photos/album-a/meta.json", "{\"a\": 2}")?;
    fixture.write("photos/album-a/new.txt", "page one")?;

    let survey = survey(&fixture, "photos", false)?;
    assert!(!survey.is_new);
    assert_eq!(survey.old, published);
    assert_eq!(survey.old, fixture.lock("photos")?);
    assert_eq!(survey.changed, paths(&["album-a/meta.json"])?);
    assert_eq!(survey.added, paths(&["album-a/new.txt"])?);
    assert!(survey.deleted.is_empty(), "{:?}", survey.deleted);
    // The root is read because its files could be anywhere, and album-b because nothing here
    // falls in it is left alone.
    let involved: Vec<&CutPoint> = survey.involved.iter().collect();
    assert_eq!(involved, [&CutPoint::Root, &CutPoint::parse("album-a")?]);
    // The new file holds the bytes of a page the listing names, so only the changed file is an
    // object the store may lack.
    let objects: Vec<Sha256Hash> = survey.new_objects().into_keys().collect();
    assert_eq!(objects, [Sha256Hash::of_bytes(b"{\"a\": 2}")]);
    let album = survey.lock.lines.get(&CutPoint::parse("album-a")?);
    assert_eq!(album.map(|line| line.files), Some(3));
    Ok(())
}

/// Once a publish has recorded the files in the local index, a file deleted here is deleted from
/// the chonk, the files the index vouches for are not read, and a lock file that someone else
/// moved stops the survey.
#[test]
fn the_local_index_tells_deleted_from_never_fetched() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    fixture.write("photos/album-a/meta.json", "{}")?;
    fixture.write("photos/album-a/pages/p1.jpg", "page one")?;
    fixture.write("photos/album-b/meta.json", "{\"b\": 1}")?;
    let mut first = survey(&fixture, "photos", false)?;
    carry_out(&fixture, &mut first)?;

    let unchanged = survey(&fixture, "photos", false)?;
    assert!(!unchanged.has_changes());
    assert!(unchanged.new_objects().is_empty());
    assert!(unchanged.disk.values().all(|seen| seen.crc32c.is_none()));
    let rehashed = survey(&fixture, "photos", true)?;
    assert!(rehashed.disk.values().all(|seen| seen.crc32c.is_some()));
    assert!(!rehashed.has_changes());

    fs::remove_file(fixture.tree().root().join("photos/album-a/pages/p1.jpg"))?;
    let part = survey(&fixture, "photos/album-a", false)?;
    assert_eq!(part.deleted, paths(&["album-a/pages/p1.jpg"])?);
    assert_eq!(part.involved.len(), 1);
    assert!(part.added.is_empty() && part.changed.is_empty());

    // An index written with another store does not vouch for what this store has.
    let chonk = ChonkName::new("photos")?;
    let tree = fixture.tree();
    let mut index = tree.load_index(&chonk)?;
    index.store = Some("gs://another-bucket".to_owned());
    tree.save_index(&chonk, &index)?;
    let elsewhere = survey(&fixture, "photos/album-b", false)?;
    assert_eq!(
        elsewhere.other_store.as_deref(),
        Some("gs://another-bucket")
    );

    // Someone else publishes album-b, so its lock line no longer names what was fetched here.
    fixture.publish("photos", &["*"], &[("album-b/meta.json", b"{\"b\": 2}")])?;
    let error = survey(&fixture, "photos/album-b", false)
        .err()
        .context("a moved lock line was surveyed")?;
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    let message = error.to_string();
    assert!(
        message.contains("chonkstore fetch photos/album-b"),
        "{message}"
    );
    Ok(())
}

/// When the cuts of a description change, files move between cut points. That is refused for a
/// part of the chonk, and for the whole chonk it rewrites the lines without new objects.
#[test]
fn changed_cuts_regroup_only_the_whole_chonk() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &PHOTOS)?;
    fixture.describe("photos", &["*", "*/pages"])?;

    let error = survey(&fixture, "photos/album-a", false)
        .err()
        .context("a part was regrouped")?;
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    let message = error.to_string();
    assert!(
        message.contains(".chonks/photos/album-a/pages/p1.jpg moves from album-a to album-a/pages"),
        "{message}"
    );
    assert!(message.contains("chonkstore publish photos"), "{message}");

    let whole = survey(&fixture, "photos", false)?;
    let pages = CutPoint::parse("album-a/pages")?;
    assert!(whole.lock.lines.contains_key(&pages));
    assert!(whole.involved.contains(&CutPoint::parse("album-a")?));
    assert!(whole.new_objects().is_empty());
    assert_eq!(whole.new_listings().count(), 2);
    assert!(whole.added.is_empty() && whole.changed.is_empty() && whole.deleted.is_empty());
    assert!(whole.has_changes());
    Ok(())
}

/// Two cut points whose names differ only in case cannot both be fetched to a Mac.
#[test]
fn cut_points_that_differ_only_in_case_are_refused() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    fixture.publish("photos", &["*"], &[("Album/meta.json", b"{}")])?;
    fixture.write("photos/album/meta.json", "{}")?;
    let error = survey(&fixture, "photos/album", false).err();
    let message = error.context("both were accepted")?.to_string();
    assert!(message.contains("differ only in case"), "{message}");
    Ok(())
}

/// With no path, a command is about every chonk that has anything in the repository.
#[test]
fn queries_name_one_chonk_or_every_chonk() -> Result<()> {
    let fixture = Fixture::new()?;
    let whole = |name: &str| -> Result<Query> {
        Ok(Query {
            chonk: ChonkName::new(name)?,
            within: Within::Chonk,
        })
    };
    let queries = |path| queries(&fixture.repo, &fixture.locations, path);
    let before = queries(None)?;
    assert!(before.is_empty(), "{before:?}");

    fixture.describe("described", &[])?;
    fixture.publish("locked", &[], &[("a", b"a")])?;
    fixture.write("on-disk/a", "a")?;
    fixture.write(".chonkstore/indexed.index", "")?;
    // The settings file is in the lock directory, and is not the description of a chonk.
    let settings = fixture.repo.join("chonkstore/store.toml");
    fs::write(settings, "store = \"gs://example-bucket\"\n")?;
    assert_eq!(
        queries(None)?,
        [
            whole("described")?,
            whole("indexed")?,
            whole("locked")?,
            whole("on-disk")?
        ]
    );
    assert_eq!(queries(Some(".chonks/"))?.len(), 4);

    let one = queries(Some(".chonks/locked/a"))?;
    assert_eq!(one.len(), 1);
    assert_eq!(one.first().map(|query| query.within.as_str()), Some("a"));
    Ok(())
}
