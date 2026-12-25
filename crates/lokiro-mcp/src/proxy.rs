//! Stdio-to-Streamable-HTTP JSON-RPC bridge (`lokiro mcp-stdio --hub <url>`).

use std::collections::HashMap;

use anyhow::{Context, bail};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[derive(Debug, Clone)]
struct HttpTarget { host_header: String, connect_addr: String, path: String }
struct HttpResponse { status: u16, session_id: Option<String>, content_type: String, body: Vec<u8> }

fn parse_hub_url(hub_url: &str) -> anyhow::Result<HttpTarget> {
    let trimmed = hub_url.trim().trim_end_matches('/');
    let rest = if let Some(after) = trimmed.strip_prefix("http://") { after }
    else if trimmed.starts_with("https://") { bail!("stdio proxy only supports plain http:// hub URLs (got '{hub_url}')"); }
    else { trimmed };
    let (authority, base_path) = rest.find('/').map_or((rest, ""), |idx| (&rest[..idx], &rest[idx..]));
    if authority.is_empty() { bail!("invalid hub_url '{hub_url}': missing host"); }

    let parse_port = |p: &str| p.parse::<u16>().with_context(|| format!("invalid port in '{hub_url}'"));
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') && let Some(idx) = v6.find(']') {
        (&authority[..=idx + 1], match authority[idx + 2..].strip_prefix(':') { Some(p) => parse_port(p)?, None => 80 })
    } else if let Some((h, p)) = authority.rsplit_once(':') { (h, parse_port(p)?) } else { (authority, 80) };

    let base = base_path.trim_end_matches('/');
    let path = if base.ends_with("/mcp") { base.to_string() } else if base.is_empty() { "/mcp".to_string() } else { format!("{base}/mcp") };
    Ok(HttpTarget { host_header: authority.to_string(), connect_addr: format!("{host}:{port}"), path })
}

/// Runs the stdio JSON-RPC proxy over process `stdin` and `stdout`.
pub async fn run_stdio_proxy(hub_url: &str) -> anyhow::Result<()> { run_stdio_proxy_io(hub_url, tokio::io::stdin(), tokio::io::stdout()).await }

/// Runs the stdio JSON-RPC proxy over arbitrary async `reader` and `writer` streams.
pub async fn run_stdio_proxy_io<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(hub_url: &str, reader: R, mut writer: W) -> anyhow::Result<()> {
    let target = parse_hub_url(hub_url)?;
    let (mut lines, mut session_id) = (BufReader::new(reader).lines(), None::<String>);
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let response = post_mcp_json(&target, trimmed, session_id.as_deref()).await?;
        if let Some(new_sid) = response.session_id { session_id = Some(new_sid); }
        let body_text = String::from_utf8_lossy(&response.body);
        if response.status >= 400 { tracing::warn!(status = response.status, body = %body_text, "hub returned HTTP error for proxied MCP message"); }
        let out_lines = extract_json_lines(&response.content_type, &body_text);
        if !out_lines.is_empty() {
            for out_line in out_lines { writer.write_all(out_line.as_bytes()).await?; writer.write_all(b"\n").await?; }
            writer.flush().await?;
        }
    }
    Ok(())
}

async fn post_mcp_json(target: &HttpTarget, json_line: &str, session_id: Option<&str>) -> anyhow::Result<HttpResponse> {
    let mut stream = TcpStream::connect(&target.connect_addr).await.with_context(|| format!("failed to connect to Lokiro MCP hub at {}", target.connect_addr))?;
    let sid_hdr = session_id.map(|s| format!("Mcp-Session-Id: {s}\r\n")).unwrap_or_default();
    let req = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n{sid_hdr}\r\n{json_line}",
        target.path, target.host_header, json_line.len()
    );
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> anyhow::Result<HttpResponse> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n").context("malformed HTTP response from MCP hub: missing header terminator")?;
    let header_text = std::str::from_utf8(&raw[..header_end]).context("non-UTF-8 HTTP response headers from MCP hub")?;
    let body_bytes = &raw[header_end + 4..];
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().context("empty HTTP response")?;
    let status: u16 = status_line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).with_context(|| format!("invalid HTTP status line: '{status_line}'"))?;
    let headers: HashMap<String, String> = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    let body = if headers.get("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) { decode_chunked_body(body_bytes)? }
    else if let Some(len) = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()) { body_bytes[..len.min(body_bytes.len())].to_vec() }
    else { body_bytes.to_vec() };
    Ok(HttpResponse { status, session_id: headers.get("mcp-session-id").cloned(), content_type: headers.get("content-type").cloned().unwrap_or_default(), body })
}

fn decode_chunked_body(mut input: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(pos) = input.windows(2).position(|w| w == b"\r\n") {
        let size_hex = std::str::from_utf8(&input[..pos])?.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16).with_context(|| format!("invalid chunked size '{size_hex}'"))?;
        input = &input[pos + 2..];
        if size == 0 { break; }
        out.extend_from_slice(&input[..size.min(input.len())]);
        if input.len() < size { break; }
        input = input[size..].strip_prefix(b"\r\n").unwrap_or(&input[size..]);
    }
    Ok(out)
}

fn extract_json_lines(content_type: &str, body_text: &str) -> Vec<String> {
    if !content_type.to_ascii_lowercase().contains("text/event-stream") {
        let trimmed = body_text.trim();
        return if trimmed.is_empty() { Vec::new() } else { vec![compact_if_json(trimmed)] };
    }
    let (mut events, mut current_data) = (Vec::new(), Vec::new());
    for line in body_text.lines().chain(std::iter::once("")).map(|l| l.trim_end_matches('\r')) {
        if line.is_empty() {
            if !current_data.is_empty() {
                let joined = current_data.join("\n");
                if !joined.trim().is_empty() { events.push(compact_if_json(joined.trim())); }
                current_data.clear();
            }
        } else if let Some(data) = line.strip_prefix("data:") { current_data.push(data.trim_start().to_string()); }
    }
    events
}

fn compact_if_json(raw: &str) -> String {
    serde_json::from_str::<serde_json::Value>(raw).ok().and_then(|v| serde_json::to_string(&v).ok()).unwrap_or_else(|| raw.to_string())
}
