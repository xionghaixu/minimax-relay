// protocol/sse.rs - 字节级 UTF-8 安全 SSE 事件帧切分器

/// 从原始字节缓冲中提取一条完整 SSE 事件（按 \n\n 或 \r\n\r\n 切分，避免多字节 UTF-8 被 chunk 截断）
pub fn drain_sse_frame(raw: &mut Vec<u8>, eof: bool) -> Option<(String, String)> {
    loop {
        let split = find_sse_delimiter(raw);
        let frame_bytes: Vec<u8> = match split {
            Some((end, skip)) => raw.drain(..end + skip).collect(),
            None if eof && !raw.is_empty() => std::mem::take(raw),
            None => return None,
        };
        let frame = String::from_utf8_lossy(&frame_bytes).replace("\r\n", "\n");
        let mut event = String::from("message");
        let mut data_lines: Vec<&str> = Vec::new();
        for line in frame.lines() {
            if let Some(e) = line.strip_prefix("event:") {
                event = e.trim().to_string();
            } else if let Some(d) = line.strip_prefix("data:") {
                data_lines.push(d.trim_start());
            }
        }
        if !data_lines.is_empty() {
            return Some((event, data_lines.join("\n")));
        }
        if split.is_none() {
            return None;
        }
    }
}

fn find_sse_delimiter(raw: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < raw.len() {
        if raw[i] == b'\n' && raw[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < raw.len()
            && raw[i] == b'\r'
            && raw[i + 1] == b'\n'
            && raw[i + 2] == b'\r'
            && raw[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::drain_sse_frame;

    #[test]
    fn drain_sse_preserves_split_utf8_and_crlf() {
        let full = "event: content_block_delta\r\ndata: {\"text\":\"中文测试\"}\r\n\r\n".as_bytes();
        // 在多字节汉字中间切分 chunk
        let split_at = full.iter().position(|&b| b >= 0x80).unwrap() + 1;
        let mut buf = Vec::new();
        buf.extend_from_slice(&full[..split_at]);
        assert!(drain_sse_frame(&mut buf, false).is_none());
        buf.extend_from_slice(&full[split_at..]);
        let (ev, data) = drain_sse_frame(&mut buf, false).expect("frame");
        assert_eq!(ev, "content_block_delta");
        assert_eq!(data, "{\"text\":\"中文测试\"}");
        assert!(buf.is_empty());
    }
}
