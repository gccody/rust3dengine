//! JSON-RPC 2.0 transport over localhost TCP.
//!
//! * One JSON object per line (newline-delimited), UTF-8, max 16 MiB.
//! * The server binds `127.0.0.1` only.
//! * Unless authentication is disabled, a connection must first call
//!   `session.auth` with `{"token": "..."}`; the token is generated per
//!   editor session and written to `<project>/.ember/editor.json` together
//!   with the port so that local tools (`ember-ctl`) can connect.
//! * Requests are forwarded to the editor's main thread through
//!   [`RpcServer::poll`]; connection threads block until the main thread
//!   answers, so handlers always run with exclusive access to editor state.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Maximum accepted request line length.
pub const MAX_LINE: usize = 16 * 1024 * 1024;

/// Standard JSON-RPC error codes.
pub mod codes {
    /// Invalid JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// Not a valid request object.
    pub const INVALID_REQUEST: i64 = -32600;
    /// Unknown method.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// Invalid method parameters.
    pub const INVALID_PARAMS: i64 = -32602;
    /// Internal error.
    pub const INTERNAL_ERROR: i64 = -32603;
    /// Application error (operation failed).
    pub const APP_ERROR: i64 = -32000;
    /// Authentication required or failed.
    pub const UNAUTHORIZED: i64 = -32001;
}

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    /// Error code.
    pub code: i64,
    /// Human readable message.
    pub message: String,
    /// Optional structured details (e.g. compiler diagnostics).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// An error with a code and message.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Invalid params error.
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(codes::INVALID_PARAMS, message)
    }

    /// Application error.
    pub fn app(message: impl Into<String>) -> Self {
        Self::new(codes::APP_ERROR, message)
    }

    /// Attaches structured data.
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

/// A request waiting for the main thread to handle it.
#[derive(Debug)]
pub struct PendingRequest {
    /// Method name.
    pub method: String,
    /// Parameters (`null` if omitted).
    pub params: Value,
    reply: Sender<Result<Value, RpcError>>,
}

impl PendingRequest {
    /// Sends the result back to the client.
    pub fn respond(self, result: Result<Value, RpcError>) {
        // The client may have disconnected; that is not an error.
        let _ = self.reply.send(result);
    }
}

/// Builds the response line for a request id.
pub fn response_line(id: &Value, result: Result<Value, RpcError>) -> String {
    let obj = match result {
        Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    };
    obj.to_string()
}

/// Parsed request envelope.
#[derive(Debug, PartialEq)]
pub struct Envelope {
    /// Request id (`None` for notifications).
    pub id: Option<Value>,
    /// Method.
    pub method: String,
    /// Params.
    pub params: Value,
}

/// Parses one request line.
pub fn parse_request(line: &str) -> Result<Envelope, (Value, RpcError)> {
    let value: Value = serde_json::from_str(line).map_err(|e| {
        (
            Value::Null,
            RpcError::new(codes::PARSE_ERROR, format!("parse error: {e}")),
        )
    })?;
    let Value::Object(obj) = value else {
        return Err((
            Value::Null,
            RpcError::new(codes::INVALID_REQUEST, "request must be a JSON object"),
        ));
    };
    let id = obj.get("id").cloned();
    let id_for_err = id.clone().unwrap_or(Value::Null);
    if let Some(v) = &id
        && !(v.is_string() || v.is_number() || v.is_null())
    {
        return Err((
            Value::Null,
            RpcError::new(codes::INVALID_REQUEST, "invalid id"),
        ));
    }
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err((
            id_for_err,
            RpcError::new(codes::INVALID_REQUEST, "jsonrpc must be \"2.0\""),
        ));
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Err((
            id_for_err,
            RpcError::new(codes::INVALID_REQUEST, "missing method"),
        ));
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    if !(params.is_object() || params.is_array() || params.is_null()) {
        return Err((
            id_for_err,
            RpcError::invalid_params("params must be an object or array"),
        ));
    }
    Ok(Envelope {
        id,
        method: method.to_string(),
        params,
    })
}

/// Session information written for local clients.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// TCP port on 127.0.0.1.
    pub port: u16,
    /// Authentication token (empty when auth is disabled).
    pub token: String,
    /// Editor process id.
    pub pid: u32,
}

