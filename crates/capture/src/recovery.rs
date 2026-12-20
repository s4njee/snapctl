//! Durable recording journals, independent of the selected output volume.
use crate::{
    recording::Container,
    storage::{self, Destination},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

const MANIFEST: &str = "session.json";

pub fn state_dir() -> Result<PathBuf> {
    let path = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .context("No user state directory")?;
    Ok(path.join("snapctl"))
}

fn root() -> Result<PathBuf> {
    let root = state_dir()?.join("recovery");
    fs::create_dir_all(&root)?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    Ok(root)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct FileIdentity {
    device: u64,
    inode: u64,
    size: u64,
}

impl FileIdentity {
    fn read(path: &Path) -> Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    output: PathBuf,
    #[serde(default)]
    destination_identity: Option<Destination>,
    container: Container,
    audio_tracks: usize,
    closed_segments: Vec<u32>,
    publishing: Option<(PathBuf, FileIdentity)>,
}

impl Manifest {
    fn read(directory: &Path) -> Result<Self> {
        let manifest: Self = serde_json::from_reader(File::open(directory.join(MANIFEST))?)?;
        ensure!(
            manifest.version == 1 && manifest.audio_tracks <= 2,
            "Unsupported recording journal"
        );
        Ok(manifest)
    }

    fn write(&self, directory: &Path) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.as_file().sync_all()?;
        file.persist(directory.join(MANIFEST))?;
        File::open(directory)?.sync_all()?;
        Ok(())
    }

    fn is_published(&self) -> bool {
        self.publishing.as_ref().is_some_and(|(path, identity)| {
            FileIdentity::read(path).is_ok_and(|actual| actual == *identity)
        })
    }
}

pub(crate) struct Session {
    directory: PathBuf,
    _lock: File,
}

impl Session {
    pub(crate) fn start(output: &Path, container: Container) -> Result<Self> {
        let temporary = tempfile::Builder::new()
            .prefix("session-")
            .tempdir_in(root()?)?;
        let directory = temporary.path();
        let lock = File::create(directory.join("writer.lock"))?;
        lock.try_lock()?;
        let output = std::path::absolute(output)?;
        let parent = output.parent().context("No recording output folder")?;
        let destination_identity = Destination::identify(parent)?;
        storage::reserve(directory, parent)?;
        Manifest {
            version: 1,
            output,
            destination_identity: Some(destination_identity),
            container,
            audio_tracks: 0,
            closed_segments: Vec::new(),
            publishing: None,
        }
        .write(directory)?;
        Ok(Self {
            directory: temporary.keep(),
            _lock: lock,
        })
    }

    fn claim(directory: &Path) -> Result<Option<Self>> {
        let lock = File::options()
            .read(true)
            .write(true)
            .open(directory.join("writer.lock"))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self {
                directory: directory.to_owned(),
                _lock: lock,
            })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub(crate) fn stage(&self, container: Container) -> PathBuf {
        self.directory
            .join(format!("clip.{}", container.extension()))
    }

    pub(crate) fn has_segments(&self) -> bool {
        Manifest::read(&self.directory).is_ok_and(|manifest| !manifest.closed_segments.is_empty())
    }

    pub(crate) fn segments_path(&self) -> PathBuf {
        self.directory.join("segments")
    }

    pub(crate) fn retire(self) {
        if let Err(error) = fs::remove_dir_all(&self.directory) {
            eprintln!("Remove completed recording journal. {error}");
        }
    }

    pub(crate) fn publish(
        &self,
        input: &Path,
        output: &Path,
        container: Container,
        prompted: bool,
    ) -> Result<()> {
        verify(input, container)?;
        let parent = output.parent().context("No recording output folder")?;
        let mut manifest = Manifest::read(&self.directory)?;
        if !prompted && let Some(identity) = manifest.destination_identity {
            ensure!(
                Destination::identify(parent)? == identity,
                "The original output volume is unavailable"
            );
        }
        // A hard link is atomic and incurs no additional allocation on the same volume.
        manifest.publishing = Some((output.to_owned(), FileIdentity::read(input)?));
        manifest.write(&self.directory)?;
        match fs::hard_link(input, output) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                let mut stage = tempfile::NamedTempFile::new_in(parent)?;
                std::io::copy(&mut File::open(input)?, stage.as_file_mut())?;
                stage.as_file().sync_all()?;
                manifest.publishing = Some((output.to_owned(), FileIdentity::read(stage.path())?));
                manifest.write(&self.directory)?;
                stage.persist_noclobber(output)?;
            }
            Err(error) => {
                return Err(error).context("Publish recording without replacing an existing file");
            }
        }
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}

pub(crate) fn watch_paths(stage: &Path) -> Result<Option<(PathBuf, PathBuf, Destination)>> {
    let directory = stage.parent().context("No recording working directory")?;
    if !directory.join(MANIFEST).try_exists()? {
        return Ok(None);
    }
    let manifest = Manifest::read(directory)?;
    let Some(identity) = manifest.destination_identity else {
        return Ok(None);
    };
    let output = manifest
        .output
        .parent()
        .context("No recording output folder")?
        .to_owned();
    Ok(Some((directory.to_owned(), output, identity)))
}

