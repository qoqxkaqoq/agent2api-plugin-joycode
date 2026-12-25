//! JoyCode 网关额外一层 SSE framing 的增量还原：
//!   Anthropic:  `data: event: X` + 空行 + `data: data: Y`  ->  `event: X\ndata: Y\n\n`
//!   Responses:  `data: event: X` + 空行 + `data: data: Y`  ->  `event: X\ndata: Y\n\n`
//! 标准 SSE（未包裹）原样透传；跨 chunk 截断的前缀通过行缓冲处理；EOF 不输出孤立的 event 名。

#[derive(Default)]
pub struct JoySseDeframer {
    pending: Vec<u8>,
    held_event: Option<String>,
    awaiting_data: bool,
}

impl JoySseDeframer {
    pub fn new() -> Self { Self::default() }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::with_capacity(bytes.len() + 64);
        let mut start = 0;
        while let Some(rel) = self.pending[start..].iter().position(|b| *b == b'\n') {
            let end = start + rel;
            let mut line = &self.pending[start..end];
            if line.last() == Some(&b'\r') { line = &line[..line.len() - 1]; }
            let text = String::from_utf8_lossy(line);
            Self::process_line(&text, &mut out, &mut self.held_event, &mut self.awaiting_data);
            start = end + 1;
        }
        if start > 0 { self.pending.drain(..start); }
        out
    }

    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.pending.is_empty() {
            let mut line = std::mem::take(&mut self.pending);
            if line.last() == Some(&b'\r') { line.pop(); }
            let text = String::from_utf8_lossy(&line);
            Self::process_line(&text, &mut out, &mut self.held_event, &mut self.awaiting_data);
        }
        // 丢弃没有 data 配对的孤立 event 名；补帧尾空行，确保最后一个完整帧被下游消费。
        self.held_event = None;
        self.awaiting_data = false;
        out.extend_from_slice(b"\n\n");
        out
    }

    fn process_line(body: &str, out: &mut Vec<u8>, held_event: &mut Option<String>, awaiting_data: &mut bool) {
        if let Some(rest) = body.strip_prefix("data: event: ") {
            *held_event = Some(rest.trim().to_string());
            *awaiting_data = true;
            return;
        }
        if let Some(rest) = body.strip_prefix("data: data: ") {
            if let Some(ev) = held_event.take() {
                out.extend_from_slice(format!("event: {ev}\n").as_bytes());
            }
            out.extend_from_slice(format!("data: {rest}\n").as_bytes());
            *awaiting_data = false;
            return;
        }
        if body.is_empty() {
            // data: event 与 data: data 之间的空行要吞掉，让两者合成一个标准 SSE 事件。
            if *awaiting_data && held_event.is_some() { return; }
            *awaiting_data = false;
            out.push(b'\n');
            return;
        }
        if let Some(ev) = held_event.take() {
            out.extend_from_slice(format!("event: {ev}\n").as_bytes());
        }
        *awaiting_data = false;
        out.extend_from_slice(body.as_bytes());
        out.push(b'\n');
    }
}

/// 把已还原为标准 SSE 的字节流切成完整帧（以空行 `\n\n` 结尾的完整字节块）。
#[derive(Default)]
pub struct FrameSplitter {
    buffer: Vec<u8>,
}

impl FrameSplitter {
    pub fn new() -> Self { Self::default() }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while let Some(pos) = find_double_lf(&self.buffer) {
            let mut frame: Vec<u8> = self.buffer.drain(..pos + 2).collect();
            // 去掉多余的前导空行（纯空帧不产生事件，但若含 comment 则保留）。
            while frame.starts_with(b"\n") { frame.remove(0); }
            if !frame.is_empty() { frames.push(frame); }
        }
        frames
    }

    pub fn flush(&mut self) -> Vec<Vec<u8>> {
        if self.buffer.iter().all(|b| b.is_ascii_whitespace()) {
            self.buffer.clear();
            return Vec::new();
        }
        let mut frame = std::mem::take(&mut self.buffer);
        frame.extend_from_slice(b"\n\n");
        vec![frame]
    }
}

fn find_double_lf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\n\n")
}

pub fn frame_data(frame: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(frame).ok()?;
    let mut data: Vec<&str> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            data.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data.is_empty() { None } else { Some(data.join("\n")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_anthropic_and_handles_split_chunks() {
        let mut d = JoySseDeframer::new();
        let raw = b"data: event: message_start\n\ndata: data: {\"type\":\"message_start\"}\n\n: ping\n\ndata: {\"type\":\"content_block_delta\"}\n\ndata: event: message_stop\n\ndata: data: {\"type\":\"message_stop\"}\n\n";
        let mut collected = Vec::new();
        for chunk in raw.chunks(7) {
            collected.extend(d.push(chunk));
        }
        collected.extend(d.finish());
        let mut splitter = FrameSplitter::new();
        let frames = splitter.push(&collected);
        assert_eq!(frames.len(), 4);
        assert_eq!(frame_data(&frames[0]).unwrap(), "{\"type\":\"message_start\"}");
        assert!(String::from_utf8_lossy(&frames[0]).contains("event: message_start\n"));
        assert_eq!(frame_data(&frames[3]).unwrap(), "{\"type\":\"message_stop\"}");
    }

    #[test]
    fn drops_orphan_event_name_at_eof() {
        let mut d = JoySseDeframer::new();
        d.push(b"data: event: response.completed\n\n");
        let tail = d.finish();
        assert!(!String::from_utf8_lossy(&tail).contains("event:"));
    }

    #[test]
    fn standard_sse_untouched_semantics() {
        let mut d = JoySseDeframer::new();
        let mut out = d.push(b"event: response.output_text.delta\ndata: {\"a\":1}\n\n");
        out.extend(d.finish());
        let frames = FrameSplitter::new().push(&out);
        // 第一个帧 + 末尾空帧
        assert!(String::from_utf8_lossy(&frames[0]).contains("event: response.output_text.delta"));
        assert_eq!(frame_data(&frames[0]).unwrap(), "{\"a\":1}");
    }
}
