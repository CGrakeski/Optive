//! Managed HTTP/1.1 listeners. Native threads handle bytes; handlers run as VM fibers.

use crate::runtime::services::Service;
use crate::shared::Shared;
use crate::value::ModuleObject;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Weak,
};
use std::time::Duration;

use crate::error::RuntimeError;
use crate::value::{DictMap, Value, ValueKey};
use crate::vm::{OutputStream, Vm};
use crate::Result;

use super::net::load_server_config;
use super::{expect_int, expect_text, io_map};

const MAX_BODY: usize = 1024 * 1024;
const MAX_HEADER: usize = 64 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

struct ServerState {
    listener: Option<TcpListener>,
    connections: HashMap<usize, Arc<Connection>>,
    serving: bool,
    closed: bool,
}

struct Server {
    state: Mutex<ServerState>,
    tls: Option<Arc<rustls::ServerConfig>>,
}

struct Connection {
    id: usize,
    server: Weak<Server>,
    shutdown: TcpStream,
    stream: Mutex<Option<super::net::ConnInner>>,
    tls: Option<Arc<rustls::ServerConfig>>,
}

struct DeadlineIo<'a, S> {
    stream: &'a mut S,
    socket: &'a TcpStream,
    until: std::time::Instant,
}

impl<S> DeadlineIo<'_, S> {
    fn remaining(&self) -> std::io::Result<Duration> {
        self.until
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "HTTP operation deadline exceeded",
                )
            })
    }
}

impl<S: Read> Read for DeadlineIo<'_, S> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(bytes)
    }
}

impl<S: Write> Write for DeadlineIo<'_, S> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.stream.flush()
    }
}

fn handshake(
    mut tcp: TcpStream,
    config: &Arc<rustls::ServerConfig>,
    socket: &TcpStream,
) -> Result<super::net::ConnInner> {
    let mut conn =
        rustls::ServerConnection::new(config.clone()).map_err(|e| io_map("TLS handshake", e))?;
    let mut io = DeadlineIo {
        stream: &mut tcp,
        socket,
        until: std::time::Instant::now() + READ_TIMEOUT,
    };
    while conn.is_handshaking() {
        conn.complete_io(&mut io)
            .map_err(|e| io_map("TLS handshake", e))?;
    }
    Ok(super::net::ConnInner::TlsServer(Box::new(
        rustls::StreamOwned::new(conn, tcp),
    )))
}

impl Connection {
    fn finish(&self) {
        let _ = self.shutdown.shutdown(Shutdown::Both);
        if let Some(server) = self.server.upgrade() {
            server.state.lock().connections.remove(&self.id);
        }
    }
}

impl Server {
    fn close(&self) {
        let connections = {
            let mut state = self.state.lock();
            state.closed = true;
            state.listener.take();
            state.connections.values().cloned().collect::<Vec<_>>()
        };
        for conn in connections {
            conn.finish();
        }
    }
}

pub(super) fn http_listen(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    listen(vm, args, false)
}

pub(super) fn http_listen_tls(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    listen(vm, args, true)
}

