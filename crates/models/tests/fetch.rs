//! Downloads from a server on this computer: pause, resume, cancel and sharing one file.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    thread,
};

use flate2::{Compression, write::GzEncoder};
use openlang_core::{
    Error,
    ports::{Halt, HaltFlag, Progress},
};
use openlang_models::Download;
use sha2::{Digest, Sha256};

/// Serves one file, and remembers each `Range` it was asked for.
struct Server {
    url: String,
    ranges: Arc<Mutex<Vec<Option<u64>>>>,
}

impl Server {
    fn start(body: Vec<u8>, honours_range: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model", listener.local_addr().unwrap());
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let seen = ranges.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let from = read_range(&mut BufReader::new(&stream));
                seen.lock().unwrap().push(from);
                let reply = respond(&body, from.filter(|_| honours_range));
                // The client may hang up after a pause.
                let _ = stream.write_all(&reply);
            }
        });
        Self { url, ranges }
    }

    fn ranges(&self) -> Vec<Option<u64>> {
        self.ranges.lock().unwrap().clone()
    }
}

fn read_range(reader: &mut impl BufRead) -> Option<u64> {
    let mut from = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            return from;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("range: bytes=") {
            from = value.trim().trim_end_matches('-').parse().ok();
        }
    }
}

fn respond(body: &[u8], from: Option<u64>) -> Vec<u8> {
    let Some(from) = from else {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        return [head.as_bytes(), body].concat();
    };
    let length = body.len() as u64;
    if from >= length {
        return b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n".to_vec();
    }
    let rest = &body[from as usize..];
    let head = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{length}\r\n\r\n",
        rest.len(),
        length - 1
    );
    [head.as_bytes(), rest].concat()
}

fn model() -> Vec<u8> {
    (0..3_000_000u32).map(|i| (i % 251) as u8).collect()
}

/// Leaked, as checksums are pinned for the life of the app.
fn sha256(bytes: &[u8]) -> &'static str {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        .leak()
}

