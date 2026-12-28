mod commands;

use eframe::egui;
use loopforge::session::Session;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener},
    path::PathBuf,
    sync::mpsc::{self, Receiver, SyncSender},
    time::Duration,
};
use tiny_http::{Header, Method, Request, Response, Server};

const VERSION: &str = "2025-11-25";
const PROTOCOL_HEADER: &str = "MCP-Protocol-Version";
const MAX_REQUEST: usize = 64 * 1024;
type Error = Box<dyn std::error::Error + Send + Sync>;

pub struct Control {
    server: Server,
    address: SocketAddr,
    token: Option<String>,
    root: PathBuf,
}

pub struct Call {
    pub name: String,
    arguments: Value,
    root: PathBuf,
    reply: SyncSender<Result<Value, String>>,
}

impl Call {
    pub fn run(self, session: &mut Session) -> bool {
        let result = commands::execute(session, &self.root, &self.name, self.arguments);
        let success = result.is_ok();
        let _ = self.reply.send(result);
        success
    }
}

impl Control {
    pub fn bind(port: u16) -> Result<Self, Error> {
        let ip = match env::var("LOOPFORGE_CONTROL_BIND") {
            Ok(ip) => ip.parse()?,
            Err(env::VarError::NotPresent) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Err(error) => return Err(error.into()),
        };
        let token = token()?;
        if ip.is_unspecified() {
            return Err("Set LOOPFORGE_CONTROL_BIND to a specific interface address".into());
        }
        if !ip.is_loopback() && token.is_none() {
            return Err("A non-loopback control listener requires LOOPFORGE_CONTROL_TOKEN".into());
        }
        let root = env::var_os("LOOPFORGE_PROJECTS")
            .map(PathBuf::from)
            .map_or_else(env::current_dir, Ok)?
            .canonicalize()?;
        if !root.is_dir() {
            return Err("LOOPFORGE_PROJECTS must be an existing directory".into());
        }

        let listener = TcpListener::bind(SocketAddr::new(ip, port))?;
        let address = listener.local_addr()?;
        let server = Server::from_listener(listener, None)?;
        Ok(Self {
            server,
            address,
            token,
            root,
        })
    }

    pub fn start(self, ctx: egui::Context) -> Receiver<Call> {
        let (sender, receiver) = mpsc::sync_channel(8);
        eprintln!("Loopforge MCP listening at http://{}/mcp", self.address);
        std::thread::spawn(move || {
            for request in self.server.incoming_requests() {
                if let Err(error) = self.handle_request(request, &sender, &ctx) {
                    eprintln!("Loopforge MCP response: {error}");
                }
            }
        });
        receiver
    }

    fn handle_request(
        &self,
        mut request: Request,
        sender: &SyncSender<Call>,
        ctx: &egui::Context,
    ) -> io::Result<()> {
        let (status, body) = self.dispatch(&mut request, sender, ctx);
        let has_body = body.is_some();
        let mut response =
            Response::from_string(body.map_or_else(String::new, |value| value.to_string()))
                .with_status_code(status);
        if has_body {
            response.add_header(Header::from_bytes("Content-Type", "application/json").unwrap());
        }
        if status == 405 {
            response.add_header(Header::from_bytes("Allow", "POST").unwrap());
        }
        if status == 401 {
            response.add_header(Header::from_bytes("WWW-Authenticate", "Bearer").unwrap());
        }
        request.respond(response)
    }

