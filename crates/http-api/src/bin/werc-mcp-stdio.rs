//! Line-framed STDIO relay to the running local service. Never retries requests.
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};

#[path = "../mcp_transport.rs"]
mod transport;
use transport::{MAX_RESPONSE_FRAME_BYTES, RESPONSE_QUOTA_MESSAGE};

const MAX_LINE: u64 = 64 * 1024 * 1024;

fn http_error(id: &Value, status: reqwest::StatusCode, body: Option<&Value>) -> Value {
    let error = body.and_then(|body| body.get("error"));
    let request_id = body.and_then(|body| body.get("request_id"));
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("本机MCP服务拒绝请求");
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":message,
        "data":{"http_status":status.as_u16(),"error":error,"request_id":request_id}}})
}

fn decode_response(
    id: Option<&Value>,
    status: reqwest::StatusCode,
    bytes: &[u8],
    max_frame_bytes: usize,
) -> Result<Option<Value>, String> {
    if bytes.len() >= max_frame_bytes {
        let quota_error = json!({"error":{"code":"QUOTA_EXCEEDED",
            "message":RESPONSE_QUOTA_MESSAGE,"retryable":false}});
        return Ok(id.map(|id| http_error(id, status, Some(&quota_error))));
    }
    let value = serde_json::from_slice(bytes);
    if !status.is_success() {
        return Ok(id.map(|id| http_error(id, status, value.as_ref().ok())));
    }
    value
        .map(Some)
        .map_err(|_| "本机MCP服务未返回JSON响应".into())
}

fn run() -> Result<(), String> {
    let endpoint =
        std::env::var("WERC_MCP_URL").unwrap_or_else(|_| "http://127.0.0.1:5031/mcp".into());
    let url = reqwest::Url::parse(&endpoint).map_err(|_| "WERC_MCP_URL无效")?;
    if url.scheme() != "http"
        || !matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "::1"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "/mcp" | "/mcp/read")
    {
        return Err("WERC_MCP_URL必须是本机回环HTTP的/mcp或/mcp/read地址".into());
    }
    let token = std::env::var("WERC_API_TOKEN")
        .map_err(|_| "请在客户端环境变量WERC_API_TOKEN中设置授权令牌")?;
    if !(32..=256).contains(&token.len()) || token.chars().any(char::is_control) {
        return Err("WERC_API_TOKEN格式无效".into());
    }
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(660))
        .build()
        .map_err(|_| "无法初始化本机HTTP客户端")?;
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    loop {
        let mut line = Vec::new();
        let count = (&mut input)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| "无法读取STDIO输入")?;
        if count == 0 {
            break;
        }
        if count as u64 > MAX_LINE {
            return Err("MCP请求超过64MiB".into());
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let request = serde_json::from_slice::<Value>(&line);
        let response = match request {
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
            Ok(request) => {
                let id = request.get("id").cloned();
                let result = (|| -> Result<Option<Value>, String> {
                    let response = client
                        .post(url.clone())
                        .bearer_auth(&token)
                        .header("Content-Type", "application/json")
                        .header("Accept", "application/json, text/event-stream")
                        .body(line)
                        .send()
                        .map_err(
                            |_| "本机MCP服务无法连接或请求超时；没有重试，请查询原幂等键的状态",
                        )?;
                    if id.is_none() && response.status() == reqwest::StatusCode::ACCEPTED {
                        return Ok(None);
                    }
                    let status = response.status();
                    let mut bytes = Vec::new();
                    response
                        .take(MAX_RESPONSE_FRAME_BYTES as u64)
                        .read_to_end(&mut bytes)
                        .map_err(|_| "MCP响应读取失败；没有重试")?;
                    decode_response(id.as_ref(), status, &bytes, MAX_RESPONSE_FRAME_BYTES)
                })();
                match result {
                    Ok(v) => v,
                    Err(message) => {
                        if let Some(id) = id {
                            Some(
                                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":message}}),
                            )
                        } else {
                            eprintln!("{message}");
                            None
                        }
                    }
                }
            }
        };
        if let Some(value) = response {
            serde_json::to_writer(&mut output, &value).map_err(|_| "STDIO输出失败")?;
            output
                .write_all(b"\n")
                .and_then(|_| output.flush())
                .map_err(|_| "STDIO输出失败")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn plain_http_errors_keep_status_without_echoing_the_body() {
        let id = json!("caller");
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::PAYLOAD_TOO_LARGE,
            StatusCode::BAD_GATEWAY,
        ] {
            let error = decode_response(Some(&id), status, b"private body", 1024)
                .unwrap()
                .unwrap();
            assert_eq!(error["id"], id);
            assert_eq!(error["error"]["data"]["http_status"], status.as_u16());
            assert!(error["error"]["data"]["error"].is_null());
            assert!(!error.to_string().contains("private body"));
        }
        assert!(
            decode_response(None, StatusCode::BAD_REQUEST, b"private body", 1024)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn structured_http_error_retains_error_and_request_identity() {
        let body = br#"{"error":{"code":"READ_BUSY","message":"retry later","retryable":true},"request_id":"req-1"}"#;
        let error = decode_response(Some(&json!(2)), StatusCode::TOO_MANY_REQUESTS, body, 1024)
            .unwrap()
            .unwrap();
        let expected: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(error["error"]["data"]["error"], expected["error"]);
        assert_eq!(error["error"]["data"]["request_id"], expected["request_id"]);
        assert_eq!(error["error"]["message"], "retry later");
    }

    #[test]
    fn response_limit_reserves_the_newline_and_preserves_request_id() {
        let body = br#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let id = json!(1);
        assert!(
            decode_response(Some(&id), StatusCode::OK, body, body.len() + 1)
                .unwrap()
                .unwrap()["result"]
                .is_object()
        );
        let error = decode_response(Some(&id), StatusCode::OK, body, body.len())
            .unwrap()
            .unwrap();
        assert_eq!(error["id"], id);
        assert_eq!(error["error"]["data"]["error"]["code"], "QUOTA_EXCEEDED");
        assert_eq!(error["error"]["data"]["error"]["retryable"], false);
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("WeRC MCP: {error}");
        std::process::exit(1);
    }
}
