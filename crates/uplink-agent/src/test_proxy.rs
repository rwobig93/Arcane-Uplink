//! A recording HTTP proxy on loopback, and the settings and resolvers that
//! lead to it. Also compiled into the `proxy_environment` test.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use uplink_core::net_guard::{
    BypassList, GuardError, HostResolver, ProxyLogin, ProxyServer, ProxySetting,
};

/// Keeps the head of every request it gets and answers each with the reply
/// chosen for its first line. It opens no connection of its own.
pub struct RecordingProxy {
    address: SocketAddr,
    heads: Arc<Mutex<Vec<String>>>,
}

impl RecordingProxy {
    pub fn start(reply: impl Fn(&str) -> Vec<u8> + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let heads = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&heads);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let Some((mut stream, head)) = Self::read_head(stream) else {
                    continue;
                };
                let answer = reply(head.lines().next().unwrap_or_default());
                seen.lock().expect("heads").push(head);
                let _ = stream.write_all(&answer);
            }
        });
        Self { address, heads }
    }

    /// A proxy that opens no connection for anyone.
    pub fn refusing() -> Self {
        Self::start(|_| Self::response("502 Bad Gateway", "", b""))
    }

    pub fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
            body.len()
        );
        [head.as_bytes(), body].concat()
    }

    fn read_head(mut stream: TcpStream) -> Option<(TcpStream, String)> {
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let mut head = Vec::new();
        let mut buffer = [0u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            match stream.read(&mut buffer) {
                Ok(read) if read > 0 => head.extend_from_slice(&buffer[..read]),
                _ => return None,
            }
        }
        Some((stream, String::from_utf8_lossy(&head).into_owned()))
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    pub fn setting(&self, bypass: &[&str]) -> ProxySetting {
        ProxySetting::Manual {
            server: ProxyServer::parse(&self.url()).expect("proxy address"),
            bypass: BypassList::parse(bypass).expect("bypass list"),
        }
    }

    pub fn setting_with_login(&self, username: &str, password: &str) -> ProxySetting {
        let login = ProxyLogin::new(username, password).expect("login");
        ProxySetting::Manual {
            server: ProxyServer::parse(&self.url())
                .expect("proxy address")
                .with_login(login),
            bypass: BypassList::default(),
        }
    }

    pub fn heads(&self) -> Vec<String> {
        self.heads.lock().expect("heads").clone()
    }

    /// The first line of each request without the HTTP version.
    pub fn requests(&self) -> Vec<String> {
        self.heads()
            .iter()
            .filter_map(|head| head.lines().next())
            .map(|line| line.trim_end_matches(" HTTP/1.1").to_string())
            .collect()
    }
}

/// Answers from a table; every other name does not resolve.
#[derive(Default)]
pub struct Names(HashMap<&'static str, IpAddr>);

impl Names {
    pub fn unknown() -> Arc<Self> {
        Arc::default()
    }

    pub fn known(names: &[(&'static str, &str)]) -> Arc<Self> {
        let table = names
            .iter()
            .map(|(name, address)| (*name, address.parse().expect("address")))
            .collect();
        Arc::new(Self(table))
    }
}

#[async_trait]
impl HostResolver for Names {
    async fn lookup(&self, host: &str, _port: u16) -> Result<Vec<IpAddr>, GuardError> {
        self.0
            .get(host)
            .map(|address| vec![*address])
            .ok_or(GuardError::ResolutionFailed)
    }
}
