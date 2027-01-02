//! What the native `moq-metrics` makes of a data directory that a crash, another process or a bad disk left behind.
//!
//! `metrics_server.mjs` has the rest: what peers get over TLS, and that no answer lacks a sample after a kill.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// The end of a name that a file has until it is whole.
const STAGING: &str = ".tmp";

/// A directory of its own for each test, with certificates.
struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let test = std::env::current_exe().unwrap();
        let name = format!(
            "home-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let home = Self(test.parent().unwrap().join(name));
        fs::create_dir_all(home.certs()).unwrap();
        let made = Command::new("openssl")
            .args("req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout server.key -out server.pem -days 2 -subj /CN=localhost".split(' '))
            .current_dir(home.certs())
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        fs::copy(
            home.certs().join("server.pem"),
            home.certs().join("clients.pem"),
        )
        .unwrap();
        let digest = "0".repeat(64);
        let auth = format!(r#"{{"credentials":[{{"token_sha256":"{digest}","role":"system"}}]}}"#);
        fs::write(home.certs().join("auth.json"), auth).unwrap();
        home
    }
    fn certs(&self) -> PathBuf {
        self.0.join("certs")
    }
    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    fn command(&self, what: &str, more: &str) -> Command {
        let binary = std::env::var("MOQ_METRICS_BIN").expect("the path of moq-metrics");
        let mut command = Command::new(binary);
        command
            .env_clear()
            .arg(what)
            .args(["--listen", "127.0.0.1:0", "--durability", "frame-log"])
            .arg("--data-dir")
            .arg(self.data())
            .arg("--cert-dir")
            .arg(self.certs())
            .args(more.split_whitespace())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Starts one, and comes back once it is ready.
    fn start(&self, what: &str, more: &str) -> Server {
        let mut child = self.command(what, more).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        if !line.contains("ready on port") {
            let mut said = String::new();
            child.stderr.take().unwrap().read_to_string(&mut said).ok();
            panic!("{line}{said}");
        }
        Server(child)
    }

    /// Runs one that has to refuse, and gives what it says.
    fn refuses(&self) -> String {
        let output = self.command("serve", "").output().unwrap();
        let said = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{said}");
        said
    }

    /// Leaves the directory as a kill does, with some of the load in blocks and at least so many bytes in the log.
    fn crash(&self, more: &str) {
        let is_enough = || {
            let files = self.files();
            let has = |end: &str| files.keys().any(|name| name.ends_with(end));
            let (_, log) = self.last_segment().unwrap_or_default();
            let is_flushed = has(".blk") && has(".flush") && has("log/checkpoint");
            (more.is_empty() || is_flushed) && log.len() > 6000
        };
        let load = "--soak-series 40 --soak-tenants 2 --soak-every-ms 20 --soak-seconds 60 --soak-readers 0";
        let began = Instant::now();
        // A flush may empty the log right before the kill, so what the kill left is what counts.
        while !is_enough() {
            let mut server = self.start("soak", &format!("{load} {more}"));
            while !is_enough() {
                assert!(
                    began.elapsed() < Duration::from_secs(60),
                    "nothing is stored"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            server.0.kill().unwrap();
            server.0.wait().unwrap();
        }
    }

    /// Everything below the data directory.
    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        fn add(root: &Path, at: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
            for entry in fs::read_dir(at).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    add(root, &path, files);
                } else if let Ok(bytes) = fs::read(&path) {
                    let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                    files.insert(name.to_owned(), bytes);
                }
            }
        }
        let mut files = BTreeMap::new();
        add(&self.data(), &self.data(), &mut files);
        files
    }

    fn last_segment(&self) -> Option<(String, Vec<u8>)> {
        self.files()
            .into_iter()
            .rfind(|(name, _)| name.starts_with("log/") && name.ends_with(".log"))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

struct Server(Child);

impl Server {
    /// Asks it to end, as systemd does.
    fn stop(mut self) {
        let id = self.0.id().to_string();
        assert!(Command::new("kill").arg(&id).status().unwrap().success());
        assert_eq!(self.0.wait().unwrap().code(), Some(0));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

#[test]
fn only_one_process_has_a_directory() {
    let home = Home::new();
    let first = home.start("serve", "");
    let before = home.files();
    let said = home.refuses();
    assert!(said.contains("can't bring back the store"), "{said}");
    assert_eq!(home.files(), before);
    first.stop();
    home.start("serve", "").stop();
}

/// Only the last record can be cut off, and that one was never acknowledged.
#[test]
fn a_record_that_was_cut_off_is_dropped() {
    let home = Home::new();
    home.crash("");
    let (name, log) = home.last_segment().unwrap();
    let path = home.data().join(&name);
    for lost in [1, 7, 100] {
        fs::write(&path, &log[..log.len() - lost]).unwrap();
        // It is all in blocks after that.
        home.start("serve", "").stop();
        assert_eq!(home.last_segment(), None);
        for entry in ["log", "blocks"] {
            fs::remove_dir_all(home.data().join(entry)).unwrap();
        }
        fs::create_dir(home.data().join("log")).unwrap();
        fs::write(&path, &log).unwrap();
    }
}

/// Whatever was acknowledged and can't be read stops the start, and stays as it is for whoever looks into it.
#[test]
fn damage_is_never_taken_for_a_crash() {
    let home = Home::new();
    home.crash("--flush-ms 500 --hot-ms 120000");
    let clean = home.files();
    let ends = [".log", ".flush", "checkpoint"];
    for end in ends {
        let (name, bytes) = clean
            .iter()
            .rfind(|(name, _)| name.starts_with("log/") && name.ends_with(end))
            .unwrap();
        for at in [9, bytes.len() / 3, bytes.len() / 2] {
            let mut bad = bytes.clone();
            bad[at] ^= 0x10;
            fs::write(home.data().join(name), &bad).unwrap();
            let before = home.files();
            let said = home.refuses();
            assert!(said.contains("can't bring back the store"), "{said}");
            // It may still finish a flush that the kill cut off, and that takes nothing away.
            let after = home.files();
            for (kept, bytes) in &before {
                let is_open = kept.ends_with(STAGING) || kept == "log/checkpoint" && kept != name;
                assert!(
                    is_open || after.get(kept) == Some(bytes),
                    "{name} at {at} changed {kept}"
                );
            }
        }
        fs::write(home.data().join(name), bytes).unwrap();
    }
    // A file of somebody else stops it too, and then not even the server's own half-written ones go.
    let staged = home.data().join("log/checkpoint.tmp");
    fs::write(&staged, "half").unwrap();
    for name in ["notes.txt", "notes.tmp", "1.flush.tmp", "lock.tmp"] {
        let stray = home.data().join("log").join(name);
        fs::write(&stray, "mine").unwrap();
        let said = home.refuses();
        assert!(said.contains("can't bring back the store"), "{said}");
        assert_eq!(fs::read(&stray).unwrap(), b"mine");
        assert!(staged.exists(), "{name}");
        fs::remove_file(&stray).unwrap();
    }
    // It was all there is wrong with it.
    home.start("serve", "").stop();
}

/// A start takes away what the server itself left half written, and nothing that only looks like it.
#[test]
fn only_its_own_half_written_files_are_removed() {
    let home = Home::new();
    let number = "00000000000000000007";
    let put = |names: &[String]| {
        for name in names {
            let path = home.data().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "mine").unwrap();
        }
    };
    let own = [
        "log/checkpoint.tmp".to_owned(),
        format!("log/{number}.flush.tmp"),
        format!("blocks/acme/{number}.expired.tmp"),
        format!("blocks/acme/raw/{number}.tmp"),
        format!("blocks/acme/1m/{number}.tmp"),
        format!("blocks/acme/1h/{number}.tmp"),
    ];
    let others = [
        "blocks/archive/exports/report.tmp".to_owned(),
        format!("blocks/archive/exports/{number}.tmp"),
        "blocks/acme/raw/report.tmp".to_owned(),
        "blocks/acme/raw/7.tmp".to_owned(),
        format!("blocks/acme/{number}.tmp"),
        "blocks/acme/7.expired.tmp".to_owned(),
        format!("blocks/acme/raw/{number}.tmp.old"),
    ];
    put(&own);
    put(&others);
    home.start("serve", "").stop();
    let files = home.files();
    for name in &own {
        assert!(!files.contains_key(name), "{name}");
    }
    for name in &others {
        assert_eq!(
            files.get(name).map(Vec::as_slice),
            Some(&b"mine"[..]),
            "{name}"
        );
    }
}
