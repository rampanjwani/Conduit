use anyhow::{bail, Result};
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResultItem {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

fn decode_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn strip_tag_block(html: &str, tag: &str) -> String {
    let lower = html.to_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut out = String::with_capacity(html.len());
    let mut idx = 0;

    while let Some(rel_start) = lower[idx..].find(&open_pat) {
        let start = idx + rel_start;
        out.push_str(&html[idx..start]);
        if let Some(rel_end) = lower[start..].find(&close_pat) {
            idx = start + rel_end + close_pat.len();
        } else {
            idx = html.len();
            break;
        }
    }
    if idx < html.len() {
        out.push_str(&html[idx..]);
    }
    out
}

pub fn html_to_readable_text(html: &str) -> String {
    let cleaned = strip_tag_block(html, "script");
    let cleaned = strip_tag_block(&cleaned, "style");
    let cleaned = strip_tag_block(&cleaned, "noscript");
    let cleaned = strip_tag_block(&cleaned, "svg");

    let mut text = String::with_capacity(cleaned.len() / 2);
    let mut in_tag = false;
    let mut last_was_space = false;

    for ch in cleaned.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !last_was_space {
                    text.push(' ');
                    last_was_space = true;
                }
            }
            '>' => {
                in_tag = false;
            }
            _ if !in_tag => {
                if ch == '\n' || ch == '\r' {
                    if !text.ends_with('\n') {
                        text.push('\n');
                    }
                    last_was_space = true;
                } else if ch.is_whitespace() {
                    if !last_was_space {
                        text.push(' ');
                        last_was_space = true;
                    }
                } else {
                    text.push(ch);
                    last_was_space = false;
                }
            }
            _ => {}
        }
    }

    let decoded = decode_html_entities(&text);
    decoded
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn extract_links(html: &str, base_url: &str) -> Vec<String> {
    let origin = base_url
        .find("://")
        .and_then(|scheme_end| {
            let rest = &base_url[scheme_end + 3..];
            let host_end = rest.find('/').unwrap_or(rest.len());
            Some(&base_url[..scheme_end + 3 + host_end])
        })
        .unwrap_or(base_url);

    let lower = html.to_lowercase();
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    let mut idx = 0;

    while let Some(rel) = lower[idx..].find("href=") {
        let pos = idx + rel + 5;
        let Some(quote) = html[pos..].chars().next() else {
            break;
        };
        if quote != '"' && quote != '\'' {
            idx = pos;
            continue;
        }
        let val_start = pos + 1;
        let Some(val_rel_end) = html[val_start..].find(quote) else {
            break;
        };
        let raw_href = decode_html_entities(html[val_start..val_start + val_rel_end].trim());
        idx = val_start + val_rel_end + 1;

        if raw_href.is_empty()
            || raw_href.starts_with('#')
            || raw_href.starts_with("javascript:")
            || raw_href.starts_with("mailto:")
        {
            continue;
        }

        let resolved = if raw_href.starts_with("http://") || raw_href.starts_with("https://") {
            raw_href
        } else if raw_href.starts_with("//") {
            format!("https:{raw_href}")
        } else if raw_href.starts_with('/') {
            format!("{origin}{raw_href}")
        } else {
            continue;
        };

        let clean = resolved.split('#').next().unwrap_or(&resolved).to_string();
        if seen.insert(clean.clone()) {
            links.push(clean);
            if links.len() >= 100 {
                break;
            }
        }
    }
    links
}

fn unwrap_ddg_url(raw: &str) -> String {
    if let Some(pos) = raw.find("uddg=") {
        let encoded = &raw[pos + 5..];
        let cut = encoded.split('&').next().unwrap_or(encoded);
        return percent_decode(cut);
    }
    if raw.starts_with("//") {
        return format!("https:{raw}");
    }
    raw.to_string()
}