fn listen(vm: &mut Vm, args: &[Value], tls: bool) -> Result<Value> {
    let name = if tls { "listen_tls" } else { "listen" };
    vm.caps.check_network(name)?;
    let base = if tls { 3 } else { 1 };
    if args.len() != base && args.len() != base + 1 {
        return Err(RuntimeError::type_err(format!(
            "{name}: invalid number of arguments"
        )));
    }
    let explicit_host = usize::from(args.len() == base + 1);
    let host = if explicit_host == 1 {
        expect_text(name, args, 0)?
    } else {
        "127.0.0.1".to_string()
    };
    let port = expect_int(name, args, explicit_host)?;
    if !(0..=65535).contains(&port) {
        return Err(RuntimeError::value_err("HTTP port out of range"));
    }
    let config = if tls {
        let cert = expect_text(name, args, explicit_host + 1)?;
        let key = expect_text(name, args, explicit_host + 2)?;
        Some(load_server_config(
            vm.caps.open_read("listen_tls certificate", cert)?,
            vm.caps.open_read("listen_tls private key", key)?,
        )?)
    } else {
        None
    };
    let listener = TcpListener::bind((host.as_str(), port as u16)).map_err(|e| io_map(name, e))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| io_map(name, e))?;
    let address = listener
        .local_addr()
        .map_err(|e| io_map(name, e))?
        .to_string();
    let server = Arc::new(Server {
        state: Mutex::new(ServerState {
            listener: Some(listener),
            connections: HashMap::new(),
            serving: false,
            closed: false,
        }),
        tls: config,
    });
    let state = server.clone();
    let service = Service::new(move || state.close());
    vm.services().register(&service);
    let state = server.clone();
    let control = service.clone();
    let start = Value::builtin("http_start", move |vm, args| {
        super::expect_arity("serve", args, 1)?;
        if !matches!(
            args[0],
            Value::Function(_) | Value::Builtin(_) | Value::GenericFunction(_)
        ) {
            return Err(RuntimeError::type_err("serve: handler must be a function"));
        }
        let mut state = state.state.lock();
        if state.closed {
            return Err(RuntimeError::io_err("HTTP service is closed"));
        }
        if state.serving {
            return Err(RuntimeError::io_err(
                "HTTP service already has an active serve",
            ));
        }
        state.serving = true;
        control
            .owner
            .store(vm.current_task_key(), Ordering::Release);
        Ok(Value::None)
    });
    let state = server.clone();
    let accept = Value::builtin("http_accept", move |vm, _| {
        vm.fail_if_current_task_cancelled()?;
        let accepted = {
            let state_guard = state.state.lock();
            if state_guard.closed {
                return Ok(Value::None);
            }
            if state_guard.connections.len() >= 128 {
                None
            } else {
                match state_guard
                    .listener
                    .as_ref()
                    .expect("open listener")
                    .accept()
                {
                    Ok((stream, _)) => Some(stream),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
                    Err(e) => return Err(io_map("serve accept", e)),
                }
            }
        };
        let Some(stream) = accepted else {
            vm.coop_sleep_ms(2)?;
            return Ok(Value::None);
        };
        vm.finish_cooperative_poll();
        stream
            .set_nonblocking(false)
            .map_err(|e| io_map("serve", e))?;
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|e| io_map("serve", e))?;
        stream
            .set_write_timeout(Some(READ_TIMEOUT))
            .map_err(|e| io_map("serve", e))?;
        let _ = stream.set_nodelay(true);
        static IDS: AtomicUsize = AtomicUsize::new(1);
        let conn = Arc::new(Connection {
            id: IDS.fetch_add(1, Ordering::Relaxed),
            server: Arc::downgrade(&state),
            shutdown: stream.try_clone().map_err(|e| io_map("serve", e))?,
            stream: Mutex::new(Some(super::net::ConnInner::Plain(stream))),
            tls: state.tls.clone(),
        });
        {
            let mut guard = state.state.lock();
            if guard.closed {
                drop(guard);
                conn.finish();
                return Ok(Value::None);
            }
            guard.connections.insert(conn.id, conn.clone());
        }
        Ok(connection_module(conn))
    });
    let state = server.clone();
    let closed = Value::builtin("http_closed", move |_, _| {
        Ok(Value::Bool(state.state.lock().closed))
    });
    let control = service.clone();
    let stop = Value::builtin("close", move |vm, args| {
        super::expect_arity("close", args, 0)?;
        vm.close_service(&control);
        Ok(Value::None)
    });
    let control = service.clone();
    let state = server.clone();
    let remember = Value::builtin("http_remember", move |vm, args| {
        if let Some(Value::Task(task)) = args.first() {
            if state.state.lock().closed {
                vm.cancel_task(task);
                return Ok(Value::None);
            }
            let mut tasks = control.children.lock();
            tasks.retain(|t| {
                t.upgrade().is_some_and(|t| {
                    !matches!(
                        t.borrow().state,
                        crate::value::TaskState::Done(_) | crate::value::TaskState::Failed(_)
                    )
                })
            });
            tasks.push(task.downgrade());
        }
        Ok(Value::None)
    });
    let control = service;
    let drained = Value::builtin("http_drained", move |_, _| {
        Ok(Value::Bool(
            control
                .children
                .lock()
                .iter()
                .filter_map(crate::shared::WeakShared::upgrade)
                .all(|t| {
                    matches!(
                        t.borrow().state,
                        crate::value::TaskState::Done(_) | crate::value::TaskState::Failed(_)
                    )
                }),
        ))
    });
    let report = Value::builtin("http_report", |vm, args| {
        if let Some(e) = args.first() {
            diagnose_text(vm, "handler", &e.display_string());
        }
        Ok(Value::None)
    });
    let mut helper_vm = Vm::with_workers(1);
    let factory = crate::run_source_in_vm(
        &mut helper_vm,
        include_str!("http_service.tive"),
        "<http-service>",
    )?;
    let Value::Function(factory) = factory else {
        return Err(RuntimeError::msg("invalid HTTP service factory"));
    };
    let serve = vm.call_user_function(
        factory,
        vec![
            start,
            accept,
            closed,
            stop.clone(),
            remember,
            drained,
            report,
        ],
    )?;
    Ok(Value::Module(Shared::new(ModuleObject {
        name: "HttpServer".into(),
        exports: super::exports(&[
            (
                "address",
                Value::builtin("address", move |_, args| {
                    super::expect_arity("address", args, 0)?;
                    Ok(Value::Text(address.clone()))
                }),
            ),
            ("serve", serve),
            ("close", stop),
        ]),
        ..Default::default()
    })))
}

