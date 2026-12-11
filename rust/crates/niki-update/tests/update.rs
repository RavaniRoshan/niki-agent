//! `niki update` end to end: a real HTTP client against a loopback release.
//!
//! The server answers with the same shapes GitHub publishes — a release
//! object, a `SHA256SUMS` file and a `.tar.gz` — so the download, the digest
//! check, the unpack and the replacement of a running executable are all
//! exercised for real. Nothing here reaches the network.

use std::io::{Read, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::path::{Path, PathBuf};

use niki_update::{HttpFetch, Outcome, Target, check, current_version};
#[cfg(unix)]
use niki_update::{Installation, install};
use semver::Version;
use sha2::{Digest, Sha256};

/// A loopback release server.
struct Server {
    base: String,
    _thread: std::thread::JoinHandle<()>,
}

impl Server {
    /// Bind a port, then let `build` name the feed and every asset using it.
    fn serve(
        build: impl FnOnce(&str) -> (String, Vec<(String, Vec<u8>)>) + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let port = listener
            .local_addr()
            .expect("read the bound address")
            .port();
        let base = format!("http://127.0.0.1:{port}");
        let (feed, assets) = build(&base);
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let request = read_request(&mut stream);
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let (status, body) = if path == "/releases/latest" {
                    (200, feed.clone().into_bytes())
                } else {
                    let name = path.rsplit('/').next().unwrap_or_default();
                    match assets.iter().find(|(asset, _)| asset == name) {
                        Some((_, body)) => (200, body.clone()),
                        None => (404, Vec::new()),
                    }
                };
                let head = format!(
                    "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    if status == 200 { "OK" } else { "Not Found" },
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        Self {
            base,
            _thread: thread,
        }
    }

    /// Serve version 2.8.0 with `binary` as the executable and `sums` as the
    /// digest file, for the archive named `archive_name`.
    fn release(archive_name: &str, binary: &[u8], sums: String) -> Self {
        let archive = archive_with(binary);
        let archive_name = archive_name.to_owned();
        Self::serve(move |base| {
            let feed = format!(
                r#"{{
                    "tag_name": "v2.8.0",
                    "assets": [
                        {{"name": "{archive_name}", "browser_download_url": "{base}/assets/{archive_name}"}},
                        {{"name": "SHA256SUMS", "browser_download_url": "{base}/assets/SHA256SUMS"}}
                    ]
                }}"#
            );
            (
                feed,
                vec![
                    (archive_name.clone(), archive),
                    ("SHA256SUMS".to_owned(), sums.into_bytes()),
                ],
            )
        })
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut byte = [0u8; 1];
    while stream.read(&mut byte).unwrap_or(0) == 1 {
        buffer.push(byte[0]);
        if buffer.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn archive_with(binary: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let encoder = flate2::write::GzEncoder::new(&mut out, flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(binary.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "niki-2.8.0-linux-x86_64/niki", binary)
            .expect("append the binary");
        builder.finish().expect("finish the archive");
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The digest file a correct release publishes.
fn sums_for(archive_name: &str, binary: &[u8]) -> String {
    format!(
        "{}  {archive_name}\n",
        hex(&Sha256::digest(archive_with(binary)))
    )
}

/// This platform's archive name for 2.8.0.
fn archive_name() -> String {
    Target::current()
        .expect("this platform is covered")
        .archive(&Version::parse("2.8.0").expect("version"))
}

/// A file standing in for the running executable.
#[cfg(unix)]
fn running(dir: &Path) -> PathBuf {
    let path = dir.join(if cfg!(windows) { "niki.exe" } else { "niki" });
    std::fs::write(&path, b"old binary").expect("write the running binary");
    path
}

#[cfg(unix)]
fn plan_install(server: &Server) -> niki_update::Plan {
    let fetch = HttpFetch::new().expect("build the client");
    let target = Target::current().expect("this platform is covered");
    match check(
        &Version::parse("2.7.0").expect("version"),
        &fetch,
        &server.base,
        &target,
    )
    .expect("check the feed")
    {
        Outcome::Newer(plan) => plan,
        other => panic!("2.8.0 over 2.7.0 must plan an install, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn a_newer_release_replaces_the_running_binary() {
    let dir = tempfile::tempdir().expect("temp dir");
    let executable = running(dir.path());
    let name = archive_name();
    let server = Server::release(&name, b"new binary", sums_for(&name, b"new binary"));

    let fetch = HttpFetch::new().expect("build the client");
    let plan = plan_install(&server);
    assert_eq!(plan.version, Version::parse("2.8.0").expect("version"));
    assert_eq!(plan.archive, name);

    let installation = install(&plan, &fetch, &executable).expect("install");
    let installed_at = match installation {
        Installation::Replaced { version, path } => {
            assert_eq!(version, Version::parse("2.8.0").expect("version"));
            assert_eq!(path, executable);
            executable.clone()
        }
        Installation::Staged { path, .. } => {
            // Windows cannot replace a running executable.
            assert!(
                std::env::consts::OS == "windows",
                "a unix install must replace in place, got {path:?}"
            );
            path
        }
    };
    assert_eq!(
        std::fs::read(&installed_at).expect("read the installed binary"),
        b"new binary".to_vec()
    );
    assert_eq!(
        std::fs::read(&executable).expect("read the running binary"),
        if cfg!(windows) {
            b"old binary".to_vec()
        } else {
            b"new binary".to_vec()
        }
    );
}

#[test]
fn the_same_version_is_up_to_date() {
    let name = archive_name();
    let server = Server::release(&name, b"new binary", sums_for(&name, b"new binary"));
    let fetch = HttpFetch::new().expect("build the client");
    let target = Target::current().expect("this platform is covered");
    let outcome = check(
        &Version::parse("2.8.0").expect("version"),
        &fetch,
        &server.base,
        &target,
    )
    .expect("check the feed");
    assert_eq!(
        outcome,
        Outcome::UpToDate {
            latest: Version::parse("2.8.0").expect("version")
        }
    );
}

#[cfg(unix)]
#[test]
fn a_tampered_archive_is_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().expect("temp dir");
    let executable = running(dir.path());
    let name = archive_name();
    let server = Server::release(
        &name,
        b"new binary",
        format!("{}  {name}\n", "0".repeat(64)),
    );

    let fetch = HttpFetch::new().expect("build the client");
    let plan = plan_install(&server);
    let error = install(&plan, &fetch, &executable).expect_err("must refuse a bad digest");
    assert!(format!("{error:#}").contains("checksum"), "{error:#}");
    assert_eq!(
        std::fs::read(&executable).expect("read the running binary"),
        b"old binary".to_vec(),
        "a refused install leaves the binary alone"
    );
    assert!(!dir.path().join("niki.new").exists());
}

#[cfg(unix)]
#[test]
fn a_release_without_a_sum_for_this_archive_is_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let executable = running(dir.path());
    let name = archive_name();
    let sums = format!("{}  some-other-archive.tar.gz\n", "1".repeat(64));
    let server = Server::release(&name, b"new binary", sums);

    let fetch = HttpFetch::new().expect("build the client");
    let plan = plan_install(&server);
    let error = install(&plan, &fetch, &executable).expect_err("must refuse");
    assert!(format!("{error:#}").contains("no entry"), "{error:#}");
    assert_eq!(
        std::fs::read(&executable).expect("read the running binary"),
        b"old binary".to_vec()
    );
}

#[test]
fn the_current_version_is_the_one_this_build_embeds() {
    assert_eq!(
        current_version().to_string(),
        env!("CARGO_PKG_VERSION"),
        "the update crate and the product share the workspace version"
    );
}
