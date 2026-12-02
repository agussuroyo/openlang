//! Saved conversations: one `<start in unix ms>.jsonl` per session, one finished line per row.

use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use openlang_core::{Error, Result, domain::Speaker};
use serde::{Deserialize, Serialize};

/// One finished line as it is stored and sent to the window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "HistoryLine"))]
pub struct Entry {
    /// When the speech began, in unix milliseconds.
    pub at: u64,
    pub speaker: Option<Speaker>,
    /// `None` when it was not known.
    pub language: Option<String>,
    pub text: String,
    pub translation: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "HistorySession"))]
pub struct Summary {
    /// The file name without `.jsonl`, also the session's start in unix milliseconds.
    pub id: String,
    pub started_at: u64,
    /// From the start to the latest spoken line.
    pub length_ms: u64,
    pub lines: usize,
    /// Why the file cannot be read, when it cannot.
    pub problem: Option<String>,
}

const EXTENSION: &str = "jsonl";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Only names this store made are accepted, so an id can never point outside its folder.
    fn path(&self, id: &str) -> Result<PathBuf> {
        if !is_id(id) {
            return Err(Error::Config(format!("no saved session named {id:?}")));
        }
        Ok(self.dir.join(format!("{id}.{EXTENSION}")))
    }

    pub fn append(&self, session: u64, entry: &Entry) -> Result<()> {
        fs::create_dir_all(&self.dir).map_err(failed)?;
        let mut row = serde_json::to_vec(entry).map_err(failed)?;
        row.push(b'\n');
        // Opened per line, so a file deleted while listening simply starts again.
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path(&session.to_string())?)
            .and_then(|mut f| f.write_all(&row))
            .map_err(failed)
    }

    /// Newest first. A file that cannot be read is still listed, with why.
    pub fn sessions(&self) -> Result<Vec<Summary>> {
        let mut all: Vec<Summary> = self
            .ids()?
            .into_iter()
            .map(|(id, started_at)| self.summary(id, started_at))
            .collect();
        all.sort_by_key(|s| std::cmp::Reverse(s.started_at));
        Ok(all)
    }

    fn summary(&self, id: String, started_at: u64) -> Summary {
        let read = self.read(&id);
        let entries = read.as_deref().unwrap_or_default();
        let latest = entries.iter().map(|e| e.at).max().unwrap_or(started_at);
        Summary {
            length_ms: latest.saturating_sub(started_at),
            lines: entries.len(),
            problem: read.as_ref().err().map(ToString::to_string),
            id,
            started_at,
        }
    }

    /// Every saved session's id and start time.
    fn ids(&self) -> Result<Vec<(String, u64)>> {
        let dir = match fs::read_dir(&self.dir) {
            Ok(dir) => dir,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(failed(e)),
        };
        Ok(dir
            .filter_map(|f| f.ok())
            .filter_map(|f| started(&f.path()))
            .collect())
    }

    /// In the order the lines were spoken: lanes finish at different speeds, so rows are not.
    pub fn read(&self, id: &str) -> Result<Vec<Entry>> {
        let text = fs::read_to_string(self.path(id)?).map_err(failed)?;
        let mut entries: Vec<Entry> = text
            .lines()
            .filter(|row| !row.trim().is_empty())
            .enumerate()
            .map(|(i, row)| {
                serde_json::from_str(row)
                    .map_err(|e| Error::Config(format!("line {} cannot be read: {e}", i + 1)))
            })
            .collect::<Result<_>>()?;
        entries.sort_by_key(|e| e.at);
        Ok(entries)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        match fs::remove_file(self.path(id)?) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(failed(e)),
            _ => Ok(()),
        }
    }

    pub fn delete_all(&self) -> Result<()> {
        self.delete_each(self.ids()?.iter().map(|(id, _)| id.as_str()))
    }

    /// Goes on past a file that cannot be deleted; returns the first error.
    fn delete_each<'a>(&self, ids: impl Iterator<Item = &'a str>) -> Result<()> {
        let mut first = Ok(());
        for id in ids {
            if let Err(e) = self.delete(id)
                && first.is_ok()
            {
                first = Err(e);
            }
        }
        first
    }

    /// Writes a text export of one session into `dir`; returns where it went.
    pub fn export(&self, dir: &Path, id: &str, text: &str) -> Result<PathBuf> {
        self.path(id)?;
        let path = dir.join(format!("OpenLang history {id}.txt"));
        fs::write(&path, text).map_err(failed)?;
        Ok(path)
    }

    pub fn keep_days(&self, days: u32, now_ms: u64) -> Result<()> {
        let keep = DAY.as_millis() as u64 * u64::from(days);
        let oldest = now_ms.saturating_sub(keep);
        let ids = self.ids()?;
        let old = ids.iter().filter(|(_, started_at)| *started_at < oldest);
        self.delete_each(old.map(|(id, _)| id.as_str()))
    }
}

