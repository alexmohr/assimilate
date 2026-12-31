// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Building a restored domain: `assimilate-agent build-vm` for an admin on a
//! host whose agent is not root or keeps restores in its staging directory,
//! and the same without questions for the server on any other host.
//!
//! The restored files may belong to the agent's user, who may change them at
//! any moment, and whoever wrote the archive may have made them up. So they
//! are first copied to where only root can write, and the images are checked
//! for anything that would make `qemu-img` or QEMU read another file. The
//! admin also sees what the definition gives the machine before it is
//! defined.

mod describe;
mod source;

use std::{
    collections::BTreeSet,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use shared::{
    host_policy::is_vm_domain_name,
    vm::{VmBuildAction, VmBuildOutcome, VmBuildRequest},
};
use tracing::warn;

use self::{
    describe::{DescribeError, describe},
    source::{RestoredFiles, SourceError},
};
use super::{
    CHAIN_FILE, ChainEntry, DomainXml, ImageFormat, VmError, VmStager, parse_chain, placed_image,
    placed_nvram,
};
use crate::host_policy::{Expect, TrustError, TrustedOwner, check_path};

/// The name a restored domain's UEFI variables have among its files.
const NVRAM_FILE: &str = "nvram.fd";

/// Why the domain was not built.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("building a virtual machine needs root: run it with sudo")]
    NotRoot,
    #[error(
        "{0:?} cannot name a virtual machine: a name must not be empty, start with \"-\" or \
         contain \"/\""
    )]
    BadName(String),
    #[error("{} must be an absolute path without \"..\"", .0.display())]
    BadPath(PathBuf),
    #[error(
        "the image folder is not safe: {0}; it and every folder above it must belong to root and \
         be writable by root only"
    )]
    UntrustedDir(TrustError),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error("{} holds no virtual machine: its {CHAIN_FILE} lists no disks", .0.display())]
    Empty(PathBuf),
    #[error("{CHAIN_FILE} names {0:?}, which is not a plain disk or file name")]
    BadChain(String),
    #[error("{file} is missing, so the chain of {target} is incomplete")]
    MissingImage { file: String, target: String },
    #[error("not building this machine: {0}")]
    Definition(#[from] DescribeError),
    #[error("{} is already there; use another name or folder", .0.display())]
    Exists(PathBuf),
    #[error("{action}: {error}")]
    Io {
        action: String,
        error: std::io::Error,
    },
    #[error(transparent)]
    Vm(#[from] VmError),
    #[error("could not talk to the terminal: {0}")]
    Terminal(std::io::Error),
}

fn io(action: impl Into<String>) -> impl FnOnce(std::io::Error) -> BuildError {
    let action = action.into();
    move |error| BuildError::Io { action, error }
}

/// One disk to build: what it is made of, and where its image goes.
struct PlannedDisk {
    entry: ChainEntry,
    format: ImageFormat,
    placed: PathBuf,
}

/// What building will do, all of it known before any of it is done.
struct Plan {
    disks: Vec<PlannedDisk>,
    nvram: Option<PathBuf>,
    /// The definition, exactly as it is shown and defined.
    definition: String,
}

/// Removes the working folder. One that stays only takes up space.
async fn remove_work(work: &Path) {
    if let Err(error) = tokio::fs::remove_dir_all(work).await {
        warn!(dir = %work.display(), %error, "could not remove the working folder");
    }
}

/// Builds a restored domain for the admin at the terminal.
pub struct LocalBuild<'a> {
    pub request: &'a VmBuildRequest,
    pub stager: &'a VmStager,
    /// Whether this process is root.
    pub root: bool,
    /// Who must own the image folder and the folders from `anchor` down to
    /// it.
    pub owner: TrustedOwner,
    pub anchor: &'a Path,
}

