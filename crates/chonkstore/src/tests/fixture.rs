//! A repository and a local store in a temp directory, for tests of what reads both.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chonkstore_storage::{Algorithm, CheckHasher, Digest, UploadCheck};
use tempfile::TempDir;

use crate::cache::ListingCache;
use crate::error::Traced;
use crate::model::{
    ChonkName, ChonkPath, CutPattern, Cuts, FileEntry, Key, Kind, Locations, LockFile, Prefix,
    Sha256Hash,
};
use crate::records::GitRecords;
use crate::repo::git;
use crate::store::{
    Checked, Download, LocalStore, Store, Stored, TransferError, Upload, UploadChecker, Uploaded,
};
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
    /// The records of the chonks, in the lock directory of the repository.
    pub(crate) records: GitRecords,
    /// The directory of `store`.
    pub(crate) store_dir: PathBuf,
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
        let store_dir = dir.path().join("store");
        let store = LocalStore::new(&store_dir);
        Ok(Self {
            store_dir,
            cache: ListingCache::new(&dir.path().join("caches"), &store),
            store,
            records: GitRecords::new(&repo, &locations),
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
            records: &self.records,
            store: &self.store,
            cache: &self.cache,
        }
    }

    /// Moves the lock directory and the chonk tree of the repository to where `locations` puts
    /// them, and creates the lock directory.
    pub(crate) fn relocate(&mut self, locations: Locations) -> Result<()> {
        fs::create_dir_all(self.repo.join(locations.lock_dir()))?;
        self.records = GitRecords::new(&self.repo, &locations);
        self.locations = locations;
        Ok(())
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
                check: None,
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

    /// Another repository, with an empty lock directory, that shares the store and the listing
    /// cache, as a second worktree or a second machine would.
    pub(crate) fn another_repo(&self, name: &str) -> Result<PathBuf> {
        let repo = self.dir.path().join(name);
        fs::create_dir_all(repo.join(self.locations.lock_dir()))?;
        Ok(repo)
    }

    /// A directory beside the repository and the store, which is not created, for a second store,
    /// a backup or another set of caches.
    pub(crate) fn beside(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The file at `path` in the chonk tree, as text.
    pub(crate) fn read(&self, path: &str) -> Result<String> {
        let file = self.tree().root().join(path);
        fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))
    }

    /// Whether there is anything at `path` in the chonk tree.
    pub(crate) fn exists(&self, path: &str) -> bool {
        self.tree().root().join(path).exists()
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

/// A store that fails every second download it is asked for.
pub(crate) struct Flaky {
    pub(crate) store: LocalStore,
}

impl Store for Flaky {
    fn identity(&self) -> String {
        self.store.identity()
    }

    fn exists(&self, keys: &[Key]) -> crate::Result<BTreeSet<Key>> {
        self.store.exists(keys)
    }

    fn download(
        &self,
        requests: &[Download],
    ) -> crate::Result<Vec<Result<Checked, TransferError>>> {
        let download = |(place, request): (usize, &Download)| {
            if place % 2 == 1 {
                return Err(TransferError::Other("the network went away".to_owned()));
            }
            let outcomes = self.store.download(std::slice::from_ref(request)).ok();
            outcomes
                .and_then(|mut outcomes| outcomes.pop())
                .unwrap_or(Err(TransferError::Other("no outcome".to_owned())))
        };
        Ok(requests.iter().enumerate().map(download).collect())
    }

    fn upload(&self, requests: &[Upload]) -> crate::Result<Vec<Result<Uploaded, TransferError>>> {
        self.store.upload(requests)
    }

    fn list(&self, prefix: Prefix) -> crate::Result<Vec<Stored>> {
        self.store.list(prefix)
    }
}

/// A checksum that no storage service verifies, and that this crate knows only as an
/// [`Algorithm`]: every byte added up, as eight bytes, least significant first.
pub(crate) const BYTE_SUM: Algorithm = Algorithm::new("byte-sum", || Box::new(ByteSum(0)));

struct ByteSum(u64);

impl CheckHasher for ByteSum {
    fn update(&mut self, bytes: &[u8]) {
        self.0 += bytes.iter().map(|byte| u64::from(*byte)).sum::<u64>();
    }

    fn finish(self: Box<Self>) -> Vec<u8> {
        self.0.to_le_bytes().to_vec()
    }
}

/// A store that verifies each upload the way a storage service does. It says which checksum it
/// verifies, computes that checksum of the bytes it is sent, and refuses an upload that does not
/// carry the same one. What it accepts it keeps in `store`.
pub(crate) struct Verifying {
    pub(crate) store: LocalStore,
    /// The checksum this store says it verifies.
    pub(crate) asked: UploadCheck,
    /// What each upload it accepted carried, in the order they came.
    pub(crate) carried: RefCell<Vec<Option<Digest>>>,
}

impl Verifying {
    pub(crate) fn new(store: LocalStore, asked: UploadCheck) -> Self {
        Self {
            store,
            asked,
            carried: RefCell::default(),
        }
    }

    /// Takes one upload, if it carries the checksum of the bytes of its file.
    fn verified(&self, request: &Upload) -> Result<Uploaded, TransferError> {
        let bytes = fs::read(&request.source)?;
        let sha256 = Sha256Hash::of_bytes(&bytes);
        if request.check != UploadChecker::of_bytes(self.asked, &bytes, &sha256) {
            return Err(TransferError::Other("the checksum is wrong".to_owned()));
        }
        let mut outcomes = self
            .store
            .upload(std::slice::from_ref(request))
            .map_err(|error| TransferError::Other(error.to_string()))?;
        let outcome = outcomes
            .pop()
            .unwrap_or(Err(TransferError::Other("no outcome".to_owned())))?;
        self.carried.borrow_mut().push(request.check.clone());
        Ok(outcome)
    }
}

impl Store for Verifying {
    fn identity(&self) -> String {
        self.store.identity()
    }

    fn exists(&self, keys: &[Key]) -> crate::Result<BTreeSet<Key>> {
        self.store.exists(keys)
    }

    fn download(
        &self,
        requests: &[Download],
    ) -> crate::Result<Vec<Result<Checked, TransferError>>> {
        self.store.download(requests)
    }

    fn upload_check(&self) -> UploadCheck {
        self.asked
    }

    fn upload(&self, requests: &[Upload]) -> crate::Result<Vec<Result<Uploaded, TransferError>>> {
        Ok(requests
            .iter()
            .map(|request| self.verified(request))
            .collect())
    }

    fn list(&self, prefix: Prefix) -> crate::Result<Vec<Stored>> {
        self.store.list(prefix)
    }
}

/// Runs git in `repo` for a test, which fails with what git said.
pub(crate) fn run_git(repo: &Path, args: &[&str]) -> Result<()> {
    git(repo, args)
        .map(drop)
        .map_err(|Traced { error, .. }| error)
}

/// Commits everything in `repo`, as a test user.
pub(crate) fn commit_all(repo: &Path, message: &str) -> Result<()> {
    run_git(repo, &["add", "-A"])?;
    let user = ["-c", "user.name=test", "-c", "user.email=test@example.com"];
    let commit = ["commit", "-q", "-m", message];
    run_git(repo, &[&user[..], &commit[..]].concat())
}

/// An error and its causes as one line of text, for a test that looks for words in any of them.
pub(crate) fn chain(error: &crate::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
