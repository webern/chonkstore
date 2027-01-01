//! Carrying out a fetch: removing, recording and downloading what its plan says.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::plan::Target;
use super::{FetchReport, LeftAlone};
use crate::commands::{BATCH, Progress};
use crate::error::{Result, error};
use crate::model::{ChonkName, ChonkPath, CutPoint, Key, Kind, ListedFile, Names};
use crate::store::{Download, Store};
use crate::tree::{ChonkTree, Fetched, LocalIndex, Modified};

/// A file to download.
pub(super) struct ToDownload {
    pub(super) cut_point: CutPoint,
    pub(super) path: ChonkPath,
    pub(super) file: ListedFile,
}

/// What a fetch does to one chonk.
pub(super) struct Plan {
    chonk: ChonkName,
    tree: ChonkTree,
    pub(super) index: LocalIndex,
    targets: BTreeMap<CutPoint, Target>,
    pub(super) downloads: Vec<ToDownload>,
    /// Files with no local edits that the new listing no longer has.
    pub(super) removals: Vec<(CutPoint, ChonkPath)>,
    /// Files already on disk with the bytes the listing names, to record in the index.
    pub(super) keeps: Vec<(ChonkPath, ListedFile)>,
    /// Files neither on disk nor in the new listing, to forget.
    pub(super) forget: Vec<ChonkPath>,
    /// Files left alone, and why.
    pub(super) edits: Vec<(ChonkPath, &'static str)>,
    /// The cut points with a transfer that failed.
    failed: BTreeSet<CutPoint>,
}

impl Plan {
    /// A plan for `chonk` that does not do anything yet.
    pub(super) fn new(
        chonk: ChonkName,
        tree: ChonkTree,
        index: LocalIndex,
        targets: BTreeMap<CutPoint, Target>,
    ) -> Self {
        Self {
            chonk,
            tree,
            index,
            targets,
            downloads: Vec::new(),
            removals: Vec::new(),
            keeps: Vec::new(),
            forget: Vec::new(),
            edits: Vec::new(),
            failed: BTreeSet::new(),
        }
    }

    /// How many files the plan downloads.
    pub(super) fn files(&self) -> u64 {
        self.downloads.len() as u64
    }

    /// The size of the files the plan downloads.
    pub(super) fn bytes(&self) -> u64 {
        self.downloads.iter().map(|d| d.file.size).sum()
    }

    /// How many files are on disk already with the bytes the listing names.
    pub(super) fn already_here(&self) -> u64 {
        self.keeps.len() as u64
    }

    /// The files the plan leaves alone, as a report names them.
    pub(super) fn left_alone(&self) -> impl Iterator<Item = LeftAlone> {
        self.edits.iter().map(|(path, why)| LeftAlone {
            path: self.shown(path),
            why: (*why).to_owned(),
        })
    }

    fn shown(&self, path: &ChonkPath) -> String {
        self.tree.shown(&self.chonk, path)
    }

    fn save_index(&self) -> Result<()> {
        self.tree.save_index(&self.chonk, &self.index)
    }