impl LocalBuild<'_> {
    /// [`Self::run`] as a command, whose exit status is 1 when the admin
    /// declined.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError`]; nothing is defined then.
    pub async fn run_command(
        &self,
        yes: bool,
        input: &mut impl BufRead,
        out: &mut impl Write,
    ) -> Result<ExitCode, BuildError> {
        let built = self.run(yes, input, out).await?;
        Ok(ExitCode::from(u8::from(built.is_none())))
    }

    /// Shows what the definition gives the machine, asks on `input` unless
    /// `yes`, then builds it. Returns `None` when the admin declined.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError`]; nothing is defined then.
    pub async fn run(
        &self,
        yes: bool,
        input: &mut impl BufRead,
        out: &mut impl Write,
    ) -> Result<Option<VmBuildOutcome>, BuildError> {
        if !self.root {
            return Err(BuildError::NotRoot);
        }
        let builder = Builder {
            request: self.request,
            stager: self.stager,
        };
        let (files, image_dir, plan) = builder.prepare().await?;
        show(&self.request.name, &plan, out)?;
        if !yes && !confirmed(input, out).map_err(BuildError::Terminal)? {
            writeln!(out, "Nothing was built.").map_err(BuildError::Terminal)?;
            return Ok(None);
        }

        self.make_image_dir(&image_dir).await?;
        builder.build(&files, plan, &image_dir).await.map(Some)
    }

    /// Creates the image folder if need be, and checks that only root can
    /// change anything on the way to it.
    async fn make_image_dir(&self, dir: &Path) -> Result<(), BuildError> {
        let mut folders: Vec<&Path> = dir
            .ancestors()
            .take_while(|folder| folder.starts_with(self.anchor))
            .collect();
        folders.reverse();
        for folder in folders {
            match tokio::fs::create_dir(folder).await {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(io(format!("create {}", folder.display()))(e));
                }
                Ok(()) | Err(_) => {}
            }
            check_path(folder, Expect::Directory, self.owner)
                .await
                .map_err(BuildError::UntrustedDir)?;
        }
        Ok(())
    }
}

/// The part of building a restored domain that is the same whoever asked.
pub struct Builder<'a> {
    pub request: &'a VmBuildRequest,
    pub stager: &'a VmStager,
}

impl Builder<'_> {
    /// Builds the domain for a server that may have files restored anywhere
    /// on this host: nobody is asked, and any image folder will do. The files
    /// themselves are checked all the same, as they come out of an archive.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError`]; nothing is defined then.
    pub async fn run_unattended(&self) -> Result<VmBuildOutcome, BuildError> {
        let (files, image_dir, plan) = self.prepare().await?;
        tokio::fs::create_dir_all(&image_dir)
            .await
            .map_err(io(format!("create {}", image_dir.display())))?;
        self.build(&files, plan, &image_dir).await
    }

    /// Checks the request and the restored files, and works out what building
    /// the domain means. Returns the files, the image folder and the plan.
    async fn prepare(&self) -> Result<(RestoredFiles, PathBuf, Plan), BuildError> {
        let name = &self.request.name;
        if !is_vm_domain_name(name) {
            return Err(BuildError::BadName(name.clone()));
        }
        let image_dir = absolute(&self.request.image_dir)?;
        let files = RestoredFiles::open(&absolute(&self.request.source_dir)?)?;
        let plan = self.plan(&files, &image_dir).await?;
        if self.request.action.defines() {
            self.stager.ensure_name_is_free(name).await?;
        }
        Ok((files, image_dir, plan))
    }

    /// Carries out `plan` in a folder of its own, which is gone afterwards.
    async fn build(
        &self,
        files: &RestoredFiles,
        plan: Plan,
        image_dir: &Path,
    ) -> Result<VmBuildOutcome, BuildError> {
        let work = private_dir(image_dir).await?;
        let built = self.carry_out(files, plan, &work).await;
        remove_work(&work).await;
        built
    }

    /// Works out from the restored files what building the domain means.
    async fn plan(&self, files: &RestoredFiles, image_dir: &Path) -> Result<Plan, BuildError> {
        let name = &self.request.name;
        let chain = parse_chain(&files.read_text(CHAIN_FILE).await?);
        if chain.is_empty() {
            return Err(BuildError::Empty(files.dir().to_owned()));
        }
        let mut xml = DomainXml::new(files.read_text("domain.xml").await?);
        let mut disks = Vec::with_capacity(chain.len());
        for entry in chain {
            if let Some(bad) = std::iter::once(&entry.target)
                .chain(&entry.files)
                .find(|name| !is_plain_file_name(name))
            {
                return Err(BuildError::BadChain(bad.clone()));
            }
            let format = xml.disk_format(&entry.target).unwrap_or(ImageFormat::Raw);
            let extension = entry
                .files
                .first()
                .and_then(|file| Path::new(file).extension()?.to_str())
                .unwrap_or("img");
            let placed = placed_image(image_dir, name, &entry.target, extension);
            xml.point_at(&entry.target, &placed)?;
            disks.push(PlannedDisk {
                entry,
                format,
                placed,
            });
        }
        let nvram = files
            .has(NVRAM_FILE)
            .await?
            .then(|| placed_nvram(image_dir, name));
        for PlannedDisk { entry, .. } in &disks {
            for file in &entry.files {
                if !files.has(file).await? {
                    return Err(BuildError::MissingImage {
                        file: file.clone(),
                        target: entry.target.clone(),
                    });
                }
            }
        }
        if let Some(nvram) = &nvram {
            xml.repath_nvram(&nvram.to_string_lossy());
        }
        xml.rename(name);
        Ok(Plan {
            disks,
            nvram,
            definition: xml.into_text(),
        })
    }

    /// Copies, checks, merges and places the images, then defines the domain
    /// as it was shown.
    async fn carry_out(
        &self,
        files: &RestoredFiles,
        plan: Plan,
        work: &Path,
    ) -> Result<VmBuildOutcome, BuildError> {
        let mut merged_increments: u32 = 0;
        let mut images = Vec::with_capacity(plan.disks.len());
        for disk in &plan.disks {
            files.copy_chain(&disk.entry, &disk.format, work).await?;
            let (merged, increments) = self.stager.merge_disk(work, &disk.entry).await?;
            merged_increments = merged_increments.saturating_add(increments);
            place(&merged, &disk.placed).await?;
            images.push(disk.placed.to_string_lossy().into_owned());
        }
        if let Some(nvram) = &plan.nvram {
            let copy = work.join(NVRAM_FILE);
            files.copy(NVRAM_FILE, &copy).await?;
            place(&copy, nvram).await?;
        }

        let request = self.request;
        let defined = request.action.defines();
        if defined {
            self.stager
                .define(work, &request.name, plan.definition)
                .await?;
        }
        let started = request.action.starts();
        if started {
            self.stager.virsh(&["start", &request.name]).await?;
        }
        Ok(VmBuildOutcome {
            name: request.name.clone(),
            images,
            merged_increments,
            defined,
            started,
        })
    }
}

