//! Lightweight localhost HTTP server (`127.0.0.1:<port>`) for LED hooks and status queries.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use tracing::{debug, warn};

#[derive(Debug, Clone)]
pub enum DaemonCommand {
    LedOff,
    LedSolid { brightness: u8 },
    LedBreathe { slot: u8 },
    LedRaw { mode: u8, brightness: u8 },
}

#[derive(Debug, Clone, Default)]
pub struct DaemonStatus {
    pub connected: bool,
    pub mac: Option<String>,
    pub battery: Option<u8>,
    pub active_profile: String,
    pub mic_device: Option<String>,
}

impl DaemonStatus {
    pub fn to_json(&self) -> String {
        let mac = match &self.mac {
            Some(m) => format!("\"{}\"", escape_json(m)),
            None => "null".to_string(),
        };
        let battery = match self.battery {
            Some(b) => b.to_string(),
            None => "null".to_string(),
        };
        let mic_device = match &self.mic_device {
            Some(m) => format!("\"{}\"", escape_json(m)),
            None => "null".to_string(),
        };
        format!(
            "{{\"connected\":{},\"mac\":{mac},\"battery\":{battery},\"active_profile\":\"{}\",\"mic_device\":{mic_device}}}",
            self.connected,
            escape_json(&self.active_profile)
        )
    }
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

pub fn spawn_led_server(
    port: u16,
    tx: Sender<DaemonCommand>,
    status: Arc<Mutex<DaemonStatus>>,
) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("failed to bind LED control server on 127.0.0.1:{port}"))?;

    thread::spawn(move || {
        debug!(port, "LED control server listening on 127.0.0.1");
        for stream in listener.incoming() {
            match stream {
                Ok(mut sock) => {
                    if let Err(e) = handle_client(&mut sock, &tx, &status) {
                        debug!(error = %e, "HTTP request error");
                    }
                }
                Err(e) => {
                    warn!(error = %e, "LED server accept error");
                }
            }
        }
    });

    Ok(())
}

fn handle_client(
    stream: &mut TcpStream,
    tx: &Sender<DaemonCommand>,
    status: &Arc<Mutex<DaemonStatus>>,
) -> Result<()> {
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf)?;
    if n == 0 {
        return Ok(());
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };

    let (code, body) = match (method, path) {
        ("GET", "/status") => {
            let s = status.lock().unwrap().to_json();
            ("200 OK", s)
        }
        ("POST", "/led/off") => {
            let _ = tx.send(DaemonCommand::LedOff);
            ("200 OK", "{\"ok\":true,\"led\":\"off\"}".to_string())
        }
        ("POST", "/led/solid") => {
            let brightness = query_u8(query, "brightness").unwrap_or(2).min(7);
            let _ = tx.send(DaemonCommand::LedSolid { brightness });
            (
                "200 OK",
                format!("{{\"ok\":true,\"led\":\"solid\",\"brightness\":{brightness}}}"),
            )
        }
        ("POST", "/led/breathe") => {
            let slot = query_u8(query, "slot").unwrap_or(0).min(3);
            let _ = tx.send(DaemonCommand::LedBreathe { slot });
            (
                "200 OK",
                format!("{{\"ok\":true,\"led\":\"breathe\",\"slot\":{slot}}}"),
            )
        }
        ("POST", "/led/raw") => {
            let mode = query_u8(query, "mode").unwrap_or(2);
            let brightness = query_u8(query, "brightness").unwrap_or(2).min(7);
            let _ = tx.send(DaemonCommand::LedRaw { mode, brightness });
            (
                "200 OK",
                format!("{{\"ok\":true,\"led\":\"raw\",\"mode\":{mode},\"brightness\":{brightness}}}"),
            )
        }
        _ => ("404 Not Found", "{\"error\":\"not found\"}".to_string()),
    };

    let resp = format!(
        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn query_u8(query: &str, key: &str) -> Option<u8> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return v.parse::<u8>().ok();
            }
        }
    }
    None
}

/// Sends a POST request to the local daemon's HTTP LED server using stdlib TCP.
pub fn send_http_post(port: u16, path_and_query: &str) -> Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .with_context(|| format!("could not connect to vibekey daemon on 127.0.0.1:{port}"))?;
    let req = format!(
        "POST {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut resp = String::new();
    stream.read_to_string(&mut resp)?;
    Ok(resp)
}