    /// Removes, records and downloads what the plan says, then sets the bases, saving the local
    /// index after every batch. A transfer that fails is added to the failures of `report` and
    /// the rest go on. A failure of a whole batch, such as a sign-in that cannot be had, stops the
    /// fetch.
    ///
    /// `progress` is told how many files have been fetched after each batch, when the fetch as a
    /// whole has more than one batch.
    pub(super) fn carry_out(
        &mut self,
        store: &dyn Store,
        report: &mut FetchReport,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<()> {
        let identity = store.identity();
        if self.index.files.is_empty() && self.index.bases.is_empty() {
            self.index.store = Some(identity);
        } else if self.index.store.as_ref() != Some(&identity) {
            // The files recorded before came from another store, and these come from this one,
            // so no one store holds them all.
            self.index.store = None;
        }
        self.sweep();
        self.remove(report);
        for path in std::mem::take(&mut self.forget) {
            self.index.files.remove(&path);
        }
        for (path, file) in std::mem::take(&mut self.keeps) {
            self.record(path, file)?;
        }
        self.save_index()?;

        let downloads = std::mem::take(&mut self.downloads);
        for batch in downloads.chunks(BATCH) {
            self.download(store, batch, report)?;
            if report.files > BATCH as u64 {
                progress(&Progress::Transferred {
                    done: report.fetched,
                    of: report.files,
                });
            }
        }
        self.set_bases();
        self.save_index()
    }

    /// Removes the temp files that an interrupted fetch left in the directories this one
    /// downloads into.
    fn sweep(&self) {
        let dirs: BTreeSet<PathBuf> = self
            .downloads
            .iter()
            .filter_map(|download| {
                let file = self.tree.file(&self.chonk, &download.path);
                file.parent().map(Path::to_path_buf)
            })
            .collect();
        for dir in &dirs {
            sweep_temp_files(dir, self.tree.names());
        }
    }

    /// Removes the files with no local edits that the new listing no longer has.
    fn remove(&mut self, report: &mut FetchReport) {
        for (cut_point, path) in std::mem::take(&mut self.removals) {
            match fs::remove_file(self.tree.file(&self.chonk, &path)) {
                Ok(()) => {
                    self.index.files.remove(&path);
                    self.tree.remove_empty_parents(&self.chonk, &path);
                }
                Err(error) => {
                    let shown = self.shown(&path);
                    report
                        .failures
                        .push(format!("{shown}: removing it: {error}"));
                    self.failed.insert(cut_point);
                }
            }
        }
    }

    /// Downloads one batch, records each file that arrived, and saves the local index.
    fn download(
        &mut self,
        store: &dyn Store,
        batch: &[ToDownload],
        report: &mut FetchReport,
    ) -> Result<()> {
        let mut requests = Vec::with_capacity(batch.len());
        let mut sent = Vec::with_capacity(batch.len());
        for download in batch {
            let destination = self.tree.file(&self.chonk, &download.path);
            let made = destination.parent().map_or(Ok(()), fs::create_dir_all);
            if let Err(error) = made {
                let shown = self.shown(&download.path);
                report
                    .failures
                    .push(format!("{shown}: creating its directory: {error}"));
                self.failed.insert(download.cut_point.clone());
                continue;
            }
            requests.push(Download {
                key: Key {
                    kind: Kind::Object,
                    hash: download.file.hash,
                },
                size: Some(download.file.size),
                temp: self.tree.names().temp_path(&destination),
                destination,
                flush: true,
            });
            sent.push(download);
        }
        let outcomes = match store.download(&requests) {
            Ok(outcomes) => outcomes,
            Err(error) => {
                // Whatever the batch placed before it stopped is found again, by its hash, by the
                // next fetch.
                self.save_index()?;
                return Err(error.in_context("downloading from the store"));
            }
        };
        for (download, outcome) in sent.into_iter().zip(outcomes) {
            match outcome {
                Ok(_) => {
                    self.record(download.path.clone(), download.file)?;
                    report.fetched += 1;
                }
                Err(error) => {
                    let shown = self.shown(&download.path);
                    report.failures.push(format!("{shown}: {error}"));
                    self.failed.insert(download.cut_point.clone());
                }
            }
        }
        self.save_index()
    }

    /// Gives each cut point its base, unless a transfer for it failed while the files fetched
    /// before were from another listing.
    fn set_bases(&mut self) {
        for (cut_point, target) in &self.targets {
            let had_base = self.index.bases.contains_key(cut_point);
            if self.failed.contains(cut_point) && had_base {
                continue;
            }
            match target.base {
                Some(hash) => self.index.bases.insert(cut_point.clone(), hash),
                None => self.index.bases.remove(cut_point),
            };
        }
    }

    /// Records in the index that the file at `path` holds `file`, as it is on disk now.
    fn record(&mut self, path: ChonkPath, file: ListedFile) -> Result<()> {
        let disk = self.tree.file(&self.chonk, &path);
        let modified = fs::metadata(&disk)
            .and_then(|metadata| Modified::of(&metadata))
            .map_err(|e| error!(Unavailable, source = e, "reading {}", self.shown(&path)))?;
        self.index.files.insert(path, Fetched { file, modified });
        Ok(())
    }
}

/// Removes the temp files that an interrupted fetch left in `dir`, which are the files whose names
/// end in the temp suffix of `names`. A walk of the chonk tree passes over them, but nothing would
/// ever remove them otherwise.
fn sweep_temp_files(dir: &Path, names: &Names) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_temp = names.is_temp(&entry.file_name().to_string_lossy());
        if is_temp && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}
