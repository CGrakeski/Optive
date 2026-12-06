use super::{expect_text, named_builtin, submodule};
use crate::shared::Shared;
use crate::value::{builtin_repr, DictMap, ModuleObject, Num, Value, ValueKey};
use crate::vm::Vm;
use crate::Result;
use std::sync::LazyLock;

pub(super) fn build_http_module() -> Shared<ModuleObject> {
    submodule(
        "http",
        &[
            ("get", named_builtin("get", http_get)),
            ("post", named_builtin("post", http_post)),
            ("put", named_builtin("put", http_put)),
            ("delete", named_builtin("delete", http_delete)),
            ("patch", named_builtin("patch", http_patch)),
            ("head", named_builtin("head", http_head)),
            ("request", named_builtin("request", http_request)),
            (
                "listen",
                named_builtin("listen", super::http_server::http_listen),
            ),
            (
                "listen_tls",
                named_builtin("listen_tls", super::http_server::http_listen_tls),
            ),
            (
                "serve",
                named_builtin("serve", super::http_server::http_serve),
            ),
            (
                "serve_tls",
                named_builtin("serve_tls", super::http_server::http_serve_tls),
            ),
        ],
    )
}

fn extract_headers(name: &str, opts: &Value) -> Result<reqwest::header::HeaderMap> {
    let mut headers = reqwest::header::HeaderMap::new();
    // 只读 opts.headers 子表；避免 timeout/proxy/body 等控制字段被误当作请求头。
    let hdrs = match opts {
        Value::Dict(d) => d.borrow().get(&ValueKey::Text("headers".into())).cloned(),
        _ => None,
    };
    if let Some(Value::Dict(d)) = hdrs {
        for (k, v) in d.borrow().iter() {
            let key_str = match k {
                ValueKey::Text(s) => s.as_str(),
                _ => continue,
            };
            let val_str = match v {
                Value::Text(s) => s.as_str(),
                Value::Num(n) => &n.to_string(),
                Value::Bool(b) => &b.to_string(),
                _ => continue,
            };
            let hn = reqwest::header::HeaderName::try_from(key_str).map_err(|e| {
                crate::error::RuntimeError::value_err(format!(
                    "{name}: invalid header name '{key_str}': {e}"
                ))
            })?;
            let hv = reqwest::header::HeaderValue::try_from(val_str).map_err(|e| {
                crate::error::RuntimeError::value_err(format!("{name}: invalid header value: {e}"))
            })?;
            headers.insert(hn, hv);
        }
    }
    Ok(headers)
}

fn opt_str(opts: &Value, key: &str) -> Option<String> {
    if let Value::Dict(d) = opts {
        if let Some(Value::Text(s)) = d.borrow().get(&ValueKey::Text(key.into())) {
            return Some(s.clone());
        }
    }
    None
}

fn opt_bool(opts: &Value, key: &str) -> Option<bool> {
    if let Value::Dict(d) = opts {
        if let Some(Value::Bool(b)) = d.borrow().get(&ValueKey::Text(key.into())) {
            return Some(*b);
        }
    }
    None
}

fn opt_num(opts: &Value, key: &str) -> Option<i64> {
    if let Value::Dict(d) = opts {
        if let Some(Value::Num(n)) = d.borrow().get(&ValueKey::Text(key.into())) {
            return n.to_i64();
        }
    }
    None
}

const DEFAULT_HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_HTTP_BODY: u64 = 8 * 1024 * 1024;

fn extract_timeout(opts: &Value) -> Result<Option<std::time::Duration>> {
    if let Value::Dict(d) = opts {
        if let Some(value) = d.borrow().get(&ValueKey::Text("timeout".into())) {
            let Value::Num(n) = value else {
                return Err(crate::error::RuntimeError::type_err(
                    "http: timeout must be a positive integer number of seconds",
                ));
            };
            let Some(secs) = n.to_i64() else {
                return Err(crate::error::RuntimeError::value_err(
                    "http: timeout must be a positive integer number of seconds",
                ));
            };
            if secs <= 0 {
                return Err(crate::error::RuntimeError::value_err(
                    "http: timeout must be greater than zero",
                ));
            }
            return Ok(Some(std::time::Duration::from_secs(secs as u64)));
        }
    }
    Ok(None)
}

struct ResponseData {
    status: u16,
    url: String,
    headers: Vec<(String, String)>,
    raw: Vec<u8>,
}