/// Generates a random 128-bit hex token from OS-seeded hashing state.
pub fn generate_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// The running server.
#[derive(Debug)]
pub struct RpcServer {
    addr: SocketAddr,
    token: Option<String>,
    rx: Receiver<PendingRequest>,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl RpcServer {
    /// Starts listening on `127.0.0.1:port` (`0` picks a free port).
    /// `token = None` disables authentication.
    pub fn start(port: u16, token: Option<String>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let (tx, rx) = channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = shutdown.clone();
        let thread_token = token.clone();
        let accept_thread = std::thread::Builder::new()
            .name("ember-rpc-accept".into())
            .spawn(move || accept_loop(listener, tx, thread_token, thread_shutdown))?;
        Ok(Self {
            addr,
            token,
            rx,
            shutdown,
            accept_thread: Some(accept_thread),
        })
    }

    /// The bound address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Session info for clients.
    pub fn session_info(&self) -> SessionInfo {
        SessionInfo {
            port: self.addr.port(),
            token: self.token.clone().unwrap_or_default(),
            pid: std::process::id(),
        }
    }

    /// Takes all requests that arrived since the last call (non-blocking).
    pub fn poll(&self) -> Vec<PendingRequest> {
        self.rx.try_iter().collect()
    }

    /// Waits up to `timeout` for the next request.
    pub fn wait(&self, timeout: Duration) -> Option<PendingRequest> {
        self.rx.recv_timeout(timeout).ok()
    }
}

impl Drop for RpcServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
    }
}

fn accept_loop(
    listener: TcpListener,
    tx: Sender<PendingRequest>,
    token: Option<String>,
    shutdown: Arc<AtomicBool>,
) {
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    log::warn!("rpc: too many connections; rejecting");
                    drop(stream);
                    continue;
                }
                active.fetch_add(1, Ordering::SeqCst);
                let tx = tx.clone();
                let token = token.clone();
                let shutdown = shutdown.clone();
                let active_conn = active.clone();
                let spawned = std::thread::Builder::new()
                    .name("ember-rpc-conn".into())
                    .spawn(move || {
                        if let Err(e) = serve_connection(stream, tx, token, shutdown) {
                            log::debug!("rpc connection closed: {e}");
                        }
                        active_conn.fetch_sub(1, Ordering::SeqCst);
                    });
                if let Err(e) = spawned {
                    active.fetch_sub(1, Ordering::SeqCst);
                    log::error!("cannot spawn rpc connection thread: {e}");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                log::warn!("rpc accept failed: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Maximum simultaneous client connections.
pub const MAX_CONNECTIONS: usize = 32;

/// Reads one `\n`-terminated line into `buf` (which may already hold a
/// partial line from an earlier timed-out read). Every read is bounded so a
/// client can never make the line exceed [`MAX_LINE`]. Returns `Ok(true)`
/// when a complete line (or the final unterminated line at EOF) is in `buf`,
/// `Ok(false)` on a clean EOF with nothing buffered.
fn read_line_bounded(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    shutdown: &AtomicBool,
) -> std::io::Result<bool> {
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let remaining = (MAX_LINE + 1).saturating_sub(buf.len()) as u64;
        match reader.by_ref().take(remaining).read_until(b'\n', buf) {
            Ok(0) => return Ok(!buf.is_empty()),
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e),
        }
        if buf.len() > MAX_LINE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request too large",
            ));
        }
        if buf.ends_with(b"\n") {
            return Ok(true);
        }
    }
}

fn serve_connection(
    stream: TcpStream,
    tx: Sender<PendingRequest>,
    token: Option<String>,
    shutdown: Arc<AtomicBool>,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut authed = token.is_none();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if !read_line_bounded(&mut reader, &mut buf, &shutdown)? {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&buf).trim().to_string();
        if line.is_empty() {
            continue;
        }
        let reply = handle_line(&line, &tx, token.as_deref(), &mut authed);
        if let Some(reply) = reply {
            writer.write_all(reply.as_bytes())?;
            writer.write_all(b"\n")?;
            writer.flush()?;
        }
    }
}

