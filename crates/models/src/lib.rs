//! Verified downloads for modules that keep their models on disk. A download that stops for any
//! reason but Cancel keeps its part, and the next one goes on from there.

use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

use flate2::read::GzDecoder;
use openlang_core::{
    Error, Result,
    cpu::{self, Baseline},
    ports::{Halt, Progress, Readiness, unsupported},
};
use sha2::{Digest, Sha256};

mod shared;
pub use shared::Shared;

pub struct Download {
    pub url: String,
    /// Size on the wire; a larger reply is refused.
    pub bytes: u64,
    /// Of the stored file, after unpacking.
    pub sha256: &'static str,
    /// The reply is gzip and is stored unpacked.
    pub gzip: bool,
}

const BUFFER: usize = 256 * 1024;
/// A part left alone this long belongs to a model no one wants any more.
const PART_KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How often a download waiting for another one of the same file checks its own halt.
const WAIT_CHECK: Duration = Duration::from_millis(200);

fn failed(e: impl std::fmt::Display) -> Error {
    Error::Provider(format!("model download: {e}"))
}

fn halted(halt: Halt, path: &Path) -> Error {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match halt {
        Halt::Pause => Error::Paused(name),
        Halt::Cancel => Error::Cancelled(name),
    }
}

/// Where the bytes of `path` gather while they arrive, still packed.
fn part_of(path: &Path) -> PathBuf {
    with_suffix(path, ".part")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The end of the name a gzip file is unpacked to by this process, so another process's is
/// known to be left over.
fn unpacking() -> String {
    format!(".{}.unpack", std::process::id())
}

impl Download {
    /// Writes `path` only once its checksum matched, so an existing `path` is always complete.
    /// A second download of the same file waits for the first, then uses what it got.
    pub fn fetch(&self, path: &Path, progress: &Progress) -> Result<()> {
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory).map_err(failed)?;
        }
        let _owner = Owner::take(path, progress)?;
        let part = part_of(path);
        // A part that cannot be removed here goes later, once stale (`remove_stale_parts`), so
        // these removals are not reported.
        if path.is_file() {
            let _ = fs::remove_file(&part);
            return Ok(());
        }
        if progress.halt() == Some(Halt::Cancel) {
            let _ = fs::remove_file(&part);
            return Err(halted(Halt::Cancel, path));
        }
        let mut file = open_part(&part)?;
        if let Err(e) = self.receive(&mut file, path, progress) {
            drop(file);
            if matches!(e, Error::Cancelled(_)) {
                let _ = fs::remove_file(&part);
            }
            return Err(e);
        }
        self.finish(file, &part, path)
    }

    /// Appends the rest of the file to `part`, from where it ended.
    fn receive(&self, part: &mut File, path: &Path, progress: &Progress) -> Result<()> {
        let mut have = part.metadata().map_err(failed)?.len();
        if have > self.bytes {
            have = 0;
        }
        let mut request = ureq::get(&self.url);
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let mut reply = match request.call() {
            Ok(reply) => reply,
            // The part already holds the whole file.
            Err(ureq::Error::StatusCode(416)) => return Ok(()),
            Err(e) => return Err(failed(e)),
        };
        let start = if resumes(&reply, have) { have } else { 0 };
        part.set_len(start).map_err(failed)?;
        part.seek(SeekFrom::Start(start)).map_err(failed)?;
        let mut body = reply
            .body_mut()
            .with_config()
            .limit(self.bytes - start + 1)
            .reader();
        let mut done = start;
        let mut buffer = vec![0; BUFFER];
        loop {
            if let Some(halt) = progress.halt() {
                part.sync_all().map_err(failed)?;
                return Err(halted(halt, path));
            }
            let n = body.read(&mut buffer).map_err(failed)?;
            if n == 0 {
                break;
            }
            part.write_all(&buffer[..n]).map_err(failed)?;
            done += n as u64;
            progress.report(done as f32 / self.bytes.max(1) as f32);
        }
        part.sync_all().map_err(failed)
    }

    /// Unpacks and checks the whole part, then gives the file its final name.
    fn finish(&self, mut part: File, part_path: &Path, path: &Path) -> Result<()> {
        part.seek(SeekFrom::Start(0)).map_err(failed)?;
        let unpacked = self.gzip.then(|| with_suffix(path, &unpacking()));
        let sum = match &unpacked {
            Some(unpacked) => hash(GzDecoder::new(part), Some(unpacked)),
            None => hash(part, None),
        };
        let stored = unpacked.as_deref().unwrap_or(part_path);
        let placed = match sum {
            Ok(sum) if sum == self.sha256 => place(stored, path),
            Ok(_) => Err(failed("the file does not match its checksum")),
            Err(e) => Err(e),
        };
        // Left behind on failure, it goes later, once stale (`remove_stale_parts`).
        let _ = fs::remove_file(part_path);
        if let Some(unpacked) = unpacked {
            let _ = fs::remove_file(unpacked);
        }
        placed
    }
}

