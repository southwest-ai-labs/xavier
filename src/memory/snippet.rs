//! Snippet extraction and title resolution module.
//!
//! Re-exports snippet utilities from `xavier-core-logic` and provides
//! smart word-boundary snippet clipping.

pub use xavier_core_logic::snippet::{
    extract, extract_title, find_window, strip_frontmatter, Excerpt, SnippetBudget,
};

/// Helper to check whether a character represents a word/clause boundary delimiter.
fn is_boundary_char(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(
            c,
            '—' | '–'
                | '…'
                | '。'
                | '、'
                | '，'
                | '；'
                | '：'
                | '！'
                | '？'
                | '”'
                | '’'
                | '»'
                | '«'
        )
}

/// Clips a string up to `max` characters (not bytes), cutting cleanly at a word
/// (whitespace or punctuation) boundary before `max` characters to avoid splitting
/// words in half.
pub fn clip_chars(s: &str, max: usize) -> &str {
    if s.is_empty() || max == 0 {
        return "";
    }
    let char_count = s.chars().count();
    if char_count <= max {
        return s;
    }

    // Find the byte offset corresponding to `max` chars
    let mut byte_limit = 0;
    for (i, c) in s.chars().enumerate() {
        if i == max {
            break;
        }
        byte_limit += c.len_utf8();
    }

    let prefix = &s[..byte_limit];
    let next_char = s[byte_limit..].chars().next().unwrap_or(' ');
    if is_boundary_char(next_char) {
        return prefix.trim_end();
    }

    // Search backwards for the last whitespace or punctuation boundary
    if let Some((idx, _)) = prefix.char_indices().rfind(|(_, c)| is_boundary_char(*c)) {
        let trimmed = &prefix[..idx];
        let trimmed_end = trimmed.trim_end();
        if !trimmed_end.is_empty() {
            return trimmed_end;
        }
    }

    // Fallback: if no boundary exists (e.g. single unbroken word/token),
    // truncate at character limit
    prefix
}

/// Truncates `text` at a whitespace or punctuation boundary before `max_chars`
/// and appends a clean ellipsis `...` only if truncated.
pub fn clip_smart_boundary(text: &str, max_chars: usize) -> String {
    if text.is_empty() || max_chars == 0 {
        return String::new();
    }
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return text.to_string();
    }

    let clipped = clip_chars(text, max_chars);
    let clean = clipped.trim_end_matches(['.', ' ', '\t', '\r', '\n']);
    if clean.is_empty() {
        String::new()
    } else {
        format!("{clean}...")
    }
}

