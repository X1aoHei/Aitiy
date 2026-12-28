/// Bounding box + text of a single recognized word or text segment.
#[derive(Debug, Clone)]
pub struct WordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[inline]
pub fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2EFF // CJK Radicals Supplement
            | 0x3000..=0x303F // CJK Symbols and Punctuation
            | 0x3040..=0x30FF // Hiragana & Katakana
            | 0x3400..=0x4DBF // CJK Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFE30..=0xFE4F // CJK Compatibility Forms
            | 0xFF00..=0xFFEF // Halfwidth & Fullwidth Forms (，。！？：；（）【】)
    )
}

#[inline]
fn is_cjk_opening_punct(ch: char) -> bool {
    matches!(ch, '（' | '【' | '《' | '「' | '『' | '“' | '‘' | '〈' | '〔')
}

#[inline]
fn is_cjk_closing_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。' | '、' | '；' | '：' | '！' | '？' | '）' | '】' | '》' | '」' | '』' | '”' | '’' | '〉' | '〕'
    )
}

/// Removes bogus spaces that `Windows.Media.Ocr` inserts between adjacent CJK characters and
/// full-width punctuation (e.g. `"今 天 天 气 很 好"` -> `"今天天气很好"`), while keeping real
/// spaces between English words, numbers, and code tokens.
pub fn clean_cjk_spacing(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ' ' {
            // Collapse runs of spaces only when deciding whether a single separator space is bogus
            let mut j = i;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            let space_count = j - i;
            let prev = out.chars().last();
            let next = chars.get(j).copied();
            if space_count == 1 {
                if let (Some(p), Some(n)) = (prev, next) {
                    let drop_space = (is_cjk_char(p) && is_cjk_char(n))
                        || (is_cjk_char(p) && is_cjk_closing_punct(n))
                        || (is_cjk_opening_punct(p) && is_cjk_char(n))
                        || (is_cjk_closing_punct(p) && (is_cjk_char(n) || n.is_ascii_alphanumeric()))
                        || ((is_cjk_char(p) || p.is_ascii_alphanumeric()) && is_cjk_closing_punct(n))
                        || (is_cjk_opening_punct(p) && n.is_ascii_alphanumeric());
                    if drop_space {
                        i = j;
                        continue;
                    }
                }
            }
            for _ in 0..space_count {
                out.push(' ');
            }
            i = j;
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out.trim().to_string()
}

/// Joins word boxes belonging to a single visual text line using their horizontal geometry.
/// Preserves deliberate multi-column gaps (`gap > 0.65 * avg_h`) and ASCII word spaces,
/// while eliminating WinRT's artificial spaces between adjacent Chinese characters.
pub fn join_line_words(words: &[WordBox]) -> String {
    if words.is_empty() {
        return String::new();
    }
    let mut sorted: Vec<&WordBox> = words.iter().filter(|w| !w.text.trim().is_empty()).collect();
    if sorted.is_empty() {
        return String::new();
    }
    sorted.sort_by(|a, b| a.x.total_cmp(&b.x));

    let avg_h = (sorted.iter().map(|w| w.height.max(8.0)).sum::<f32>() / sorted.len() as f32).max(10.0);
    let mut out = String::new();
    let mut prev_right = 0.0f32;
    let mut prev_last: Option<char> = None;

    for (idx, w) in sorted.iter().enumerate() {
        let piece = clean_cjk_spacing(w.text.trim());
        if piece.is_empty() {
            continue;
        }
        let first_ch = piece.chars().next();
        if idx > 0 && !out.is_empty() {
            let gap = w.x - prev_right;
            let both_cjk = prev_last.is_some_and(is_cjk_char) && first_ch.is_some_and(is_cjk_char);
            let punct_glue = first_ch.is_some_and(is_cjk_closing_punct)
                || prev_last.is_some_and(is_cjk_opening_punct);

            if gap >= avg_h * 1.45 {
                // Wide visual column gap (table / key-value layout)
                out.push_str("  ");
            } else if gap >= avg_h * 0.65 {
                // Clear deliberate space even between CJK columns
                out.push(' ');
            } else if !both_cjk && !punct_glue {
                // Standard space between ASCII / Latin / mixed tokens unless tight punctuation
                let tight_ascii_punct = first_ch.is_some_and(|c| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '}'))
                    || prev_last.is_some_and(|c| matches!(c, '(' | '[' | '{'));
                if !tight_ascii_punct || gap >= avg_h * 0.25 {
                    out.push(' ');
                }
            }
        }
        prev_last = piece.chars().last();
        prev_right = w.x + w.width;
        out.push_str(&piece);
    }

    clean_cjk_spacing(&out)
}