    fn dispatch(
        &self,
        request: &mut Request,
        sender: &SyncSender<Call>,
        ctx: &egui::Context,
    ) -> (u16, Option<Value>) {
        let host = self.address.to_string();
        let localhost = format!("localhost:{}", self.address.port());
        let valid_host = header(request, "Host").is_some_and(|value| {
            value == host
                || (self.address.ip().is_loopback() && value.eq_ignore_ascii_case(&localhost))
        });
        if !valid_host || header(request, "Origin").is_some() {
            return (403, None);
        }
        if let Some(token) = &self.token
            && header(request, "Authorization").and_then(|value| value.strip_prefix("Bearer "))
                != Some(token)
        {
            return (401, None);
        }
        if request.url() != "/mcp" {
            return (404, None);
        }
        if request.method() != &Method::Post {
            return (405, None);
        }
        if header(request, PROTOCOL_HEADER).is_some_and(|version| !supported(version)) {
            return (
                400,
                Some(rpc_error(
                    Value::Null,
                    -32600,
                    "Unsupported MCP protocol version",
                )),
            );
        }
        if !header(request, "Content-Type").is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        }) {
            return (415, None);
        }
        if request.body_length().is_some_and(|size| size > MAX_REQUEST) {
            return (413, None);
        }
        let mut body = Vec::new();
        if request
            .as_reader()
            .take(MAX_REQUEST as u64 + 1)
            .read_to_end(&mut body)
            .is_err()
        {
            return (400, None);
        }
        if body.len() > MAX_REQUEST {
            return (413, None);
        }

        let message = match serde_json::from_slice::<Value>(&body) {
            Ok(message) => message,
            Err(_) => return (400, Some(rpc_error(Value::Null, -32700, "Invalid JSON"))),
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message.get("method").and_then(Value::as_str);
        if message["jsonrpc"] != "2.0"
            || method.is_none()
            || message
                .get("id")
                .is_some_and(|id| !(id.is_string() || id.is_i64() || id.is_u64()))
        {
            return (
                400,
                Some(rpc_error(Value::Null, -32600, "Invalid JSON-RPC request")),
            );
        }
        if id.is_null() {
            return (202, None);
        }
        let params = &message["params"];
        let result = match method.unwrap() {
            "initialize" => {
                let Some(version) = params["protocolVersion"].as_str() else {
                    return (200, Some(rpc_error(id, -32602, "Missing protocolVersion")));
                };
                json!({
                    "protocolVersion": if supported(version) {version} else {VERSION},
                    "capabilities":{"tools":{"listChanged":false}},
                    "serverInfo":{"name":"loopforge","version":env!("CARGO_PKG_VERSION")}
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools":commands::tools()}),
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return (200, Some(rpc_error(id, -32602, "Missing tool name")));
                };
                let (reply, result) = mpsc::sync_channel(1);
                let call = Call {
                    name: name.into(),
                    arguments: params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                    root: self.root.clone(),
                    reply,
                };
                if sender.try_send(call).is_err() {
                    return (503, Some(rpc_error(id, -32000, "Loopforge is unavailable")));
                }
                ctx.request_repaint();
                match result.recv() {
                    Ok(Ok(value)) => json!({
                        "content":[{"type":"text","text":value.to_string()}],
                        "structuredContent":value
                    }),
                    Ok(Err(message)) => {
                        json!({"isError":true,"content":[{"type":"text","text":message}]})
                    }
                    Err(_) => return (503, Some(rpc_error(id, -32000, "Loopforge closed"))),
                }
            }
            _ => return (200, Some(rpc_error(id, -32601, "Method not found"))),
        };
        (200, Some(json!({"jsonrpc":"2.0","id":id,"result":result})))
    }
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|field| field.field.equiv(name))
        .map(|field| field.value.as_str())
}

fn supported(version: &str) -> bool {
    matches!(version, VERSION | "2025-06-18" | "2025-03-26")
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn token() -> Result<Option<String>, Error> {
    match env::var("LOOPFORGE_CONTROL_TOKEN") {
        Ok(token) if token.len() >= 32 && token.bytes().all(|byte| byte.is_ascii_graphic()) => Ok(Some(token)),
        Ok(_) => Err("LOOPFORGE_CONTROL_TOKEN must contain at least 32 printable ASCII characters without spaces".into()),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn connect(address: SocketAddr) -> Result<(), Error> {
    let stdio_in = io::stdin();
    let stdio_out = io::stdout();
    bridge(
        address,
        token()?.as_deref(),
        stdio_in.lock(),
        stdio_out.lock(),
    )
}

fn bridge(
    address: SocketAddr,
    token: Option<&str>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> Result<(), Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();
    let endpoint = format!("http://{address}/mcp");
    let mut version = None::<String>;
    let mut line = Vec::new();
    loop {
        line.clear();
        if input
            .by_ref()
            .take(MAX_REQUEST as u64 + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        if line.len() > MAX_REQUEST {
            return Err("MCP stdio message is too large".into());
        }
        let message: Value = serde_json::from_slice(&line)?;
        let mut request = agent
            .post(&endpoint)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(version) = &version {
            request = request.header(PROTOCOL_HEADER, version.as_str());
        }
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let mut response = request.send(line.as_slice())?;
        let status = response.status().as_u16();
        if status == 202 {
            continue;
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()?;
        let response: Value = serde_json::from_slice(&body)
            .map_err(|_| format!("Loopforge MCP returned HTTP {status}"))?;
        if message["method"] == "initialize" {
            version = response["result"]["protocolVersion"]
                .as_str()
                .map(str::to_owned);
        }
        serde_json::to_writer(&mut output, &response)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
}

#[cfg(test)]
mod tests;