/// Extract a `max_chars` window of `text` centred on the first query match.
///
/// Query tokens are alphanumeric runs, lowercased; tokens of at least three
/// characters are preferred, falling back to every non-empty token. The
/// returned window holds at most `max_chars` characters (ellipsis markers
/// included), preferring word boundaries at both ends, with a leading `…`
/// when the window starts after the beginning of `text` and a trailing `…`
/// when it ends before the end. Without a match this falls back to
/// [`clip_smart_boundary`]. All indexing is by `char`, never by byte, so
/// multi-byte UTF-8 content cannot panic or split a scalar value.
pub fn extract_query_window(text: &str, query: &str, max_chars: usize) -> String {
    if text.is_empty() || max_chars == 0 {
        return String::new();
    }
    let text_chars: Vec<char> = text.chars().collect();
    let total = text_chars.len();
    if total <= max_chars {
        return text.to_string();
    }
    if max_chars <= 2 {
        return clip_smart_boundary(text, max_chars);
    }

    // Lowercased alphanumeric tokens from the query.
    let mut tokens: Vec<Vec<char>> = Vec::new();
    let mut current: Vec<char> = Vec::new();
    for c in query.chars() {
        if c.is_alphanumeric() {
            current.extend(c.to_lowercase());
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    let preferred: Vec<&Vec<char>> = tokens.iter().filter(|t| t.len() >= 3).collect();
    let candidates: Vec<&Vec<char>> = if preferred.is_empty() {
        tokens.iter().collect()
    } else {
        preferred
    };
    if candidates.is_empty() {
        return clip_smart_boundary(text, max_chars);
    }

    // Lowercase the text once, remembering which original char each
    // lowercased char came from (lowercasing can expand a char, e.g. 'İ').
    let mut lower_chars: Vec<char> = Vec::with_capacity(total);
    let mut lower_to_orig: Vec<usize> = Vec::with_capacity(total);
    for (idx, ch) in text_chars.iter().enumerate() {
        for lc in ch.to_lowercase() {
            lower_chars.push(lc);
            lower_to_orig.push(idx);
        }
    }

    // Earliest case-insensitive match of any candidate token, in original
    // char coordinates (end exclusive).
    let mut found: Option<(usize, usize)> = None;
    'scan: for start in 0..lower_chars.len() {
        for token in &candidates {
            if token.is_empty() || start + token.len() > lower_chars.len() {
                continue;
            }
            if lower_chars[start..start + token.len()] == **token {
                let orig_start = lower_to_orig[start];
                let orig_end = lower_to_orig[start + token.len() - 1] + 1;
                found = Some((orig_start, orig_end));
                break 'scan;
            }
        }
    }
    let Some((match_start, match_end)) = found else {
        return clip_smart_boundary(text, max_chars);
    };

    let window_for = |target: usize| -> (usize, usize) {
        if target == 0 {
            return (match_start, match_start);
        }
        let match_len = match_end - match_start;
        if match_len >= target {
            return (match_start, match_start + target);
        }
        let remaining = target - match_len;
        let mut start = match_start.saturating_sub(remaining / 2);
        let mut end = start + target;
        if end > total {
            end = total;
            start = end.saturating_sub(target);
        }
        (start, end)
    };

    // Reserve room for the ellipsis markers inside `max_chars`; recompute
    // until the marker count for the chosen window stabilises.
    let mut target = max_chars;
    let (mut start, mut end) = window_for(target);
    for _ in 0..3 {
        let markers = usize::from(start > 0) + usize::from(end < total);
        let desired = max_chars.saturating_sub(markers);
        if desired == target {
            break;
        }
        target = desired;
        (start, end) = window_for(target);
    }

    // Adjust the start to a word boundary when that keeps the match intact.
    if start > 0
        && start < match_start
        && text_chars[start - 1].is_alphanumeric()
        && text_chars[start].is_alphanumeric()
    {
        if let Some(rel) = text_chars[start..match_start]
            .iter()
            .position(|c| is_boundary_char(*c))
        {
            start += rel + 1;
        }
    }
    while start < match_start && text_chars[start].is_whitespace() {
        start += 1;
    }

    // Adjust the end to a word boundary when that keeps the match intact.
    if end < total
        && end > match_end
        && text_chars[end - 1].is_alphanumeric()
        && text_chars[end].is_alphanumeric()
    {
        if let Some(rel) = text_chars[match_end..end]
            .iter()
            .rposition(|c| is_boundary_char(*c))
        {
            end = match_end + rel;
        }
    }
    while end > match_end && text_chars[end - 1].is_whitespace() {
        end -= 1;
    }

    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&text_chars[start..end]);
    if end < total {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_within_budget_no_ellipsis() {
        let text = "cargo clippy";
        assert_eq!(clip_smart_boundary(text, 20), "cargo clippy");
        assert_eq!(clip_smart_boundary(text, 12), "cargo clippy");
    }

    #[test]
    fn test_avoids_cutting_word_in_half() {
        let text = "cargo clippy for linting";
        // 10 chars ("cargo clip") rigidly cuts "clippy" into "clip"
        // With smart boundary it backtracks to "cargo" and appends clean ellipsis
        assert_eq!(clip_smart_boundary(text, 10), "cargo...");
        // 15 chars ("cargo clippy fo") cuts "for", preserving full word "clippy"
        assert_eq!(clip_smart_boundary(text, 15), "cargo clippy...");
    }

    #[test]
    fn test_punctuation_boundaries() {
        let text = "hello, world! how are you?";
        assert_eq!(clip_smart_boundary(text, 14), "hello, world!...");

        let text_dots = "completed task successfully.";
        assert_eq!(clip_smart_boundary(text_dots, 18), "completed task...");
    }

    #[test]
    fn test_empty_and_zero_max_chars() {
        assert_eq!(clip_smart_boundary("", 10), "");
        assert_eq!(clip_smart_boundary("hello", 0), "");
    }

    #[test]
    fn test_unbroken_token_fallback() {
        let long_token = "Supercalifragilisticexpialidocious";
        assert_eq!(clip_smart_boundary(long_token, 10), "Supercalif...");
    }

    #[test]
    fn test_code_blocks() {
        let code = "```rust\nfn main() {\n    println!(\"hello\");\n}\n```";
        let clipped = clip_smart_boundary(code, 15);
        assert!(clipped.ends_with("..."));
        assert!(!clipped.contains("println"));
    }

    #[test]
    fn test_multibyte_utf8_strings() {
        let emoji_text = "🦀 🚀 🎯 ⚡ 📦 testing multi-byte UTF-8 emojis";
        let clipped = clip_smart_boundary(emoji_text, 8);
        assert_eq!(clipped, "🦀 🚀 🎯 ⚡...");

        let cjk_text = "你好世界，欢迎使用 Xavier 记忆系统";
        let clipped_cjk = clip_smart_boundary(cjk_text, 7);
        assert_eq!(clipped_cjk, "你好世界...");
    }

    #[test]
    fn extract_query_window_match_at_end_of_long_doc() {
        let mut text = "filler word ".repeat(60);
        text.push_str("the secret xylophone codeword appears here");
        let window = extract_query_window(&text, "xylophone", 240);
        assert!(window.contains("xylophone"), "{window}");
        assert!(window.starts_with('…'), "{window}");
        assert!(window.chars().count() <= 242, "{window}");
        assert!(
            !window.starts_with("filler"),
            "window must be centred on the match, not the doc start: {window}"
        );
    }

    #[test]
    fn extract_query_window_unicode_accents_safe() {
        let mut text = "🦀🚀 café résumé naïve façade ".repeat(20);
        text.push_str("La REUNIÓN del equipo está al final 🚀✨");
        let window = extract_query_window(&text, "reunión", 240);
        assert!(window.contains("REUNIÓN"), "{window}");
        assert!(window.starts_with('…'), "{window}");
        assert!(window.chars().count() <= 242, "{window}");

        let cjk = "你好世界，欢迎使用 Xavier 记忆系统".repeat(30);
        let window_cjk = extract_query_window(&cjk, "记忆", 240);
        assert!(window_cjk.contains("记忆"), "{window_cjk}");
    }

    #[test]
    fn extract_query_window_fallback_without_match() {
        let text = "hello world ".repeat(50);
        let window = extract_query_window(&text, "absenttoken", 100);
        assert_eq!(window, clip_smart_boundary(&text, 100));
        assert!(window.ends_with("..."), "{window}");
    }

    #[test]
    fn extract_query_window_short_text_returned_whole() {
        assert_eq!(
            extract_query_window("short reunión doc", "reunión", 240),
            "short reunión doc"
        );
        assert_eq!(extract_query_window("", "reunión", 240), "");
        assert_eq!(extract_query_window("some text", "some", 0), "");
    }
}