fn read_response(resp: reqwest::blocking::Response) -> Result<ResponseData> {
    use std::io::Read;
    let status = resp.status().as_u16();
    let url = resp.url().to_string();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let mut limited = resp.take(MAX_HTTP_BODY + 1);
    let mut raw = Vec::new();
    limited.read_to_end(&mut raw).map_err(|e| {
        crate::error::RuntimeError::io_err(format!("http: failed to read body: {e}"))
    })?;
    if raw.len() as u64 > MAX_HTTP_BODY {
        return Err(crate::error::RuntimeError::io_err(format!(
            "http: response body exceeds {MAX_HTTP_BODY} bytes"
        )));
    }
    Ok(ResponseData {
        status,
        url,
        headers,
        raw,
    })
}

fn response_to_dict(data: ResponseData) -> Value {
    let ResponseData {
        status,
        url,
        headers,
        raw,
    } = data;
    let mut header_map = DictMap::new();
    let mut raw_headers = Vec::new();
    for (key, value) in headers {
        header_map.insert(ValueKey::Text(key.clone()), Value::Text(value.clone()));
        raw_headers.push(Value::List(Shared::new(vec![
            Value::Text(key),
            Value::Text(value),
        ])));
    }
    let body = String::from_utf8_lossy(&raw).into_owned();
    let mut out = DictMap::new();
    out.insert(
        ValueKey::Text("status".into()),
        Value::Num(Num::Small(i64::from(status))),
    );
    out.insert(ValueKey::Text("body".into()), Value::Text(body));
    out.insert(
        ValueKey::Text("bytes".into()),
        Value::Bytes(std::sync::Arc::new(raw)),
    );
    out.insert(
        ValueKey::Text("headers".into()),
        Value::Dict(Shared::new(header_map)),
    );
    out.insert(
        ValueKey::Text("raw_headers".into()),
        Value::List(Shared::new(raw_headers)),
    );
    out.insert(
        ValueKey::Text("ok".into()),
        Value::Bool((200..300).contains(&status)),
    );
    out.insert(ValueKey::Text("url".into()), Value::Text(url));
    Value::Dict(Shared::new(out))
}

fn build_client(opts: &Value) -> Result<reqwest::blocking::Client> {
    // 与 std.net TLS 相同：先装 ring，避免 rustls 0.23 无默认 CryptoProvider。
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(extract_timeout(opts)?.unwrap_or(DEFAULT_HTTP_TIMEOUT));
    if let Some(p) = opt_str(opts, "proxy") {
        let proxy = reqwest::Proxy::all(&p).map_err(|e| {
            crate::error::RuntimeError::value_err(format!("http: invalid proxy '{p}': {e}"))
        })?;
        builder = builder.proxy(proxy);
    }
    if let Some(ua) = opt_str(opts, "user_agent") {
        builder = builder.user_agent(ua);
    }
    if let Some(follow) = opt_bool(opts, "follow_redirects") {
        builder = builder.redirect(if follow {
            reqwest::redirect::Policy::default()
        } else {
            reqwest::redirect::Policy::none()
        });
    } else if let Some(n) = opt_num(opts, "follow_redirects") {
        if !(0..=100).contains(&n) {
            return Err(crate::error::RuntimeError::value_err(
                "http: follow_redirects must be between 0 and 100",
            ));
        }
        builder = builder.redirect(reqwest::redirect::Policy::limited(n as usize));
    }
    builder.build().map_err(|e| {
        crate::error::RuntimeError::io_err(format!("http: failed to build client: {e}"))
    })
}

static DEFAULT_CLIENT: LazyLock<reqwest::blocking::Client> = LazyLock::new(|| {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::blocking::Client::builder()
        .timeout(DEFAULT_HTTP_TIMEOUT)
        .build()
        .expect("default HTTP client configuration is valid")
});

fn client_for(opts: &Value) -> Result<reqwest::blocking::Client> {
    match opts {
        Value::Dict(d) if d.borrow().is_empty() => Ok(DEFAULT_CLIENT.clone()),
        Value::None => Ok(DEFAULT_CLIENT.clone()),
        _ => build_client(opts),
    }
}

fn apply_auth(
    mut req: reqwest::blocking::RequestBuilder,
    opts: &Value,
) -> reqwest::blocking::RequestBuilder {
    if let Some(auth) = opt_str(opts, "auth") {
        if let Some(idx) = auth.find(':') {
            let (u, p) = auth.split_at(idx);
            req = req.basic_auth(u, Some(&p[1..]));
        }
    } else if let Value::Dict(d) = opts {
        let auth_val = d.borrow().get(&ValueKey::Text("auth".into())).cloned();
        if let Some(Value::Dict(ad)) = auth_val {
            let user = match ad.borrow().get(&ValueKey::Text("user".into())) {
                Some(Value::Text(s)) => s.clone(),
                _ => String::new(),
            };
            let pass = match ad.borrow().get(&ValueKey::Text("pass".into())) {
                Some(Value::Text(s)) => Some(s.clone()),
                _ => None,
            };
            req = req.basic_auth(user, pass);
        }
    }
    req
}