fn connection_module(conn: Arc<Connection>) -> Value {
    let read_conn = conn.clone();
    let read = Value::builtin("http_read", move |vm, _| {
        let conn = read_conn.clone();
        let Some(request) = vm.run_http_blocking(move || {
            let mut guard = conn.stream.lock();
            let mut stream = guard
                .take()
                .ok_or_else(|| RuntimeError::io_err("HTTP connection is closed"))?;
            if let Some(config) = &conn.tls {
                if let super::net::ConnInner::Plain(tcp) = stream {
                    stream = handshake(tcp, config, &conn.shutdown)?;
                }
            }
            let request = read_request_native(&mut DeadlineIo {
                stream: &mut stream,
                socket: &conn.shutdown,
                until: std::time::Instant::now() + READ_TIMEOUT,
            });
            if let Err(err) = &request {
                let (status, reason, body) = err.response();
                write_simple_response(&mut stream, status, reason, body)?;
            }
            *guard = Some(stream);
            Ok(request)
        })?
        else {
            return Ok(Value::None);
        };
        match request {
            Ok(request) => Ok(request.into_value()),
            Err(error) => {
                diagnose_text(vm, "request", error.detail());
                Ok(Value::None)
            }
        }
    });
    let write_conn = conn.clone();
    let write = Value::builtin("http_write", move |vm, args| {
        super::expect_arity("http_write", args, 1)?;
        let mut bytes = Vec::new();
        if let Err(error) = write_response(&mut bytes, &args[0]) {
            diagnose(vm, "response", &error);
            bytes.clear();
            write_simple_response(
                &mut bytes,
                500,
                "Internal Server Error",
                b"Internal Server Error",
            )?;
        }
        let conn = write_conn.clone();
        vm.run_http_blocking(move || {
            let mut guard = conn.stream.lock();
            let stream = guard
                .as_mut()
                .ok_or_else(|| RuntimeError::io_err("HTTP connection is closed"))?;
            let mut io = DeadlineIo {
                stream,
                socket: &conn.shutdown,
                until: std::time::Instant::now() + READ_TIMEOUT,
            };
            io.write_all(&bytes)
                .and_then(|()| io.flush())
                .map_err(|e| io_map("serve write", e))
        })?;
        Ok(Value::None)
    });
    let finish = Value::builtin("http_finish", move |_, _| {
        conn.finish();
        Ok(Value::None)
    });
    Value::Module(Shared::new(ModuleObject {
        name: "HttpConnection".into(),
        exports: super::exports(&[("read", read), ("write", write), ("finish", finish)]),
        ..Default::default()
    }))
}

pub(super) fn http_serve(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let (listen_args, handler) = match args {
        [port, handler] => (vec![port.clone()], handler.clone()),
        [host, port, handler] => (vec![host.clone(), port.clone()], handler.clone()),
        _ => {
            return Err(RuntimeError::type_err(
                "serve requires (port, handler) or (host, port, handler)",
            ))
        }
    };
    serve_wrapper(vm, &listen_args, handler, false)
}

pub(super) fn http_serve_tls(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let (listen_args, handler) =
        match args {
            [port, handler, cert, key] => (
                vec![port.clone(), cert.clone(), key.clone()],
                handler.clone(),
            ),
            [host, port, handler, cert, key] => (
                vec![host.clone(), port.clone(), cert.clone(), key.clone()],
                handler.clone(),
            ),
            _ => return Err(RuntimeError::type_err(
                "serve_tls requires (port, handler, cert, key) or (host, port, handler, cert, key)",
            )),
        };
    serve_wrapper(vm, &listen_args, handler, true)
}