/// Only digits, so `+5` or `05x` never name a session.
fn is_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

/// The start time a history file is named after, or `None` for any other file.
fn started(path: &Path) -> Option<(String, u64)> {
    if path.extension()? != EXTENSION {
        return None;
    }
    let id = path.file_stem()?.to_str()?;
    if !is_id(id) {
        return None;
    }
    Some((id.to_owned(), id.parse().ok()?))
}

fn failed(e: impl std::fmt::Display) -> Error {
    Error::Config(format!("history: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> Store {
        let dir =
            std::env::temp_dir().join(format!("openlang-history-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store::new(dir)
    }

    fn entry(at: u64, text: &str) -> Entry {
        Entry {
            at,
            speaker: Some(Speaker::Person { number: 1 }),
            language: Some("en".into()),
            text: text.into(),
            translation: Some("Halo".into()),
        }
    }

    #[test]
    fn lines_are_listed_read_and_deleted() {
        let s = store("round-trip");
        assert!(s.sessions().unwrap().is_empty());
        s.append(1_000, &entry(1_500, "Hello")).unwrap();
        s.append(1_000, &entry(9_000, "Bye")).unwrap();
        s.append(20_000, &entry(20_000, "Later")).unwrap();
        let all = s.sessions().unwrap();
        assert_eq!(all[0].id, "20000");
        assert_eq!((all[1].lines, all[1].length_ms), (2, 8_000));
        assert_eq!(s.read("1000").unwrap()[1], entry(9_000, "Bye"));
        s.delete("1000").unwrap();
        assert_eq!(s.sessions().unwrap().len(), 1);
        s.delete_all().unwrap();
        assert!(s.sessions().unwrap().is_empty());
    }

    #[test]
    fn lines_saved_out_of_order_are_read_in_spoken_order() {
        let s = store("order");
        s.append(1_000, &entry(5_000, "Second")).unwrap();
        s.append(1_000, &entry(5_000, "Same time")).unwrap();
        s.append(1_000, &entry(2_000, "First")).unwrap();
        let read: Vec<_> = s
            .read("1000")
            .unwrap()
            .into_iter()
            .map(|e| e.text)
            .collect();
        assert_eq!(read, ["First", "Second", "Same time"]);
        assert_eq!(s.sessions().unwrap()[0].length_ms, 4_000);
        s.delete_all().unwrap();
    }

    #[test]
    fn a_broken_file_is_listed_with_why() {
        let s = store("broken");
        s.append(5, &entry(5, "Hello")).unwrap();
        fs::write(s.path("6").unwrap(), "{ not json\n").unwrap();
        let all = s.sessions().unwrap();
        assert!(all[0].problem.as_deref().unwrap().contains("line 1"));
        assert_eq!(all[1].problem, None);
        s.delete_all().unwrap();
    }

    #[test]
    fn ids_cannot_leave_the_folder() {
        let s = store("ids");
        assert!(s.read("../settings").is_err());
        assert!(s.delete("").is_err());
    }

    #[test]
    fn only_digit_names_are_sessions_and_one_stuck_file_stops_nothing() {
        let s = store("names");
        s.append(5, &entry(5, "Hello")).unwrap();
        fs::write(s.dir.join("+6.jsonl"), "").unwrap();
        fs::create_dir(s.dir.join("7.jsonl")).unwrap();
        s.append(8, &entry(8, "Bye")).unwrap();
        let ids: Vec<_> = s.sessions().unwrap().into_iter().map(|x| x.id).collect();
        assert_eq!(ids, ["8", "7", "5"]);
        assert!(s.delete_all().is_err());
        let left: Vec<_> = s.sessions().unwrap().into_iter().map(|x| x.id).collect();
        assert_eq!(left, ["7"]);
        fs::remove_dir_all(&s.dir).unwrap();
    }

    #[test]
    fn old_sessions_are_removed() {
        let s = store("retention");
        let day = DAY.as_millis() as u64;
        s.append(day, &entry(day, "Old")).unwrap();
        s.append(9 * day, &entry(9 * day, "New")).unwrap();
        s.keep_days(7, 10 * day).unwrap();
        let left: Vec<_> = s.sessions().unwrap().into_iter().map(|x| x.id).collect();
        assert_eq!(left, [(9 * day).to_string()]);
        s.delete_all().unwrap();
    }
}