/// Files used together, each with the path it is stored at: ready once every one is there and
/// the processor can run the native code that loads them.
pub struct Bundle {
    files: Vec<(Download, PathBuf)>,
    processor: Option<Baseline>,
}

impl FromIterator<(Download, PathBuf)> for Bundle {
    fn from_iter<I: IntoIterator<Item = (Download, PathBuf)>>(files: I) -> Self {
        Self {
            files: files.into_iter().collect(),
            processor: None,
        }
    }
}

impl Bundle {
    /// The files are loaded by native code built for `baseline`.
    pub fn built_for(mut self, baseline: Baseline) -> Self {
        self.processor = Some(baseline);
        self
    }

    /// A file only gets its name once its checksum matched, so one that is there is complete.
    fn missing(&self) -> Vec<&(Download, PathBuf)> {
        self.files
            .iter()
            .filter(|(_, path)| !path.is_file())
            .collect()
    }

    pub fn missing_bytes(&self) -> u64 {
        self.missing()
            .iter()
            .map(|(download, _)| download.bytes)
            .sum()
    }

    pub fn readiness(&self) -> Readiness {
        if let Some(Err(e)) = self.processor.map(cpu::check) {
            return unsupported(e.to_string());
        }
        match self.missing_bytes() {
            0 => Readiness::Ready,
            bytes => Readiness::NeedsDownload { bytes: Some(bytes) },
        }
    }

    /// Fetches the missing files. Each fills its share of the progress, by bytes.
    pub fn fetch(&self, progress: &Progress) -> Result<()> {
        let missing = self.missing();
        let total = missing.iter().map(|(d, _)| d.bytes).sum::<u64>().max(1) as f32;
        let mut done = 0;
        for (download, path) in missing {
            let (start, share) = (done as f32 / total, download.bytes as f32 / total);
            progress.part(start, share, |part| download.fetch(path, part))?;
            done += download.bytes;
        }
        progress.report(1.0);
        Ok(())
    }

    /// Runs `load` once every file is there and the processor can run it, so a missing file or
    /// an older processor is an error instead of a failure inside native code.
    pub fn load<T>(&self, load: impl FnOnce() -> Result<T>) -> Result<T> {
        self.readiness().into_result()?;
        load()
    }
}

/// True when the server sent the rest of the file from `have`, not the whole file again.
fn resumes(reply: &ureq::http::Response<ureq::Body>, have: u64) -> bool {
    if have == 0 || reply.status() != 206 {
        return false;
    }
    reply
        .headers()
        .get("content-range")
        .and_then(|range| range.to_str().ok())
        .is_some_and(|range| range.starts_with(&format!("bytes {have}-")))
}

/// Opens the part to go on writing it, locked so another app cannot write it at the same time.
fn open_part(part: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(part)
        .map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(failed(
            "another OpenLang is downloading this model, try again once it is done",
        )),
        Err(fs::TryLockError::Error(e)) => Err(failed(e)),
    }
}