pub fn parse_ddg_html_results(html: &str, limit: usize) -> Vec<SearchResultItem> {
    let mut items = Vec::new();
    let mut idx = 0;

    while items.len() < limit {
        let Some(rel) = html[idx..].find("result__a") else {
            break;
        };
        let marker = idx + rel;
        let tag_start = html[..marker].rfind('<').unwrap_or(marker);
        let Some(tag_end_rel) = html[marker..].find('>') else {
            break;
        };
        let open_tag = &html[tag_start..marker + tag_end_rel + 1];

        let url = if let Some(href_pos) = open_tag.find("href=\"") {
            let s = &open_tag[href_pos + 6..];
            let end = s.find('"').unwrap_or(s.len());
            unwrap_ddg_url(&decode_html_entities(&s[..end]))
        } else {
            String::new()
        };

        let title_start = marker + tag_end_rel + 1;
        let title_end_rel = html[title_start..].find("</a>").unwrap_or(0);
        let title = html_to_readable_text(&html[title_start..title_start + title_end_rel]);

        let after_title = title_start + title_end_rel;
        let snippet = if let Some(snip_rel) = html[after_title..].find("result__snippet") {
            let s_pos = after_title + snip_rel;
            if let Some(gt) = html[s_pos..].find('>') {
                let body_start = s_pos + gt + 1;
                let end = html[body_start..]
                    .find("</a>")
                    .or_else(|| html[body_start..].find("</div>"))
                    .unwrap_or(0)
                    .min(600);
                html_to_readable_text(&html[body_start..body_start + end])
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        idx = after_title + 4;
        if !title.is_empty() && !url.is_empty() {
            items.push(SearchResultItem {
                title,
                url,
                snippet,
            });
        }
    }

    items
}

fn build_http_client() -> Result<Client> {
    Ok(Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Conduit/0.1")
        .build()?)
}

async fn web_search_exec(client: &Client, query: &str, limit: usize) -> Result<Value> {
    let encoded = percent_encode(query);
    let url = format!("https://html.duckduckgo.com/html/?q={encoded}");
    let resp = client.get(&url).send().await?;
    let html = resp.text().await?;
    let results = parse_ddg_html_results(&html, limit.clamp(1, 15));

    let text = if results.is_empty() {
        format!("No search results parsed for '{query}'. Try web_fetch on a direct URL.")
    } else {
        results
            .iter()
            .enumerate()
            .map(|(i, r)| {
                format!(
                    "{}. {}\n   URL: {}\n   {}",
                    i + 1,
                    r.title,
                    r.url,
                    r.snippet
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    Ok(json!({ "content": [{ "type": "text", "text": text }] }))
}

async fn web_fetch_exec(client: &Client, url: &str, max_chars: usize) -> Result<Value> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        bail!("URL must start with http:// or https://");
    }
    let resp = client.get(url).send().await?;
    let status = resp.status();
    let final_url = resp.url().to_string();
    let body = resp.text().await?;

    let links = extract_links(&body, &final_url);
    let readable = html_to_readable_text(&body);
    let truncated: String = readable.chars().take(max_chars.clamp(500, 30_000)).collect();
    let links_preview = links
        .into_iter()
        .take(20)
        .collect::<Vec<_>>()
        .join("\n");

    let out = format!(
        "URL: {final_url} (HTTP {status})\n\n--- CONTENT ---\n{truncated}\n\n--- LINKS (top 20) ---\n{links_preview}"
    );
    Ok(json!({ "content": [{ "type": "text", "text": out }] }))
}

fn url_host(url: &str) -> &str {
    url.find("://")
        .map(|i| {
            let rest = &url[i + 3..];
            let end = rest.find('/').unwrap_or(rest.len());
            &rest[..end]
        })
        .unwrap_or("")
}

async fn web_crawl_exec(
    client: &Client,
    start_url: &str,
    max_pages: usize,
    same_domain: bool,
) -> Result<Value> {
    if !start_url.starts_with("http://") && !start_url.starts_with("https://") {
        bail!("start_url must start with http:// or https://");
    }
    let cap = max_pages.clamp(1, 15);
    let start_host = url_host(start_url).to_string();

    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    queue.push_back(start_url.to_string());
    visited.insert(start_url.to_string());

    let mut pages_out = Vec::new();
    while let Some(url) = queue.pop_front() {
        if pages_out.len() >= cap {
            break;
        }
        let Ok(resp) = client.get(&url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let final_url = resp.url().to_string();
        let Ok(html) = resp.text().await else {
            continue;
        };
        let links = extract_links(&html, &final_url);
        for link in links {
            if same_domain && url_host(&link) != start_host {
                continue;
            }
            if visited.insert(link.clone()) {
                queue.push_back(link);
            }
        }
        let text: String = html_to_readable_text(&html).chars().take(4_000).collect();
        pages_out.push(format!("=== PAGE {}: {} ===\n{}", pages_out.len() + 1, final_url, text));
    }

    let summary = if pages_out.is_empty() {
        format!("Could not crawl any pages starting from {start_url}.")
    } else {
        pages_out.join("\n\n")
    };
    Ok(json!({ "content": [{ "type": "text", "text": summary }] }))
}

pub fn tools_list_json() -> Value {
    json!({
        "tools": [
            {
                "name": "web_search",
                "description": "Search the web (zero API keys required) and return titles, URLs, and snippets.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "limit": { "type": "integer", "default": 8 }
                    },
                    "required": ["query"]
                }
            },
            {
                "name": "web_fetch",
                "description": "Fetch an HTTP/HTTPS webpage and extract readable text plus discovered links.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "url": { "type": "string" },
                        "max_chars": { "type": "integer", "default": 12000 }
                    },
                    "required": ["url"]
                }
            },
            {
                "name": "web_crawl",
                "description": "Deep-crawl multiple pages starting from a URL (up to 15 pages) and extract text across each page.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "start_url": { "type": "string" },
                        "max_pages": { "type": "integer", "default": 5 },
                        "same_domain": { "type": "boolean", "default": true }
                    },
                    "required": ["start_url"]
                }
            }
        ]
    })
}