/// `path`, if it is absolute and says where it leads.
fn absolute(path: &str) -> Result<PathBuf, BuildError> {
    let path = PathBuf::from(path);
    let plain = path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir));
    if plain {
        Ok(path)
    } else {
        Err(BuildError::BadPath(path))
    }
}

/// Whether `name` is one a staged file or a disk has: one path component of
/// letters, digits, `.`, `_` and `-`.
fn is_plain_file_name(name: &str) -> bool {
    is_vm_domain_name(name)
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A new folder in `image_dir` that only root can enter.
async fn private_dir(image_dir: &Path) -> Result<PathBuf, BuildError> {
    let dir = image_dir.join(format!(".assimilate-build-{}", uuid::Uuid::new_v4()));
    let mut builder = tokio::fs::DirBuilder::new();
    builder.mode(0o700);
    builder
        .create(&dir)
        .await
        .map_err(io(format!("create {}", dir.display())))?;
    Ok(dir)
}

/// Moves the finished image `from` to `to`, on the same filesystem, unless
/// something is there: a link fails where a rename would replace it.
async fn place(from: &Path, to: &Path) -> Result<(), BuildError> {
    match tokio::fs::hard_link(from, to).await {
        Ok(()) => tokio::fs::remove_file(from)
            .await
            .map_err(io(format!("remove {}", from.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(BuildError::Exists(to.to_owned()))
        }
        Err(e) => Err(io(format!("place {}", to.display()))(e)),
    }
}

/// Shows on `out` what the machine `name` will be.
fn show(name: &str, plan: &Plan, out: &mut impl Write) -> Result<(), BuildError> {
    let images: BTreeSet<String> = plan
        .disks
        .iter()
        .map(|disk| &disk.placed)
        .chain(&plan.nvram)
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    let lines = describe(&plan.definition, &images)?;
    let foreign = lines.iter().any(|line| line.starts_with('!'));
    let mut text = format!(
        "The virtual machine {name} from the backup uses:\n\n{}\n",
        lines.join("\n")
    );
    if foreign {
        text.push_str(
            "\nLines marked with ! use something of this host that is not from the backup. \
             Continue only if you know why the machine needs it.\n",
        );
    }
    writeln!(out, "{text}").map_err(BuildError::Terminal)
}

/// What the admin answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Yes,
    No,
}

impl From<&str> for Answer {
    fn from(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Self::Yes,
            _ => Self::No,
        }
    }
}

/// Asks whether to go on. Anything but a yes, the end of input included, is
/// a no.
fn confirmed(input: &mut impl BufRead, out: &mut impl Write) -> std::io::Result<bool> {
    write!(out, "Build it? [y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(Answer::from(answer.as_str()) == Answer::Yes)
}

/// Which [`VmBuildAction`] the command's two switches mean.
#[must_use]
pub const fn action_of(files_only: bool, start: bool) -> VmBuildAction {
    match (files_only, start) {
        (true, _) => VmBuildAction::FilesOnly,
        (false, true) => VmBuildAction::DefineAndStart,
        (false, false) => VmBuildAction::Define,
    }
}

#[cfg(test)]
mod tests;
