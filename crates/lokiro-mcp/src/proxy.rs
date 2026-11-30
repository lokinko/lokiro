//! Stdio-to-Streamable-HTTP JSON-RPC bridge (`lokiro mcp-stdio --hub <url>`).
//!
//! Reads newline-delimited JSON-RPC frames from `stdin`, forwards them via HTTP `POST`
//! to `<hub_url>/mcp` while preserving the `Mcp-Session-Id` header across requests,
//! and writes each JSON-RPC response line (whether returned directly as `application/json`
//! or streamed inside `text/event-stream` SSE `data:` events) to `stdout`.

use std::collections::HashMap;

use anyhow::{Context, bail};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[derive(Debug, Clone)]
struct HttpTarget {
    host_header: String,
    connect_addr: String,
    path: String,
}

fn parse_hub_url(hub_url: &str) -> anyhow::Result<HttpTarget> {
    let trimmed = hub_url.trim().trim_end_matches('/');
    let rest = if let Some(after_http) = trimmed.strip_prefix("http://") {
        after_http
    } else if trimmed.starts_with("https://") {
        bail!("stdio proxy only supports plain http:// hub URLs (got '{hub_url}')");
    } else {
        trimmed
    };

    let (authority, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    if authority.is_empty() {
        bail!("invalid hub_url '{hub_url}': missing host");
    }

    let (host, port) = if let Some(bracket_end) = authority.strip_prefix('[').and_then(|s| {
        s.find(']').map(|idx| (idx + 1, &authority[..=idx + 1], &authority[idx + 2..]))
    }) {
        let (_, ipv6_host, tail) = bracket_end;
        let port = if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>()
                .with_context(|| format!("invalid port in '{hub_url}'"))?
        } else {
            80
        };
        (ipv6_host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .with_context(|| format!("invalid port in '{hub_url}'"))?;
        (h, port)
    } else {
        (authority, 80)
    };

    let normalized_base = base_path.trim_end_matches('/');
    let path = if normalized_base.ends_with("/mcp") {
        normalized_base.to_string()
    } else if normalized_base.is_empty() {
        "/mcp".to_string()
    } else {
        format!("{normalized_base}/mcp")
    };

    Ok(HttpTarget {
        host_header: authority.to_string(),
        connect_addr: format!("{host}:{port}"),
        path,
    })
}

/// Runs the stdio JSON-RPC proxy over process `stdin` and `stdout`.
pub async fn run_stdio_proxy(hub_url: &str) -> anyhow::Result<()> {
    run_stdio_proxy_io(hub_url, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Runs the stdio JSON-RPC proxy over arbitrary async `reader` and `writer` streams.
pub async fn run_stdio_proxy_io<R, W>(hub_url: &str, reader: R, mut writer: W) -> anyhow::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let target = parse_hub_url(hub_url)?;
    let mut lines = BufReader::new(reader).lines();
    let mut session_id: Option<String> = None;

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response = post_mcp_json(&target, trimmed, session_id.as_deref()).await?;
        if let Some(new_sid) = response.session_id {
            session_id = Some(new_sid);
        }

        if response.status >= 400 {
            let body_text = String::from_utf8_lossy(&response.body);
            tracing::warn!(
                status = response.status,
                body = %body_text,
                "hub returned HTTP error for proxied MCP message"
            );
            if !body_text.trim().is_empty() {
                for out_line in extract_json_lines(&response.content_type, &body_text) {
                    writer.write_all(out_line.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                }
                writer.flush().await?;
            }
            continue;
        }

        if response.body.is_empty() {
            continue;
        }

        let body_text = String::from_utf8_lossy(&response.body);
        for out_line in extract_json_lines(&response.content_type, &body_text) {
            writer.write_all(out_line.as_bytes()).await?;
            writer.write_all(b"\n").await?;
        }
        writer.flush().await?;
    }

    Ok(())
}

struct HttpResponse {
    status: u16,
    session_id: Option<String>,
    content_type: String,
    body: Vec<u8>,
}

async fn post_mcp_json(
    target: &HttpTarget,
    json_line: &str,
    session_id: Option<&str>,
) -> anyhow::Result<HttpResponse> {
    let mut stream = TcpStream::connect(&target.connect_addr)
        .await
        .with_context(|| format!("failed to connect to Lokiro MCP hub at {}", target.connect_addr))?;

    let mut req = format!(
        "POST {} HTTP/1.1\r\n\
         Host: {}\r\n\
         Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n",
        target.path,
        target.host_header,
        json_line.len(),
    );
    if let Some(sid) = session_id {
        req.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(json_line);

    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;

    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> anyhow::Result<HttpResponse> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("malformed HTTP response from MCP hub: missing header terminator")?;

    let header_bytes = &raw[..header_end];
    let body_bytes = &raw[header_end + 4..];

    let header_text = std::str::from_utf8(header_bytes)
        .context("non-UTF-8 HTTP response headers from MCP hub")?;
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().context("empty HTTP response")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("invalid HTTP status line: '{status_line}'"))?;

    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let body = if is_chunked {
        decode_chunked_body(body_bytes)?
    } else if let Some(len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        body_bytes[..len.min(body_bytes.len())].to_vec()
    } else {
        body_bytes.to_vec()
    };

    Ok(HttpResponse {
        status,
        session_id: headers.get("mcp-session-id").cloned(),
        content_type: headers.get("content-type").cloned().unwrap_or_default(),
        body,
    })
}

fn decode_chunked_body(mut input: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(crlf_pos) = input.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = std::str::from_utf8(&input[..crlf_pos])?.trim();
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .with_context(|| format!("invalid chunked size '{size_hex}'"))?;
        input = &input[crlf_pos + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size {
            out.extend_from_slice(input);
            break;
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Ok(out)
}

fn extract_json_lines(content_type: &str, body_text: &str) -> Vec<String> {
    if content_type.to_ascii_lowercase().contains("text/event-stream") {
        let mut events = Vec::new();
        let mut current_data = Vec::new();
        for line in body_text.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                if !current_data.is_empty() {
                    let joined = current_data.join("\n");
                    let trimmed = joined.trim();
                    if !trimmed.is_empty() {
                        events.push(compact_if_json(trimmed));
                    }
                    current_data.clear();
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                current_data.push(data.trim_start().to_string());
            }
        }
        if !current_data.is_empty() {
            let joined = current_data.join("\n");
            let trimmed = joined.trim();
            if !trimmed.is_empty() {
                events.push(compact_if_json(trimmed));
            }
        }
        events
    } else {
        let trimmed = body_text.trim();
        if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![compact_if_json(trimmed)]
        }
    }
}

fn compact_if_json(raw: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(val) => serde_json::to_string(&val).unwrap_or_else(|_| raw.to_string()),
        Err(_) => raw.to_string(),
    }
}
