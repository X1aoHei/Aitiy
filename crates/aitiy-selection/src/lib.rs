use zui_core::Point;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionAction {
    Copy,
    WebSearch,
    ShowQr,
    Base64Encode,
}

/// Pure cross-platform state for the text selection floating toolbar (`Aitiy.SelectionToolbar`).
#[derive(Debug, Clone, Default)]
pub struct SelectionToolbarState {
    pub text: String,
    pub anchor: Point,
    pub visible: bool,
}

impl SelectionToolbarState {
    pub fn show(&mut self, text: String, anchor: Point) {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            self.visible = false;
            return;
        }
        self.text = trimmed;
        self.anchor = anchor;
        self.visible = true;
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }
}

pub fn encode_base64(input: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn encode_url(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_url_encode_work() {
        assert_eq!(encode_base64("Aitiy"), "QWl0aXk=");
        assert_eq!(encode_url("hello world"), "hello%20world");
    }
}
