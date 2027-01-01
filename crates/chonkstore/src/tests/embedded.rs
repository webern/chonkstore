//! A program that has the library inside it under a command of its own: what it writes in a
//! worktree has its names, and the messages it gives name its command.

use std::fs;

use anyhow::{Context, Result};

use super::fixture::Fixture;
use crate::commands::{fetch, status};
use crate::model::{Locations, Names};

/// A fixture whose repository belongs to a program that is run as `ourtool chonk`, and that keeps
/// its lock files in `locks`.
fn ours() -> Result<Fixture> {
    let names = Names::new("ourtool chonk", "OURTOOL_STORE")?
        .with_state_dir(".ourtool")?
        .with_temp_suffix(".ourtool-part")?;
    let mut fixture = Fixture::new()?;
    fixture.locations = Locations::new("locks", ".chonks")?.with_names(names);
    fs::create_dir_all(fixture.repo.join("locks"))?;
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
