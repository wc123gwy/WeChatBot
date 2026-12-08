// The STDIO relay appends one newline to the compact HTTP response.
pub(crate) const MAX_RESPONSE_FRAME_BYTES: usize = 128 * 1024 * 1024;
pub(crate) const RESPONSE_QUOTA_MESSAGE: &str = "MCP响应过大，请缩小查询或通过HTTP下载";