pub async fn handle_web_mcp_line(client: &Client, line: &str) -> Option<Value> {
    let req: Value = serde_json::from_str(line.trim()).ok()?;
    let id = req.get("id")?.clone();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");

    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "conduit-web", "version": "0.1.0" }
            }
        }),
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": tools_list_json()
        }),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let res = match name {
                "web_search" => {
                    let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                    let lim = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(8) as usize;
                    web_search_exec(client, q, lim).await
                }
                "web_fetch" => {
                    let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let max_chars = args.get("max_chars").and_then(|v| v.as_u64()).unwrap_or(12_000) as usize;
                    web_fetch_exec(client, url, max_chars).await
                }
                "web_crawl" => {
                    let url = args.get("start_url").and_then(|v| v.as_str()).unwrap_or("");
                    let max_pages = args.get("max_pages").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
                    let same_domain = args.get("same_domain").and_then(|v| v.as_bool()).unwrap_or(true);
                    web_crawl_exec(client, url, max_pages, same_domain).await
                }
                _ => Err(anyhow::anyhow!("Unknown tool: {name}")),
            };
            match res {
                Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
                Err(e) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": e.to_string() }]
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    };
    Some(response)
}

pub async fn run_mcp_web_server() -> Result<()> {
    let client = build_http_client()?;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(val) = handle_web_mcp_line(&client, &line).await {
            let mut out = serde_json::to_string(&val)?;
            out.push('\n');
            stdout.write_all(out.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_readable_text_and_strips_scripts() {
        let html = "<html><head><script>alert(1)</script><style>body{}</style></head><body><h1>Hello</h1><p>World &amp; Rust</p></body></html>";
        let txt = html_to_readable_text(html);
        assert!(txt.contains("Hello"));
        assert!(txt.contains("World & Rust"));
        assert!(!txt.contains("alert"));
    }

    #[test]
    fn parses_ddg_result_cards_and_decodes_uddg() {
        let html = r#"<div class="result"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&rut=abc">Rust Language</a><a class="result__snippet">Systems programming language.</a></div>"#;
        let items = parse_ddg_html_results(html, 5);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Rust Language");
        assert_eq!(items[0].url, "https://rust-lang.org/");
        assert_eq!(items[0].snippet, "Systems programming language.");
    }
}
