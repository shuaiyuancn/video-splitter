//! Sends the small files to rallylog, which then looks for the rallies itself.

use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};

const BOUNDARY: &str = "video-splitter-7c1f0b52d94e4a6f";

/// A rallylog that has answered.
pub struct Rallylog {
    agent: Agent,
    address: String,
}

impl Rallylog {
    /// Checks that rallylog is at this address, so that a wrong one is noticed
    /// before the long work starts.
    pub fn connect(address: &str) -> Result<Self> {
        // Home servers often use a certificate that only this computer trusts.
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent: Agent = Agent::config_builder()
            .tls_config(tls)
            .proxy(None)
            .timeout_connect(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .build()
            .into();
        let address = complete(address);
        let failed = || format!("Could not reach rallylog at {address}");
        let mut answer = agent
            .get(format!("{address}/healthz"))
            .config()
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .call()
            .with_context(failed)?;
        let text = answer.body_mut().read_to_string().with_context(failed)?;
        ensure!(
            answer.status().is_success() && text.trim() == "ok",
            "{address} answers, but not as rallylog"
        );
        // The address may have led to another one, such as from http to https.
        // Uploads do not follow that by themselves.
        let address = match ureq::ResponseExt::get_uri(&answer).to_string() {
            uri if uri.ends_with("/healthz") => uri.trim_end_matches("/healthz").to_owned(),
            _ => address,
        };
        Ok(Self { agent, address })
    }

    /// Uploads a session and has it analysed. It is named after the file.
    pub fn send(&self, path: &Path, cancel: &AtomicBool, progress: impl Fn(f64)) -> Result<()> {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let sent = self.upload(path, &name, cancel, progress);
        if cancel.load(Ordering::Relaxed) {
            bail!("The upload was cancelled");
        }
        sent.with_context(|| format!("Could not send {name} to rallylog"))
    }

    fn upload(
        &self,
        path: &Path,
        title: &str,
        cancel: &AtomicBool,
        progress: impl Fn(f64),
    ) -> Result<()> {
        let field =
            |name: &str| format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"");
        let head = format!(
            "{}\r\n\r\n{title}\r\n{}\r\n\r\non\r\n{}; filename=\"session.mp4\"\r\n\
             Content-Type: video/mp4\r\n\r\n",
            field("title"),
            field("find_rallies"),
            field("video"),
        );
        let tail = format!("\r\n--{BOUNDARY}--\r\n");
        let file = File::open(path)?;
        let length = head.len() as u64 + file.metadata()?.len() + tail.len() as u64;
        let mut body = Watched {
            from: Cursor::new(head).chain(file).chain(Cursor::new(tail)),
            read: 0,
            cancel,
            progress: |read| progress(read as f64 / length as f64),
        };
        let answer = self
            .agent
            .post(format!("{}/games", self.address))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .header("Content-Length", length.to_string())
            .config()
            .max_redirects(0)
            .build()
            .send(ureq::SendBody::from_reader(&mut body))?;
        // rallylog answers with the page of the new game.
        let game = answer.headers().get("location");
        let game = game.and_then(|to| to.to_str().ok()).unwrap_or_default();
        ensure!(
            answer.status().is_redirection() && game.contains("/games/"),
            "It answered {}",
            answer.status()
        );
        Ok(())
    }
}

/// Adds what people leave out when they type an address.
pub fn complete(address: &str) -> String {
    let address = address.trim().trim_end_matches('/');
    if address.contains("://") {
        address.to_owned()
    } else {
        format!("http://{address}")
    }
}

/// Reports how much was read, and stops when the user cancels.
struct Watched<'a, R, P> {
    from: R,
    read: u64,
    cancel: &'a AtomicBool,
    progress: P,
}

impl<R: Read, P: Fn(u64)> Read for Watched<'_, R, P> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("cancelled"));
        }
        let count = self.from.read(buffer)?;
        self.read += count as u64;
        (self.progress)(self.read);
        Ok(count)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};

    /// Answers one connection after another and passes on what each one sent.
    pub fn server(answers: Vec<&'static str>) -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            for answer in answers {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let lower = line.to_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    request += &line;
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                request += &String::from_utf8_lossy(&body);
                let _ = sender.send(request);
                reader.get_mut().write_all(answer.as_bytes()).unwrap();
            }
        });
        (address, receiver)
    }

    pub const HEALTHY: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    pub const CREATED: &str = "HTTP/1.1 303 See Other\r\nLocation: /games/7\r\n\
                               Content-Length: 0\r\nConnection: close\r\n\r\n";
    pub const FULL_DISK: &str = "HTTP/1.1 500 Internal Server Error\r\n\
                                 Content-Length: 0\r\nConnection: close\r\n\r\n";

    fn file(test: &str) -> std::path::PathBuf {
        let name = format!("match_01 {test} {}.mp4", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, "the picture").unwrap();
        path
    }

    #[test]
    fn a_session_is_sent_as_the_upload_form_would() {
        let path = file("form");
        let (address, requests) = server(vec![HEALTHY, CREATED]);
        let rallylog = Rallylog::connect(&address).unwrap();
        assert!(requests.recv().unwrap().starts_with("GET /healthz "));
        let last = std::cell::Cell::new(0.0);
        rallylog
            .send(&path, &AtomicBool::new(false), |part| last.set(part))
            .unwrap();
        assert_eq!(last.get(), 1.0);
        let request = requests.recv().unwrap();
        assert!(request.starts_with("POST /games "));
        let title = path.file_stem().unwrap().to_str().unwrap();
        assert!(request.contains(&format!("name=\"title\"\r\n\r\n{title}\r\n")));
        assert!(request.contains("name=\"find_rallies\"\r\n\r\non\r\n"));
        assert!(request.contains("video/mp4\r\n\r\nthe picture\r\n--"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn problems_are_reported() {
        let path = file("problems");
        let (address, _requests) = server(vec![HEALTHY, FULL_DISK]);
        let rallylog = Rallylog::connect(&address).unwrap();
        let sent = rallylog.send(&path, &AtomicBool::new(false), |_| {});
        assert!(format!("{:#}", sent.unwrap_err()).contains("500"));
        // Cancelling stops before the file has gone out.
        let sent = rallylog.send(&path, &AtomicBool::new(true), |_| {});
        assert!(format!("{:#}", sent.unwrap_err()).contains("cancelled"));
        std::fs::remove_file(path).unwrap();

        let (address, _requests) = server(vec![CREATED.replace("303 See Other", "404 No").leak()]);
        let other = Rallylog::connect(&address).err().unwrap();
        assert!(other.to_string().contains("not as rallylog"));
    }

    #[test]
    fn addresses_are_completed() {
        assert_eq!(complete(" server:8088/ "), "http://server:8088");
        assert_eq!(
            complete("https://rallylog.example"),
            "https://rallylog.example"
        );
    }
}
