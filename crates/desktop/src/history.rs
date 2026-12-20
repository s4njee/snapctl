use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    device: u64,
    inode: u64,
    created: Option<(u64, u32)>,
}

impl Identity {
    fn read(path: &Path) -> Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(metadata.is_file(), "Choose a regular capture file");
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            created: metadata
                .created()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|time| (time.as_secs(), time.subsec_nanos())),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub identity: Identity,
    added: SystemTime,
}

impl Entry {
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }

    pub fn exists(&self) -> bool {
        Identity::read(&self.path).is_ok_and(|identity| identity == self.identity)
    }

    pub fn video(&self) -> bool {
        matches!(
            extension(&self.path).as_str(),
            "mkv" | "mp4" | "webm" | "mov"
        )
    }

    pub fn checked_path(&self) -> Result<&Path> {
        ensure!(
            self.exists(),
            "This capture moved. Locate it before using this action."
        );
        Ok(&self.path)
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

#[derive(Serialize, Deserialize)]
pub struct History {
    pub enabled: bool,
    pub entries: Vec<Entry>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            enabled: true,
            entries: Vec::new(),
        }
    }
}

struct Store(PathBuf);

impl Store {
    fn user() -> Result<Self> {
        Ok(Self(
            snapctl_capture::recovery::state_dir()?.join("history.json"),
        ))
    }

    fn update<T>(
        &self,
        folders: &[PathBuf],
        update: impl FnOnce(&mut History) -> Result<T>,
    ) -> Result<T> {
        let directory = self.0.parent().context("No history directory")?;
        fs::create_dir_all(directory)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.0.with_extension("lock"))?;
        lock.lock()?;
        let (mut history, fresh) = match File::open(&self.0) {
            Ok(file) => (serde_json::from_reader(file)?, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (History::default(), true),
            Err(error) => return Err(error).context("Open capture history"),
        };
        let previous = if fresh {
            history.import_existing(folders);
            None
        } else {
            Some(serde_json::to_vec(&history)?)
        };
        let result = update(&mut history)?;
        let current = serde_json::to_vec(&history)?;
        if previous.as_deref() == Some(&current) {
            return Ok(result);
        }
        let mut stage = tempfile::NamedTempFile::new_in(directory)?;
        stage.write_all(&current)?;
        stage.flush()?;
        stage.as_file().sync_all()?;
        stage.persist(&self.0)?;
        File::open(directory)?.sync_all()?;
        Ok(result)
    }
}

impl History {
    fn add(&mut self, path: &Path, added: SystemTime) -> Result<()> {
        let path = std::path::absolute(path)?;
        let identity = Identity::read(&path)?;
        self.entries
            .retain(|entry| entry.path != path && entry.identity != identity);
        self.entries.push(Entry {
            path,
            identity,
            added,
        });
        Ok(())
    }

    fn import_existing(&mut self, folders: &[PathBuf]) {
        for entry in folders
            .iter()
            .filter_map(|folder| fs::read_dir(folder).ok())
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with("Snapctl-")
                && matches!(
                    extension(&path).as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "avif" | "mkv" | "mp4" | "webm" | "mov"
                )
                && let Ok(metadata) = entry.metadata()
                && metadata.is_file()
            {
                let _ = self.add(&path, metadata.modified().unwrap_or(UNIX_EPOCH));
            }
        }
    }

    fn find_moves(&mut self, folders: &[PathBuf]) {
        if self.entries.iter().all(Entry::exists) {
            return;
        }
        let paths = self
            .entries
            .iter()
            .filter_map(|entry| entry.path.parent())
            .chain(folders.iter().map(PathBuf::as_path))
            .collect::<std::collections::HashSet<_>>();
        let mut available = HashMap::new();
        for item in paths
            .into_iter()
            .filter_map(|folder| fs::read_dir(folder).ok())
            .flatten()
            .flatten()
        {
            let path = item.path();
            if let Ok(identity) = Identity::read(&path) {
                available.entry(identity).or_insert(path);
            }
        }
        for entry in &mut self.entries {
            if !entry.exists()
                && let Some(path) = available.get(&entry.identity)
            {
                entry.path = path.clone();
            }
        }
    }
}

pub fn list(folders: &[PathBuf]) -> Result<History> {
    Store::user()?.update(folders, |history| {
        let mut visible = History {
            enabled: history.enabled,
            entries: Vec::new(),
        };
        if history.enabled {
            history.find_moves(folders);
            visible.entries.clone_from(&history.entries);
            visible
                .entries
                .sort_unstable_by_key(|entry| std::cmp::Reverse(entry.added));
        }
        Ok(visible)
    })
}

pub fn remember(path: &Path) {
    // Migrate older default captures before the first history operation.
    let folders = [
        crate::bar::capture_folder(),
        crate::screenshot::Settings::load().output_folder(),
    ];
    let result = Store::user().and_then(|store| {
        store.update(&folders, |history| {
            if history.enabled {
                history.add(path, SystemTime::now())?;
            }
            Ok(())
        })
    });
    if let Err(error) = result {
        eprintln!("Update capture history. {error:#}");
    }
}

pub fn set_enabled(enabled: bool, folders: &[PathBuf]) -> Result<()> {
    Store::user()?.update(folders, |history| {
        history.enabled = enabled;
        Ok(())
    })
}