fn handle_line(
    line: &str,
    tx: &Sender<PendingRequest>,
    token: Option<&str>,
    authed: &mut bool,
) -> Option<String> {
    let env = match parse_request(line) {
        Ok(env) => env,
        Err((id, err)) => return Some(response_line(&id, Err(err))),
    };
    let id = env.id.clone();
    let respond = |result: Result<Value, RpcError>| id.as_ref().map(|id| response_line(id, result));
    if env.method == "session.auth" {
        let given = env
            .params
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or("");
        return match token {
            None => respond(Ok(json!({"authenticated": true}))),
            Some(t) if constant_time_eq(t.as_bytes(), given.as_bytes()) => {
                *authed = true;
                respond(Ok(json!({"authenticated": true})))
            }
            Some(_) => respond(Err(RpcError::new(codes::UNAUTHORIZED, "invalid token"))),
        };
    }
    if !*authed {
        return respond(Err(RpcError::new(
            codes::UNAUTHORIZED,
            "call session.auth with the token from .ember/editor.json first",
        )));
    }
    let (reply_tx, reply_rx) = channel();
    let pending = PendingRequest {
        method: env.method,
        params: env.params,
        reply: reply_tx,
    };
    if tx.send(pending).is_err() {
        return respond(Err(RpcError::new(
            codes::INTERNAL_ERROR,
            "editor is shutting down",
        )));
    }
    let result = reply_rx
        .recv()
        .unwrap_or_else(|_| Err(RpcError::new(codes::INTERNAL_ERROR, "request dropped")));
    respond(result)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A minimal synchronous client (used by `ember-ctl` and tests).
#[derive(Debug)]
pub struct RpcClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    next_id: u64,
}

