//! A repository and a local store in a temp directory, for tests of what reads both.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chonkstore_storage::Crc32c;
use tempfile::TempDir;

use crate::cache::ListingCache;
use crate::model::{
    ChonkName, ChonkPath, CutPattern, Cuts, FileEntry, Key, Kind, Locations, LockFile, Prefix,
    Sha256Hash,
};
use crate::store::{LocalStore, Store, Upload};
use crate::survey::Workspace;
use crate::tree::ChonkTree;

/// A repository, a local store and a listing cache, each in its own directory of one temp
/// directory. The repository keeps its lock files and its chonk tree where [`Locations`] puts
/// them by default.
pub(crate) struct Fixture {
    /// The temp directory everything is in, which lives as long as the fixture.
    dir: TempDir,
    /// The top of the repository.
    pub(crate) repo: PathBuf,
    pub(crate) locations: Locations,
    pub(crate) store: LocalStore,
    /// The listing cache of `store`.
    pub(crate) cache: ListingCache,
}

impl Fixture {
    pub(crate) fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().join("repo");
        let locations = Locations::default();
        fs::create_dir_all(repo.join(locations.lock_dir()))?;
        let store = LocalStore::new(dir.path().join("store"));
        Ok(Self {
            cache: ListingCache::new(&dir.path().join("caches"), &store),
            store,
            locations,
            repo,
            dir,
        })
    }

    /// The repository and the store, as a survey takes them.
    pub(crate) fn workspace(&self) -> Workspace<'_> {
        Workspace {
            repo: &self.repo,
            locations: &self.locations,
            store: &self.store,
            cache: &self.cache,
        }
    }

    /// The chonk tree of the repository.
    pub(crate) fn tree(&self) -> ChonkTree {
        ChonkTree::new(&self.repo, &self.locations)
    }

    /// Does what publishing `files` as all of `chonk`, cut at `cuts`, would do on another
    /// machine: uploads their objects and listings, and writes the lock file. The chonk tree and
    /// the local index of this repository are left as they were.
    pub(crate) fn publish(
        &self,
        chonk: &str,
        cuts: &[&str],
        files: &[(&str, &[u8])],
    ) -> Result<LockFile> {
        let cuts = Cuts {
            patterns: cuts
                .iter()
                .map(|pattern| CutPattern::new(pattern))
                .collect::<crate::Result<_>>()?,
        };
        let mut entries = BTreeMap::new();
        let mut uploads = Vec::new();
        for (path, bytes) in files {
            entries.insert(ChonkPath::new(path)?, FileEntry::of_bytes(bytes));
            uploads.push((Kind::Object, bytes.to_vec()));
        }
        let mut lock = LockFile::default();
        for (cut_point, listing) in cuts.group(&entries) {
            uploads.push((Kind::Listing, listing.to_bytes()));
            lock.record(cut_point, &listing, "2026-12-12".parse()?);
        }
        let staging = self.dir.path().join("staging");
        fs::create_dir_all(&staging)?;
        for (kind, bytes) in uploads {
            let hash = Sha256Hash::of_bytes(&bytes);
            let source = staging.join(hash.to_string());
            fs::write(&source, &bytes)?;
            let request = Upload {
                key: Key { kind, hash },
                source,
                crc32c: Crc32c::of_bytes(&bytes),
            };
            if let Some(Err(error)) = self.store.upload(&[request])?.pop() {
                bail!("uploading: {error}");
            }
        }
        fs::remove_dir_all(&staging)?;
        fs::write(self.lock_path(chonk)?, lock.to_bytes())?;
        Ok(lock)
    }

    /// Writes the description of `chonk`, cut at `cuts`.
    pub(crate) fn describe(&self, chonk: &str, cuts: &[&str]) -> Result<()> {
        let cuts: Vec<String> = cuts.iter().map(|cut| format!("{cut:?}")).collect();
        let text = format!(
            "about = \"A test chonk.\"\nsource = \"The test.\"\ncut = [{}]\nignore = [\".DS_Store\"]\n",
            cuts.join(", ")
        );
        let path = self.locations.description_path(&ChonkName::new(chonk)?);
        Ok(fs::write(self.repo.join(path), text)?)
    }

    /// Where the lock file of `chonk` is on disk.
    fn lock_path(&self, chonk: &str) -> Result<PathBuf> {
        let path = self.locations.lock_path(&ChonkName::new(chonk)?);
        Ok(self.repo.join(path))
    }

    /// The bytes of the lock file of `chonk`, or none when it does not have one.
    pub(crate) fn lock_bytes(&self, chonk: &str) -> Result<Option<Vec<u8>>> {
        match fs::read(self.lock_path(chonk)?) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The lock file of `chonk`.
    pub(crate) fn lock(&self, chonk: &str) -> Result<LockFile> {
        let bytes = self.lock_bytes(chonk)?.context("no lock file")?;
        Ok(LockFile::parse(&bytes)?)
    }

    /// How many data objects the store holds.
    pub(crate) fn objects(&self) -> Result<usize> {
        let prefix = Prefix {
            kind: Kind::Object,
            shard: None,
        };
        Ok(self.store.list(prefix)?.len())
    }

    /// Writes `text` to the file at `path` in the chonk tree, which starts with the name of a
    /// chonk.
    pub(crate) fn write(&self, path: &str, text: &str) -> Result<()> {
        let file = self.tree().root().join(path);
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        Ok(fs::write(file, text)?)
    }
}