/// Reads `source` to its end and returns its sha256, writing it to `copy` on the way.
fn hash(mut source: impl Read, copy: Option<&Path>) -> Result<String> {
    let mut copy = copy.map(File::create).transpose().map_err(failed)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; BUFFER];
    loop {
        let n = source.read(&mut buffer).map_err(failed)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        if let Some(copy) = &mut copy {
            copy.write_all(&buffer[..n]).map_err(failed)?;
        }
    }
    if let Some(copy) = copy {
        copy.sync_all().map_err(failed)?;
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// The files being downloaded by this app, so one file is downloaded once at a time.
static DOWNLOADING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
static DOWNLOADED: Condvar = Condvar::new();

struct Owner(PathBuf);

impl Owner {
    /// Waits while another download of `path` runs. A halt stops the wait, not the other one.
    fn take(path: &Path, progress: &Progress) -> Result<Self> {
        let mut downloading = downloads();
        while downloading.contains(path) {
            if let Some(halt) = progress.halt() {
                return Err(halted(halt, path));
            }
            downloading = DOWNLOADED
                .wait_timeout(downloading, WAIT_CHECK)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        downloading.insert(path.to_owned());
        Ok(Self(path.to_owned()))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        downloads().remove(&self.0);
        DOWNLOADED.notify_all();
    }
}

fn downloads() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    DOWNLOADING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Gives a verified `part` its final name, but never replaces a file that already has it: that
/// one is verified too, and someone may be opening it. On Windows, replacing a file fails an
/// `fopen` of it made at that moment (whisper.cpp then cannot load its model). A hard link
/// fails when `path` exists, atomically; a file system without hard links gets a rename.
fn place(part: &Path, path: &Path) -> Result<()> {
    if fs::hard_link(part, path).is_ok() || path.is_file() {
        return Ok(());
    }
    fs::rename(part, path).or_else(|e| {
        if path.is_file() {
            Ok(())
        } else {
            Err(failed(e))
        }
    })
}

/// Removes, in `directory` and every folder below it, what downloads left behind that no one
/// will go on with. Links are never followed.
pub fn remove_stale_parts(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            remove_stale_parts(&path);
        } else if kind.is_file() && is_stale(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

fn is_stale(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if name.ends_with(".unpack") {
        return !name.ends_with(&unpacking());
    }
    let Some(stem) = name.strip_suffix(".part") else {
        return false;
    };
    if is_numbered(stem) {
        return true;
    }
    let finished = path.with_file_name(stem).is_file();
    (finished || unused_for(path, PART_KEPT)) && !in_use(path)
}

/// Older versions named a part `<file>.<process>-<count>.part` and never went on with it.
fn is_numbered(stem: &str) -> bool {
    let Some((_, tail)) = stem.rsplit_once('.') else {
        return false;
    };
    let Some((process, count)) = tail.split_once('-') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(process) && digits(count)
}

fn unused_for(path: &Path, age: Duration) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|idle| idle > age)
}

/// True while another app writes the part.
fn in_use(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("openlang-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn a_bundle_needs_only_the_files_not_there() {
        let directory = folder("bundle");
        let file = |name: &str, bytes| {
            let download = Download {
                url: "http://127.0.0.1:9/missing".into(),
                bytes,
                sha256: "",
                gzip: false,
            };
            (download, directory.join(name))
        };
        fs::write(directory.join("there.bin"), b"").unwrap();
        let bundle: Bundle = [file("there.bin", 10), file("missing.bin", 20)]
            .into_iter()
            .collect();
        assert_eq!(bundle.missing_bytes(), 20);
        assert_eq!(
            bundle.readiness(),
            Readiness::NeedsDownload { bytes: Some(20) }
        );
        assert!(bundle.fetch(&Progress::silent()).is_err());

        let complete: Bundle = [file("there.bin", 10)].into_iter().collect();
        assert_eq!(complete.readiness(), Readiness::Ready);
        let finished = std::cell::Cell::new(0.0);
        let report = |done| finished.set(done);
        let flag = openlang_core::ports::HaltFlag::default();
        complete.fetch(&Progress::new(&report, &flag)).unwrap();
        assert_eq!(finished.get(), 1.0);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn a_finished_download_never_replaces_the_file() {
        let directory = folder("place");
        let path = directory.join("model.bin");
        let part = directory.join("model.bin.part");
        fs::write(&part, "first").unwrap();
        place(&part, &path).unwrap();
        // As `finish` does: a linked part shares the file.
        fs::remove_file(&part).unwrap();
        fs::write(&part, "second").unwrap();
        // Held open, as a model being loaded is.
        let reader = File::open(&path).unwrap();
        place(&part, &path).unwrap();
        drop(reader);
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn only_parts_no_one_goes_on_with_are_removed() {
        let directory = folder("parts");
        let nested = directory.join("en-id");
        fs::create_dir_all(&nested).unwrap();
        let mine = format!("model.bin{}", unpacking());
        for name in [
            "fresh.bin.part",
            "done.bin",
            "done.bin.part",
            "old.bin.part",
            "model.bin.1-0.part",
            "model.bin.1.unpack",
            mine.as_str(),
            "ggml-base.bin",
        ] {
            fs::write(nested.join(name), b"").unwrap();
        }
        let month_ago = SystemTime::now() - PART_KEPT - Duration::from_secs(60);
        File::options()
            .write(true)
            .open(nested.join("old.bin.part"))
            .unwrap()
            .set_modified(month_ago)
            .unwrap();
        remove_stale_parts(&directory);
        let mut left: Vec<_> = fs::read_dir(&nested)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        let mut expected = vec![
            "done.bin".to_owned(),
            "fresh.bin.part".to_owned(),
            "ggml-base.bin".to_owned(),
            mine,
        ];
        expected.sort();
        assert_eq!(left, expected);
        let _ = fs::remove_dir_all(directory);
    }
}