/// Called by the muxer worker only after Gst reports the fragment closed.
pub(crate) fn checkpoint(stage: &Path, fragment: Option<&Path>, audio_tracks: usize) -> Result<()> {
    let directory = stage.parent().context("No recording working directory")?;
    if !directory.join(MANIFEST).try_exists()? {
        return Ok(());
    }
    let mut manifest = Manifest::read(directory)?;
    manifest.audio_tracks = audio_tracks;
    if let Some(fragment) = fragment {
        let index = fragment
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("part-"))
            .context("Invalid recording fragment name")?
            .parse::<u32>()?;
        File::open(fragment)?.sync_all()?;
        File::open(fragment.parent().context("No fragment directory")?)?.sync_all()?;
        if !manifest.closed_segments.contains(&index) {
            manifest.closed_segments.push(index);
            manifest.closed_segments.sort_unstable();
        }
    }
    if let Err(error) = manifest.write(directory) {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::StorageFull)
        {
            storage::release(directory);
            return manifest.write(directory);
        }
        return Err(error);
    }
    Ok(())
}

#[derive(Clone)]
pub struct PendingRecording {
    directory: PathBuf,
    pub destination: PathBuf,
    pub segments: usize,
}

impl PendingRecording {
    pub fn recover(&self, output: &Path) -> Result<PathBuf> {
        let session = Session::claim(&self.directory)?.context("This recording is still open")?;
        let manifest = Manifest::read(&self.directory)?;
        ensure!(
            !manifest.is_published(),
            "This recording was already published"
        );
        let output = std::path::absolute(output)?;
        ensure!(
            !output.try_exists()?,
            "Choose a new destination for the recovered recording"
        );
        let container =
            Container::from_path(&output).context("Choose a Matroska or WebM destination")?;
        ensure!(
            container == manifest.container || container == Container::Matroska,
            "Choose the original container or Matroska"
        );
        let files = playable_prefix(&self.directory, &manifest)?;
        let working = tempfile::tempdir_in(&self.directory)?;
        let assembled = working
            .path()
            .join(format!("recovered.{}", container.extension()));
        crate::segments::assemble(&files, &assembled, manifest.audio_tracks, container)?;
        session.publish(&assembled, &output, container, true)?;
        drop(working);
        session.retire();
        Ok(output)
    }

    pub fn discard(&self) -> Result<()> {
        let session = Session::claim(&self.directory)?.context("This recording is still open")?;
        fs::remove_dir_all(&session.directory).context("Discard the pending recording")
    }
}

pub fn pending() -> Result<Vec<PendingRecording>> {
    let mut recordings = Vec::new();
    for entry in fs::read_dir(root()?)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("session-")
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let directory = entry.path();
        let result = (|| {
            let Some(session) = Session::claim(&directory)? else {
                return Ok(());
            };
            let manifest = Manifest::read(&directory)?;
            storage::release(&directory);
            if manifest.is_published() || manifest.closed_segments.is_empty() {
                session.retire();
                return Ok(());
            }
            let files = playable_prefix(&directory, &manifest)?;
            recordings.push(PendingRecording {
                directory: directory.clone(),
                destination: manifest.output,
                segments: files.len(),
            });
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = result {
            eprintln!(
                "Read recording recovery journal in {}. {error:#}",
                directory.display()
            );
        }
    }
    recordings.sort_by(|a, b| b.directory.cmp(&a.directory));
    Ok(recordings)
}

fn playable_prefix(directory: &Path, manifest: &Manifest) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for (expected, &index) in manifest.closed_segments.iter().enumerate() {
        if index as usize != expected {
            break;
        }
        let file = directory
            .join("segments")
            .join(format!("part-{index:05}.mkv"));
        if let Err(error) = verify(&file, Container::Matroska) {
            if files.is_empty() {
                return Err(error);
            }
            break;
        }
        files.push(file);
    }
    ensure!(
        !files.is_empty(),
        "No complete recording segment could be decoded"
    );
    Ok(files)
}

fn verify(path: &Path, container: Container) -> Result<()> {
    let file = File::open(path).with_context(|| format!("Open {}", path.display()))?;
    ensure!(file.metadata()?.len() > 0, "The recording is empty");
    if container == Container::Webm {
        use std::io::Read;
        let mut header = Vec::new();
        file.take(128).read_to_end(&mut header)?;
        ensure!(
            header.windows(4).any(|bytes| bytes == b"webm"),
            "Expected a WebM header"
        );
    }
    let decoded = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file,pipe",
            "-f",
            "matroska",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-frames:v",
            "1",
            "-f",
            "framemd5",
            "-",
        ])
        .output()
        .context("Run FFmpeg to verify recording playback")?;
    if !decoded.status.success()
        || !decoded
            .stdout
            .split(|b| *b == b'\n')
            .any(|line| !line.is_empty() && line[0].is_ascii_digit())
    {
        bail!(
            "Could not decode {}. {}",
            path.display(),
            String::from_utf8_lossy(&decoded.stderr).trim()
        );
    }
    Ok(())
}