fn send_request(
    vm: &mut Vm,
    op: &str,
    url: &str,
    opts: &Value,
    req: reqwest::blocking::RequestBuilder,
) -> Result<Value> {
    let mut req = req;
    if let Value::Dict(_) = opts {
        req = req.headers(extract_headers(op, opts)?);
    }
    req = apply_auth(req, opts);
    let op = op.to_string();
    let url = url.to_string();
    let Some(data) = vm.run_blocking(move || {
        let resp = req
            .send()
            .map_err(|e| crate::error::RuntimeError::io_err(format!("{op} '{url}' failed: {e}")))?;
        read_response(resp)
    })?
    else {
        return Ok(Value::None);
    };
    Ok(response_to_dict(data))
}

fn http_get(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    vm.caps.check_network("get")?;
    if vm.has_native_wait() {
        return resume_response(vm);
    }
    let op = builtin_repr("get");
    let url = expect_text(&op, args, 0)?;
    let opts = args.get(1).cloned().unwrap_or(Value::None);
    let client = client_for(&opts)?;
    send_request(vm, &op, &url, &opts, client.get(url.as_str()))
}

fn http_post(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    vm.caps.check_network("post")?;
    if vm.has_native_wait() {
        return resume_response(vm);
    }
    let op = builtin_repr("post");
    let url = expect_text(&op, args, 0)?;
    let body = expect_text(&op, args, 1)?;
    let opts = args.get(2).cloned().unwrap_or(Value::None);
    let client = client_for(&opts)?;
    send_request(vm, &op, &url, &opts, client.post(url.as_str()).body(body))
}

fn http_put(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    vm.caps.check_network("put")?;
    if vm.has_native_wait() {
        return resume_response(vm);
    }
    let op = builtin_repr("put");
    let url = expect_text(&op, args, 0)?;
    let body = expect_text(&op, args, 1)?;
    let opts = args.get(2).cloned().unwrap_or(Value::None);
    let client = client_for(&opts)?;
    send_request(vm, &op, &url, &opts, client.put(url.as_str()).body(body))
}

fn http_delete(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    vm.caps.check_network("delete")?;
    if vm.has_native_wait() {
        return resume_response(vm);
    }
    let op = builtin_repr("delete");
    let url = expect_text(&op, args, 0)?;
    let opts = args.get(1).cloned().unwrap_or(Value::None);
    let client = client_for(&opts)?;
    send_request(vm, &op, &url, &opts, client.delete(url.as_str()))
}

fn http_patch(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    vm.caps.check_network("patch")?;
    if vm.has_native_wait() {
        return resume_response(vm);
    }
    let op = builtin_repr("patch");
    let url = expect_text(&op, args, 0)?;
    let body = expect_text(&op, args, 1)?;
    let opts = args.get(2).cloned().unwrap_or(Value::None);
    let client = client_for(&opts)?;
    send_request(vm, &op, &url, &opts, client.patch(url.as_str()).body(body))
}

fn http_head(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    vm.caps.check_network("head")?;
    if vm.has_native_wait() {
        return resume_response(vm);
    }
    let op = builtin_repr("head");
    let url = expect_text(&op, args, 0)?;
    let opts = args.get(1).cloned().unwrap_or(Value::None);
    let client = client_for(&opts)?;
    send_request(vm, &op, &url, &opts, client.head(url.as_str()))
}

fn http_request(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    vm.caps.check_network("request")?;
    if vm.has_native_wait() {
        return resume_response(vm);
    }
    let op = builtin_repr("request");
    let method = expect_text(&op, args, 0)?;
    let url = expect_text(&op, args, 1)?;
    let opts = args.get(2).cloned().unwrap_or(Value::None);
    let client = client_for(&opts)?;
    let m = method.to_uppercase();
    let mut req_builder = match m.as_str() {
        "GET" => client.get(url.as_str()),
        "POST" => client.post(url.as_str()),
        "PUT" => client.put(url.as_str()),
        "DELETE" => client.delete(url.as_str()),
        "PATCH" => client.patch(url.as_str()),
        "HEAD" => client.head(url.as_str()),
        other => {
            return Err(crate::error::RuntimeError::type_err(format!(
                "{op}: unsupported method '{other}'"
            )));
        }
    };
    if let Value::Dict(d) = &opts {
        if let Some(Value::Text(s)) = d.borrow().get(&ValueKey::Text("body".into())) {
            req_builder = req_builder.body(s.clone());
        }
    }
    send_request(vm, &op, &url, &opts, req_builder)
}

fn resume_response(vm: &mut Vm) -> Result<Value> {
    Ok(vm
        .resume_blocking::<ResponseData>()?
        .map_or(Value::None, response_to_dict))
}