fn serve_wrapper(vm: &mut Vm, args: &[Value], handler: Value, tls: bool) -> Result<Value> {
    let Value::Module(server) = listen(vm, args, tls)? else {
        unreachable!()
    };
    let serve = server.borrow().exports["serve"].clone();
    vm.call_value(serve, vec![handler])
}

#[derive(Debug)]
enum RequestError {
    BadRequest(&'static str),
    PayloadTooLarge(&'static str),
}

impl RequestError {
    fn response(&self) -> (u16, &'static str, &'static [u8]) {
        match self {
            Self::BadRequest(_) => (400, "Bad Request", b"Bad Request"),
            Self::PayloadTooLarge(_) => (413, "Payload Too Large", b"Payload Too Large"),
        }
    }

    fn detail(&self) -> &'static str {
        match self {
            Self::BadRequest(detail) | Self::PayloadTooLarge(detail) => detail,
        }
    }
}

#[cfg(test)]
fn handle_one<S: Read + Write>(vm: &mut Vm, handler: Value, stream: &mut S) -> Result<()> {
    let req = match read_request(stream) {
        Ok(req) => req,
        Err(err) => {
            diagnose_text(vm, "request", err.detail());
            let (status, reason, body) = err.response();
            return write_simple_response(stream, status, reason, body);
        }
    };
    let resp = match invoke_handler(vm, handler, req) {
        Ok(resp) => resp,
        Err(err) => {
            diagnose(vm, "handler", &err);
            return write_simple_response(
                stream,
                500,
                "Internal Server Error",
                b"Internal Server Error",
            );
        }
    };
    if let Err(err) = write_response(stream, &resp) {
        diagnose(vm, "response", &err);
        write_simple_response(
            stream,
            500,
            "Internal Server Error",
            b"Internal Server Error",
        )?;
    }
    Ok(())
}

fn diagnose(vm: &Vm, stage: &str, err: &RuntimeError) {
    diagnose_text(vm, stage, &err.to_string());
}

fn diagnose_text(vm: &Vm, stage: &str, detail: &str) {
    vm.write_output(
        OutputStream::Stderr,
        &format!("std.http.serve {stage} error: {detail}\n"),
    );
}

#[cfg(test)]
fn invoke_handler(vm: &mut Vm, handler: Value, req: Value) -> Result<Value> {
    match handler {
        Value::Function(f) => vm.call_user_function(f, vec![req]),
        Value::Builtin(b) => b.call(vm, &[req]),
        other => Err(RuntimeError::type_err(format!(
            "serve: handler must be a function, got {}",
            other.type_name()
        ))),
    }
}

#[cfg(test)]
fn read_request<S: Read>(stream: &mut S) -> std::result::Result<Value, RequestError> {
    read_request_native(stream).map(RequestData::into_value)
}

struct RequestData {
    method: String,
    path: String,
    query: String,
    headers: std::collections::BTreeMap<String, String>,
    body: Vec<u8>,
}
impl RequestData {
    fn into_value(self) -> Value {
        let mut headers = DictMap::new();
        for (k, v) in self.headers {
            headers.insert(ValueKey::Text(k), Value::Text(v));
        }
        let mut req = DictMap::new();
        for (k, v) in [
            ("method", self.method),
            ("path", self.path),
            ("query", self.query),
            ("body", String::from_utf8_lossy(&self.body).into_owned()),
        ] {
            req.insert(ValueKey::Text(k.into()), Value::Text(v));
        }
        req.insert(
            ValueKey::Text("headers".into()),
            Value::Dict(crate::shared::Shared::new(headers)),
        );
        Value::Dict(crate::shared::Shared::new(req))
    }
}

fn read_request_native<S: Read>(stream: &mut S) -> std::result::Result<RequestData, RequestError> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        let n = stream
            .read(&mut tmp)
            .map_err(|_| RequestError::BadRequest("failed or timed out while reading headers"))?;
        if n == 0 {
            return Err(RequestError::BadRequest("incomplete request headers"));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&buf) {
            if pos > MAX_HEADER {
                return Err(RequestError::PayloadTooLarge("request headers too large"));
            }
            let header = &buf[..pos];
            let rest = buf[pos + 4..].to_vec();
            return parse_http(stream, header, rest);
        }
        if buf.len() > MAX_HEADER {
            return Err(RequestError::PayloadTooLarge("request headers too large"));
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_http<S: Read>(
    stream: &mut S,
    header: &[u8],
    already: Vec<u8>,
) -> std::result::Result<RequestData, RequestError> {
    let text = std::str::from_utf8(header)
        .map_err(|_| RequestError::BadRequest("headers are not valid UTF-8"))?;
    let mut lines = text.split("\r\n");
    let req_line = lines
        .next()
        .ok_or(RequestError::BadRequest("missing request line"))?;
    let mut parts = req_line.split(' ');
    let method = parts
        .next()
        .filter(|part| is_token(part))
        .ok_or(RequestError::BadRequest("invalid request method"))?
        .to_string();
    let raw_path = parts
        .next()
        .filter(|part| !part.is_empty() && !part.bytes().any(|b| b.is_ascii_control()))
        .ok_or(RequestError::BadRequest("invalid request target"))?
        .to_string();
    if parts.next() != Some("HTTP/1.1") || parts.next().is_some() {
        return Err(RequestError::BadRequest("request line must use HTTP/1.1"));
    }
    let (path, query) = match raw_path.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (raw_path, String::new()),
    };
    let mut headers = std::collections::BTreeMap::new();
    let mut content_len = None;
    for line in lines {
        if line.is_empty() || line.starts_with(' ') || line.starts_with('\t') {
            return Err(RequestError::BadRequest("invalid folded or empty header"));
        }
        let (k, v) = line
            .split_once(':')
            .ok_or(RequestError::BadRequest("header is missing ':'"))?;
        if !is_token(k) {
            return Err(RequestError::BadRequest("invalid header name"));
        }
        let key = k.to_ascii_lowercase();
        let val = v.trim().to_string();
        if val
            .bytes()
            .any(|b| b == 0 || (b.is_ascii_control() && b != b'\t'))
        {
            return Err(RequestError::BadRequest("invalid header value"));
        }
        if key == "transfer-encoding" {
            return Err(RequestError::BadRequest(
                "transfer-encoding is not supported",
            ));
        }
        if key == "content-length" {
            if content_len.is_some() {
                return Err(RequestError::BadRequest(
                    "content-length must occur exactly once",
                ));
            }
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err(RequestError::BadRequest("invalid content-length"));
            }
            content_len = Some(
                val.parse()
                    .map_err(|_| RequestError::BadRequest("invalid content-length"))?,
            );
        }
        headers.insert(key, val);
    }
    let content_len = content_len.unwrap_or(0);
    if content_len > MAX_BODY {
        return Err(RequestError::PayloadTooLarge("request body too large"));
    }
    let mut body = already;
    while body.len() < content_len {
        let mut tmp = vec![0u8; (content_len - body.len()).min(8192)];
        let n = stream
            .read(&mut tmp)
            .map_err(|_| RequestError::BadRequest("failed or timed out while reading body"))?;
        if n == 0 {
            return Err(RequestError::BadRequest(
                "request body shorter than content-length",
            ));
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    Ok(RequestData {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn write_response<S: Write>(stream: &mut S, resp: &Value) -> Result<()> {
    let (status, headers, body) = match resp {
        Value::Dict(d) => {
            let g = d.borrow();
            let status = match g.get(&ValueKey::Text("status".into())) {
                Some(Value::Num(n)) => n.to_i64().unwrap_or(200).clamp(100, 599) as u16,
                _ => 200,
            };
            let mut extra: Vec<(String, String)> = Vec::new();
            if let Some(Value::Dict(hd)) = g.get(&ValueKey::Text("headers".into())) {
                for (k, v) in hd.borrow().iter() {
                    let ks = match k {
                        ValueKey::Text(s) => s.clone(),
                        _ => continue,
                    };
                    let vs = match v {
                        Value::Text(s) => s.clone(),
                        Value::Num(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        _ => continue,
                    };
                    extra.push((ks, vs));
                }
            }
            let body = match g.get(&ValueKey::Text("body".into())) {
                Some(Value::Text(s)) => s.as_bytes().to_vec(),
                Some(Value::Bytes(b)) => b.as_ref().clone(),
                Some(Value::None) | None => Vec::new(),
                Some(other) => other.display_string().into_bytes(),
            };
            (status, extra, body)
        }
        other => (
            200,
            vec![("content-type".into(), "text/plain; charset=utf-8".into())],
            other.display_string().into_bytes(),
        ),
    };
    let reason = if status == 200 { "OK" } else { "Status" };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    let mut has_ct = false;
    for (k, v) in &headers {
        if !is_token(k) || v.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            return Err(RuntimeError::value_err(
                "serve: response header contains an invalid name or value",
            ));
        }
        if k.eq_ignore_ascii_case("content-length") || k.eq_ignore_ascii_case("connection") {
            continue;
        }
        if k.eq_ignore_ascii_case("content-type") {
            has_ct = true;
        }
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_ct {
        out.push_str("Content-Type: text/plain; charset=utf-8\r\n");
    }
    out.push_str("\r\n");
    stream
        .write_all(out.as_bytes())
        .map_err(|e| io_map("serve write", e))?;
    stream
        .write_all(&body)
        .map_err(|e| io_map("serve write", e))?;
    let _ = stream.flush();
    Ok(())
}

fn write_simple_response<S: Write>(
    stream: &mut S,
    status: u16,
    reason: &str,
    body: &[u8],
) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush())
        .map_err(|e| io_map("serve write", e))
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read, Write};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::vm::OutputSink;

    struct Duplex {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Duplex {
        fn new(input: impl Into<Vec<u8>>) -> Self {
            Self {
                input: Cursor::new(input.into()),
                output: Vec::new(),
            }
        }
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn malformed_requests_are_rejected_explicitly() {
        let cases: &[(&[u8], u16)] = &[
            (
                b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx",
                400,
            ),
            (b"POST / HTTP/1.1\r\nContent-Length: nope\r\n\r\n", 400),
            (b"POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\nx", 400),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
                400,
            ),
            (b"POST / HTTP/1.1\r\nContent-Length: 1048577\r\n\r\n", 413),
        ];
        for (request, expected) in cases {
            let err = read_request(&mut Cursor::new(request.to_vec())).expect_err("malformed");
            assert_eq!(err.response().0, *expected, "{request:?}: {err:?}");
        }

        let mut oversized = b"GET / HTTP/1.1\r\nX-Large: ".to_vec();
        oversized.resize(oversized.len() + MAX_HEADER, b'a');
        let err = read_request(&mut Cursor::new(oversized)).expect_err("oversized headers");
        assert_eq!(err.response().0, 413);
    }

    #[test]
    fn response_headers_reject_line_injection_and_nul() {
        for (name, value) in [
            ("X-Test\r\nInjected", "safe"),
            ("X-Test", "bad\nInjected"),
            ("X-Test", "bad\0value"),
        ] {
            let mut headers = DictMap::new();
            headers.insert(ValueKey::Text(name.into()), Value::Text(value.into()));
            let mut response = DictMap::new();
            response.insert(
                ValueKey::Text("headers".into()),
                Value::Dict(crate::shared::Shared::new(headers)),
            );
            let mut output = Vec::new();
            let err = write_response(
                &mut output,
                &Value::Dict(crate::shared::Shared::new(response)),
            )
            .expect_err("invalid response header");
            assert!(err.to_string().contains("invalid"));
            assert!(output.is_empty());
        }
    }

    #[test]
    fn protocol_errors_write_400_or_413() {
        let handler = Value::builtin("unused", |_vm, _args| Ok(Value::None));
        for (request, status) in [
            (
                b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx".as_slice(),
                400,
            ),
            (
                b"POST / HTTP/1.1\r\nContent-Length: 1048577\r\n\r\n".as_slice(),
                413,
            ),
        ] {
            let mut vm = Vm::new();
            vm.set_output_sink(OutputSink::new(|_, _| {}));
            let mut stream = Duplex::new(request.to_vec());
            handle_one(&mut vm, handler.clone(), &mut stream).expect("error response");
            let response = String::from_utf8(stream.output).unwrap();
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status} ")),
                "{response}"
            );
        }
    }

    #[test]
    fn handler_failure_is_private_but_diagnosed() {
        let captured = Arc::new(Mutex::new(String::new()));
        let captured_h = captured.clone();
        let mut vm = Vm::new();
        vm.set_output_sink(OutputSink::new(move |stream, text| {
            if stream == OutputStream::Stderr {
                captured_h.lock().unwrap().push_str(text);
            }
        }));
        let handler = Value::builtin("broken", |_vm, _args| {
            Err(RuntimeError::msg("private traceback detail"))
        });
        let mut stream = Duplex::new(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec());

        handle_one(&mut vm, handler, &mut stream).expect("500 response");

        let response = String::from_utf8(stream.output).unwrap();
        assert!(response.starts_with("HTTP/1.1 500 Internal Server Error\r\n"));
        assert!(!response.contains("private traceback detail"));
        assert!(captured
            .lock()
            .unwrap()
            .contains("private traceback detail"));
    }
}