fn folder(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("openlang-fetch-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    directory
}

/// Files left in the folder of `path`.
fn files_beside(path: &std::path::Path) -> usize {
    fs::read_dir(path.parent().unwrap()).map_or(0, |entries| entries.count())
}

/// Where the second request asked to go on from.
fn resumed_from(server: &Server) -> u64 {
    let [None, Some(from)] = server.ranges()[..] else {
        panic!("not resumed: {:?}", server.ranges())
    };
    from
}

/// Fetches, asking `halt` once half the file arrived.
fn fetch_until_half(download: &Download, path: &std::path::Path, halt: Halt) -> Error {
    let flag = HaltFlag::default();
    let report = |done: f32| {
        if done >= 0.5 {
            flag.ask(halt);
        }
    };
    download
        .fetch(path, &Progress::new(&report, &flag))
        .unwrap_err()
}

#[test]
fn a_paused_download_goes_on_from_where_it_stopped() {
    let body = model();
    let server = Server::start(body.clone(), true);
    let path = folder("pause").join("model.bin");
    let sum = sha256(&body);
    let download = Download {
        url: server.url.clone(),
        bytes: body.len() as u64,
        sha256: sum,
        gzip: false,
    };
    assert!(matches!(
        fetch_until_half(&download, &path, Halt::Pause),
        Error::Paused(_)
    ));
    assert!(!path.exists());

    download.fetch(&path, &Progress::silent()).unwrap();
    assert_eq!(fs::read(&path).unwrap(), body);
    assert_eq!(files_beside(&path), 1, "only the model stays");
    let kept = resumed_from(&server);
    assert!(kept > 0 && kept < body.len() as u64, "kept {kept}");
    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_server_without_ranges_sends_it_all_again() {
    let body = model();
    let server = Server::start(body.clone(), false);
    let path = folder("no-range").join("model.bin");
    let sum = sha256(&body);
    let download = Download {
        url: server.url.clone(),
        bytes: body.len() as u64,
        sha256: sum,
        gzip: false,
    };
    fetch_until_half(&download, &path, Halt::Pause);
    download.fetch(&path, &Progress::silent()).unwrap();
    assert_eq!(fs::read(&path).unwrap(), body);
    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_cancelled_download_leaves_nothing() {
    let body = model();
    let server = Server::start(body.clone(), true);
    let path = folder("cancel").join("model.bin");
    let sum = sha256(&body);
    let download = Download {
        url: server.url.clone(),
        bytes: body.len() as u64,
        sha256: sum,
        gzip: false,
    };
    assert!(matches!(
        fetch_until_half(&download, &path, Halt::Cancel),
        Error::Cancelled(_)
    ));
    assert_eq!(files_beside(&path), 0);
    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn cancel_while_paused_throws_the_part_away_without_asking_the_server() {
    let body = model();
    let server = Server::start(body.clone(), true);
    let path = folder("cancel-paused").join("model.bin");
    let sum = sha256(&body);
    let download = Download {
        url: server.url.clone(),
        bytes: body.len() as u64,
        sha256: sum,
        gzip: false,
    };
    fetch_until_half(&download, &path, Halt::Pause);
    let flag = HaltFlag::default();
    flag.ask(Halt::Cancel);
    let error = download
        .fetch(&path, &Progress::new(&|_| {}, &flag))
        .unwrap_err();
    assert!(matches!(error, Error::Cancelled(_)));
    assert_eq!(files_beside(&path), 0);
    assert_eq!(server.ranges().len(), 1);
    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_packed_file_goes_on_and_is_stored_unpacked() {
    let body = model();
    let mut packer = GzEncoder::new(Vec::new(), Compression::fast());
    packer.write_all(&body).unwrap();
    let packed = packer.finish().unwrap();
    let server = Server::start(packed.clone(), true);
    let path = folder("gzip").join("model.bin");
    let sum = sha256(&body);
    let download = Download {
        url: server.url.clone(),
        bytes: packed.len() as u64,
        sha256: sum,
        gzip: true,
    };
    fetch_until_half(&download, &path, Halt::Pause);
    download.fetch(&path, &Progress::silent()).unwrap();
    assert_eq!(fs::read(&path).unwrap(), body);
    let left: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
    assert_eq!(left.len(), 1, "only the model stays");
    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_lost_connection_keeps_the_part_and_a_wrong_file_keeps_nothing() {
    let body = model();
    let server = Server::start(body.clone(), true);
    let path = folder("failures").join("model.bin");
    let wrong = Download {
        url: server.url.clone(),
        bytes: body.len() as u64,
        sha256: "0000",
        gzip: false,
    };
    fetch_until_half(&wrong, &path, Halt::Pause);
    let offline = Download {
        url: "http://127.0.0.1:9/missing".into(),
        ..wrong
    };
    assert!(offline.fetch(&path, &Progress::silent()).is_err());

    let wrong = Download {
        url: server.url.clone(),
        ..offline
    };
    assert!(wrong.fetch(&path, &Progress::silent()).is_err());
    assert!(
        resumed_from(&server) > 0,
        "the part outlived the lost connection"
    );
    assert_eq!(files_beside(&path), 0);
    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn one_file_wanted_twice_at_once_downloads_once() {
    let body = model();
    let server = Server::start(body.clone(), true);
    let path = folder("shared").join("model.bin");
    let sum = sha256(&body);
    let finished = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let download = Download {
                    url: server.url.clone(),
                    bytes: body.len() as u64,
                    sha256: sum,
                    gzip: false,
                };
                download.fetch(&path, &Progress::silent()).unwrap();
                finished.fetch_add(1, SeqCst);
            });
        }
    });
    assert_eq!(finished.load(SeqCst), 2);
    assert_eq!(server.ranges().len(), 1);
    assert_eq!(fs::read(&path).unwrap(), body);
    let _ = fs::remove_dir_all(path.parent().unwrap());
}