/// Deduplicates overlapping boundary lines produced when slicing a tall image into tiles.
pub fn merge_tiled_lines(tile_lines: &[Vec<String>]) -> Vec<String> {
    let mut merged: Vec<String> = Vec::new();
    for lines in tile_lines {
        let cleaned: Vec<String> = lines
            .iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        if merged.is_empty() {
            merged.extend(cleaned);
            continue;
        }
        // Check if the first k lines of the new tile match the last k lines of merged (k = 1..=5)
        let max_k = merged.len().min(cleaned.len()).min(5);
        let mut overlap = 0usize;
        for k in (1..=max_k).rev() {
            let tail = &merged[merged.len() - k..];
            let head = &cleaned[..k];
            if tail
                .iter()
                .zip(head.iter())
                .all(|(a, b)| normalize_for_dedup(a) == normalize_for_dedup(b))
            {
                overlap = k;
                break;
            }
        }
        merged.extend(cleaned.into_iter().skip(overlap));
    }
    merged
}

fn normalize_for_dedup(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Heuristic quality score used to pick the cleaner recognition pass when running dual-pass OCR
/// (e.g., standard vs dark-mode inverted vs high-contrast fallback).
pub fn score_ocr_quality(lines: &[String]) -> f32 {
    let mut score = 0.0f32;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut valid = 0u32;
        let mut noisy = 0u32;
        for ch in trimmed.chars() {
            if is_cjk_char(ch) {
                valid += 1;
                score += 2.2;
            } else if ch.is_ascii_alphanumeric() {
                valid += 1;
                score += 1.3;
            } else if ch.is_whitespace() {
                score += 0.1;
            } else if matches!(
                ch,
                '.' | ',' | ':' | ';' | '!' | '?' | '-' | '_' | '/' | '\\' | '(' | ')' | '[' | ']'
                    | '{' | '}' | '=' | '+' | '*' | '@' | '#' | '%' | '&' | '"' | '\'' | '<' | '>'
            ) {
                score += 0.35;
            } else {
                noisy += 1;
                score -= 1.5;
            }
        }
        if valid >= 2 && noisy == 0 {
            score += 1.5;
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_winrt_cjk_spaces_while_preserving_english() {
        assert_eq!(clean_cjk_spacing("今 天 天 气 很 好"), "今天天气很好");
        assert_eq!(
            clean_cjk_spacing("截 图 识 别 Hello World 123 ， 准 确 率 高"),
            "截图识别 Hello World 123，准确率高"
        );
        assert_eq!(
            clean_cjk_spacing("fn main ( ) -> Result < ( ) >"),
            "fn main ( ) -> Result < ( ) >"
        );
    }

    #[test]
    fn joins_word_boxes_respecting_geometry_and_cjk() {
        let words = vec![
            WordBox { text: "截".into(), x: 10.0, y: 10.0, width: 16.0, height: 18.0 },
            WordBox { text: "图".into(), x: 27.0, y: 10.0, width: 16.0, height: 18.0 },
            WordBox { text: "OCR".into(), x: 46.0, y: 10.0, width: 34.0, height: 18.0 },
            WordBox { text: "状态".into(), x: 120.0, y: 10.0, width: 32.0, height: 18.0 },
        ];
        assert_eq!(join_line_words(&words), "截图 OCR  状态");
    }

    #[test]
    fn merges_overlapping_tile_lines_cleanly() {
        let tiles = vec![
            vec!["第一行".into(), "第二行".into(), "第三行".into()],
            vec!["第二行".into(), "第三行".into(), "第四行".into()],
        ];
        assert_eq!(
            merge_tiled_lines(&tiles),
            vec!["第一行", "第二行", "第三行", "第四行"]
        );
    }

    #[test]
    fn quality_score_prefers_readable_text_over_garbage() {
        let good = vec!["欢迎使用 Aitiy 截图识别".into()];
        let bad = vec!["~^`|¤§".into()];
        assert!(score_ocr_quality(&good) > score_ocr_quality(&bad));
    }
}
