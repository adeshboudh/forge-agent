//! A tiny HTTP server that replays canned responses and records requests.

#[allow(dead_code, reason = "only the terminal tests use it")]
pub mod tty;

use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
pub struct Seen {
    /// Request line and headers, lower-cased.
    #[allow(dead_code, reason = "not every test binary reads it")]
    pub head: String,
    #[allow(dead_code, reason = "not every test binary reads it")]
    pub body: Value,
}

pub struct Mock {
    pub url: String,
    #[allow(dead_code, reason = "not every test binary reads it")]
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

pub async fn serve(responses: Vec<(u16, String)>) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let record = seen.clone();

    tokio::spawn(async move {
        for (status, body) in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head, length, start) = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0, "client hung up");
                data.extend_from_slice(&chunk[..n]);
                if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .map_or(0, |v| v.parse::<usize>().unwrap());
                    break (head, length, end + 4);
                }
            };
            while data.len() < start + length {
                let n = socket.read(&mut chunk).await.unwrap();
                data.extend_from_slice(&chunk[..n]);
            }
            record.lock().unwrap().push(Seen {
                head,
                body: serde_json::from_slice(&data[start..]).unwrap_or(Value::Null),
            });
            let kind = if ["data:", "event:", ":"].iter().any(|start| body.starts_with(start)) {
                "text/event-stream"
            } else {
                "application/json"
            };
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    Mock { url, seen }
}

/// What a program started with an empty environment still needs to run.
///
/// Tests clear the environment so the host's settings cannot leak in. Unix
/// programs run fine with nothing. On Windows a program with no `SystemRoot`
/// cannot open a socket, and with no `PATH` the shell cannot find `touch` or
/// `ls`. These carry no settings, only the machine's plumbing.
#[allow(dead_code)]
pub fn os_basics() -> Vec<(&'static str, std::ffi::OsString)> {
    ["SystemRoot", "PATH"]
        .into_iter()
        .filter(|_| cfg!(windows))
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
        .collect()
}