impl RpcClient {
    /// Connects to `127.0.0.1:port`.
    pub fn connect(port: u16) -> std::io::Result<Self> {
        let stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(120)))?;
        let writer = stream.try_clone()?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
            next_id: 1,
        })
    }

    /// Sends a request and waits for its response.
    pub fn call(
        &mut self,
        method: &str,
        params: Value,
    ) -> std::io::Result<Result<Value, RpcError>> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.writer.write_all(req.to_string().as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "server closed connection",
            ));
        }
        let v: Value = serde_json::from_str(&line)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if let Some(err) = v.get("error") {
            let err: RpcError = serde_json::from_value(err.clone())
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            return Ok(Err(err));
        }
        Ok(Ok(v.get("result").cloned().unwrap_or(Value::Null)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serves requests on the calling thread while `f` runs on another.
    fn with_server<T: Send + 'static>(
        token: Option<String>,
        f: impl FnOnce(u16) -> T + Send + 'static,
    ) -> T {
        let server = RpcServer::start(0, token).unwrap();
        let port = server.addr().port();
        let client = std::thread::spawn(move || f(port));
        while !client.is_finished() {
            if let Some(req) = server.wait(Duration::from_millis(10)) {
                let result = match req.method.as_str() {
                    "echo" => Ok(req.params.clone()),
                    "fail" => Err(RpcError::app("nope").with_data(json!({"why": 1}))),
                    _ => Err(RpcError::new(codes::METHOD_NOT_FOUND, "unknown")),
                };
                req.respond(result);
            }
        }
        client.join().unwrap()
    }

    #[test]
    fn parse_valid_and_invalid_requests() {
        let env =
            parse_request(r#"{"jsonrpc":"2.0","id":1,"method":"m","params":{"a":1}}"#).unwrap();
        assert_eq!(env.method, "m");
        assert_eq!(env.id, Some(json!(1)));
        assert_eq!(env.params, json!({"a": 1}));
        let n = parse_request(r#"{"jsonrpc":"2.0","method":"n"}"#).unwrap();
        assert_eq!(n.id, None);
        assert_eq!(n.params, Value::Null);
        for (bad, code) in [
            ("not json", codes::PARSE_ERROR),
            ("[1,2]", codes::INVALID_REQUEST),
            (r#"{"id":1,"method":"m"}"#, codes::INVALID_REQUEST),
            (r#"{"jsonrpc":"2.0","id":1}"#, codes::INVALID_REQUEST),
            (
                r#"{"jsonrpc":"2.0","id":{},"method":"m"}"#,
                codes::INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"m","params":5}"#,
                codes::INVALID_PARAMS,
            ),
        ] {
            let (_, err) = parse_request(bad).unwrap_err();
            assert_eq!(err.code, code, "{bad}");
        }
    }

    #[test]
    fn response_lines() {
        let ok = response_line(&json!(3), Ok(json!({"x": 1})));
        assert_eq!(
            serde_json::from_str::<Value>(&ok).unwrap()["result"]["x"],
            1
        );
        let err = response_line(&json!("a"), Err(RpcError::app("bad")));
        let v: Value = serde_json::from_str(&err).unwrap();
        assert_eq!(v["error"]["code"], codes::APP_ERROR);
        assert_eq!(v["id"], "a");
        assert!(v["error"].get("data").is_none());
    }

    #[test]
    fn round_trip_without_auth() {
        let (a, b, c) = with_server(None, |port| {
            let mut client = RpcClient::connect(port).unwrap();
            let a = client.call("echo", json!({"hello": "world"})).unwrap();
            let b = client.call("fail", Value::Null).unwrap();
            let c = client.call("nope", Value::Null).unwrap();
            (a, b, c)
        });
        assert_eq!(a.unwrap(), json!({"hello": "world"}));
        let b = b.unwrap_err();
        assert_eq!(b.code, codes::APP_ERROR);
        assert_eq!(b.data, Some(json!({"why": 1})));
        assert_eq!(c.unwrap_err().code, codes::METHOD_NOT_FOUND);
    }

    #[test]
    fn auth_is_enforced() {
        let token = generate_token();
        assert_eq!(token.len(), 32);
        let t2 = token.clone();
        let results = with_server(Some(token), move |port| {
            let mut client = RpcClient::connect(port).unwrap();
            let before = client.call("echo", json!([1])).unwrap();
            let wrong = client
                .call("session.auth", json!({"token": "nope"}))
                .unwrap();
            let right = client.call("session.auth", json!({"token": t2})).unwrap();
            let after = client.call("echo", json!([2])).unwrap();
            (before, wrong, right, after)
        });
        assert_eq!(results.0.unwrap_err().code, codes::UNAUTHORIZED);
        assert_eq!(results.1.unwrap_err().code, codes::UNAUTHORIZED);
        assert!(results.2.is_ok());
        assert_eq!(results.3.unwrap(), json!([2]));
    }

    #[test]
    fn malformed_lines_get_errors_and_connection_survives() {
        let replies = with_server(None, |port| {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream
                .write_all(b"garbage\n\n{\"jsonrpc\":\"2.0\",\"method\":\"echo\"}\n{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"echo\",\"params\":[1]}\n")
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut l1 = String::new();
            reader.read_line(&mut l1).unwrap();
            let mut l2 = String::new();
            reader.read_line(&mut l2).unwrap();
            (l1, l2)
        });
        let first: Value = serde_json::from_str(&replies.0).unwrap();
        assert_eq!(first["error"]["code"], codes::PARSE_ERROR);
        // The notification produced no reply; the next line answers id 7.
        let second: Value = serde_json::from_str(&replies.1).unwrap();
        assert_eq!(second["id"], 7);
        assert_eq!(second["result"], json!([1]));
    }

    #[test]
    fn bounded_reader_rejects_oversized_and_partial_lines() {
        use std::io::Cursor;
        let stop = AtomicBool::new(false);
        let mut buf = Vec::new();
        let mut r = BufReader::new(Cursor::new(b"abc\ndef".to_vec()));
        assert!(read_line_bounded(&mut r, &mut buf, &stop).unwrap());
        assert_eq!(buf, b"abc\n");
        buf.clear();
        assert!(
            read_line_bounded(&mut r, &mut buf, &stop).unwrap(),
            "final line without newline"
        );
        assert_eq!(buf, b"def");
        buf.clear();
        assert!(!read_line_bounded(&mut r, &mut buf, &stop).unwrap());
        // A line longer than MAX_LINE is rejected without buffering it all.
        let big = vec![b'x'; MAX_LINE + 10];
        let mut r = BufReader::new(Cursor::new(big));
        let mut buf = Vec::new();
        assert!(read_line_bounded(&mut r, &mut buf, &stop).is_err());
        assert!(buf.len() <= MAX_LINE + 1);
    }

    #[test]
    fn slow_partial_lines_are_completed() {
        let reply = with_server(None, |port| {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream.write_all(br#"{"jsonrpc":"2.0","id":1,"#).unwrap();
            std::thread::sleep(Duration::from_millis(700));
            stream
                .write_all(br#""method":"echo","params":[5]}"#)
                .unwrap();
            stream.write_all(b"\n").unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            line
        });
        let v: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(v["result"], json!([5]));
    }

    #[test]
    fn session_info_reports_port() {
        let server = RpcServer::start(0, Some("abc".into())).unwrap();
        let info = server.session_info();
        assert_eq!(info.port, server.addr().port());
        assert_eq!(info.token, "abc");
        assert!(server.poll().is_empty());
    }

    #[test]
    fn constant_time_compare() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