pub fn clear(folders: &[PathBuf]) -> Result<()> {
    Store::user()?.update(folders, |history| {
        history.entries.clear();
        Ok(())
    })
}

pub fn locate(entry: &Entry, path: &Path) -> Result<()> {
    let path = std::path::absolute(path)?;
    ensure!(
        extension(&entry.path) == extension(&path),
        "Choose a file in the original capture format"
    );
    let identity = Identity::read(&path)?;
    Store::user()?.update(&[], |history| {
        history.entries.retain(|candidate| {
            candidate.identity != identity || candidate.identity == entry.identity
        });
        let item = history
            .entries
            .iter_mut()
            .find(|item| item.identity == entry.identity)
            .context("This capture is no longer in history")?;
        item.path = path;
        item.identity = identity;
        Ok(())
    })
}

pub fn open(entry: &Entry) -> Result<()> {
    let path = entry.checked_path()?;
    let result = Command::new("gio")
        .args(["open", "--"])
        .arg(path)
        .output()
        .context("Open the capture in its default player")?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(())
}

pub fn rename(entry: &Entry, mut target: PathBuf) -> Result<()> {
    let source = entry.checked_path()?;
    target = std::path::absolute(target)?;
    if target.extension().is_none() {
        target.set_extension(extension(source));
    }
    ensure!(
        extension(&target) == extension(source),
        "Keep the current file extension when renaming"
    );
    if target == source {
        return Ok(());
    }
    match fs::hard_link(source, &target) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            let mut temporary =
                tempfile::NamedTempFile::new_in(target.parent().context("No destination folder")?)?;
            io::copy(&mut File::open(source)?, temporary.as_file_mut())?;
            temporary.as_file().sync_all()?;
            temporary.persist_noclobber(&target)?;
        }
        Err(error) => return Err(error).context("Rename without replacing another file"),
    }
    entry.checked_path()?;
    fs::remove_file(source).context("Remove the old name")?;
    locate(entry, &target)
}

pub fn trash(entry: &Entry) -> Result<()> {
    let path = entry.checked_path()?;
    let result = Command::new("gio")
        .args(["trash", "--"])
        .arg(path)
        .output()
        .context("Move to the desktop Trash")?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Store::user()?.update(&[], |history| {
        history
            .entries
            .retain(|item| item.identity != entry.identity);
        Ok(())
    })
}

pub fn export(entry: &Entry, mut target: PathBuf) -> Result<PathBuf> {
    let source = entry.checked_path()?;
    target = std::path::absolute(target)?;
    let wanted = if entry.video() { "mp4" } else { "png" };
    if target.extension().is_none() {
        target.set_extension(wanted);
    }
    ensure!(
        extension(&target) == wanted,
        "Choose a .{wanted} destination"
    );
    ensure!(!target.try_exists()?, "Choose a new name for the export");
    let stage = tempfile::NamedTempFile::new_in(target.parent().context("No export folder")?)?;
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-y",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(source);
    if entry.video() {
        ffmpeg.args([
            "-map",
            "0:v:0",
            "-map",
            "0:a?",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-vf",
            "pad=ceil(iw/2)*2:ceil(ih/2)*2",
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ]);
    } else {
        ffmpeg.args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-c:v",
            "png",
            "-f",
            "image2pipe",
        ]);
    }
    let result = ffmpeg
        .arg(stage.path())
        .output()
        .context("Run FFmpeg to export the capture")?;
    if !result.status.success() {
        bail!(
            "Export failed. {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    ensure!(stage.as_file().metadata()?.len() > 0, "The export is empty");
    stage.as_file().sync_all()?;
    stage.persist_noclobber(&target)?;
    remember(&target);
    Ok(target)
}

pub fn preview(entry: &Entry) -> Result<std::sync::Arc<gpui::RenderImage>> {
    let path = entry.checked_path()?;
    let output = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-vf",
            "scale=320:180:force_original_aspect_ratio=decrease",
            "-c:v",
            "png",
            "-f",
            "image2pipe",
            "-",
        ])
        .output()?;
    ensure!(output.status.success(), "Preview unavailable");
    let mut pixels =
        image::load_from_memory_with_format(&output.stdout, image::ImageFormat::Png)?.into_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(std::sync::Arc::new(gpui::RenderImage::new([
        image::Frame::new(pixels),
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_originals_when_history_is_cleared_and_tracks_external_renames() -> Result<()> {
        let location = tempfile::tempdir()?;
        let first = location.path().join("Snapctl-test.png");
        let renamed = location.path().join("outside-rename.png");
        fs::write(&first, b"fixture")?;
        let store = Store(location.path().join("log/history.json"));
        let folders = [location.path().to_owned()];
        store.update(&folders, |history| {
            assert_eq!(history.entries.len(), 1);
            Ok(())
        })?;
        fs::rename(&first, &renamed)?;
        store.update(&folders, |history| {
            history.find_moves(&folders);
            assert_eq!(history.entries[0].path, renamed);
            history.entries.clear();
            history.enabled = false;
            Ok(())
        })?;
        store.update(&folders, |history| {
            assert!(!history.enabled);
            assert!(history.entries.is_empty());
            Ok(())
        })?;
        assert_eq!(fs::read(renamed)?, b"fixture");
        Ok(())
    }
}
