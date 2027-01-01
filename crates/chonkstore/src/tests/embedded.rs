//! A program that has the library inside it under a command of its own: what it writes in a
//! worktree has its names, and the messages it gives name its command.

use std::fs;

use anyhow::{Context, Result};

use super::fixture::Fixture;
use crate::commands::{fetch, status};
use crate::model::{ChonkName, Locations, Names};

/// A fixture whose repository belongs to a program that is run as `ourtool chonk`, and that keeps
/// its lock files in `locks`.
fn ours() -> Result<Fixture> {
    let names = Names::new("ourtool chonk", "OURTOOL_STORE")?
        .with_state_dir(".ourtool")?
        .with_temp_suffix(".ourtool-part")?;
    let mut fixture = Fixture::new()?;
    fixture.relocate(Locations::new("locks", ".chonks")?.with_names(names))?;
    Ok(fixture)
}

#[test]
fn a_program_with_its_own_names_does_not_speak_of_chonkstore() -> Result<()> {
    let fixture = ours()?;
    let files: [(&str, &[u8]); 2] = [("album-a/p1.jpg", b"one"), ("album-b/meta.json", b"{}")];
    fixture.publish("photos", &["*"], &files)?;
    fixture.describe("photos", &["*"])?;
    let workspace = fixture.workspace();
    let fetch_all = || fetch(&workspace, &["photos"], None, &mut |_| {});

    // The records of the chonk tree are in the record directory of the program.
    fetch_all()?.result()?;
    let tree = fixture.tree();
    assert!(tree.root().join(".ourtool/photos.index").is_file());
    assert!(!tree.root().join(".chonkstore").exists());

    // Its temp files are not files of the chonk.
    fixture.write("photos/album-a/.p1.jpg.1-0.ourtool-part", "half")?;
    let unchanged = status(&workspace, None, false)?.to_string();
    assert_eq!(unchanged, "photos: no changes\n");

    // Each message names the command a person of this program types.
    let held = tree.lock()?;
    let locked = fetch_all().err().context("it fetched")?.to_string();
    assert!(
        locked.contains("another ourtool chonk (process "),
        "{locked}"
    );
    drop(held);

    fixture.publish("photos", &["*"], &[("album-b/meta.json", b"{\"b\": 2}")])?;
    let moved = status(&workspace, Some("photos/album-b"), false).err();
    let moved = moved.context("a moved lock line was surveyed")?.to_string();
    assert!(
        moved.contains("`ourtool chonk fetch photos/album-b`"),
        "{moved}"
    );
    for message in [locked, moved] {
        assert!(!message.to_lowercase().contains("chonkstore"), "{message}");
    }
    Ok(())
}

/// A local index whose first line is not the one this program writes, as a program of another
/// version leaves it, stops every command that reads it with a message that says what to do, and
/// is not written over. Doing what the message says gives a new index without a download.
#[test]
fn an_index_in_another_format_is_kept_and_the_error_says_how_to_replace_it() -> Result<()> {
    let fixture = ours()?;
    let files: [(&str, &[u8]); 2] = [("album-a/p1.jpg", b"one"), ("album-b/meta.json", b"{}")];
    fixture.publish("photos", &["*"], &files)?;
    fixture.describe("photos", &["*"])?;
    let workspace = fixture.workspace();
    let fetch_all = || -> Result<String> {
        let mut out = String::new();
        let report = fetch(&workspace, &["photos"], None, &mut |progress| {
            out.push_str(&progress.to_string());
        })?;
        report.result()?;
        Ok(out)
    };
    fetch_all()?;
    let index_path = fixture.tree().index_path(&ChonkName::new("photos")?);
    let written = fs::read_to_string(&index_path)?;
    let header = written.lines().next().context("the index is empty")?;

    let other = "# ourtool index 7: files, then bases\nfile album-a/p1.jpg\n";
    fs::write(&index_path, other)?;
    let expected = format!(
        "invalid input: .chonks/.ourtool/photos.index is not in the format this program reads: \
         its first line is \"# ourtool index 7: files, then bases\", and not {header:?}. A \
         program of another version may have fetched here. Delete \
         .chonks/.ourtool/photos.index, then fetch again what was fetched of the chonk, as \
         `ourtool chonk fetch photos` does for all of it. The fetch hashes the files that are \
         here, downloads only the ones that are missing, and leaves alone a file that differs \
         from the lock file"
    );
    let stopped = status(&workspace, None, false).err();
    assert_eq!(stopped.context("it was surveyed")?.to_string(), expected);
    let stopped = fetch(&workspace, &["photos"], None, &mut |_| {}).err();
    assert_eq!(stopped.context("it fetched")?.to_string(), expected);
    assert_eq!(fs::read_to_string(&index_path)?, other);

    // An index that has the first line and is damaged below it is not one to delete and forget:
    // the error names the line.
    fs::write(&index_path, format!("{written}more\n"))?;
    let damaged = status(&workspace, None, false).err();
    let damaged = damaged.context("it was surveyed")?.to_string();
    assert!(damaged.contains("photos.index: line "), "{damaged}");
    assert!(!damaged.contains("Delete"), "{damaged}");

    fs::remove_file(&index_path)?;
    assert_eq!(fetch_all()?, "fetching 0 files, 0 B (2 files already here)");
    assert_eq!(fs::read_to_string(&index_path)?, written);
    assert_eq!(
        status(&workspace, None, false)?.to_string(),
        "photos: no changes\n"
    );
    Ok(())
}
