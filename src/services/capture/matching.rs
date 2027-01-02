//! Pure title-based matching between portal capture streams and Wayland windows.

/// A read-only snapshot of the fields needed to compare one captured stream.
///
/// The Dock coordinator owns synchronization and constructs these candidates
/// while holding its stream registry lock. Matching itself performs no I/O,
/// locking, or PipeWire operations.
pub(crate) struct StreamTitleCandidate<'a> {
    pub(crate) index: usize,
    pub(crate) title: &'a str,
    pub(crate) window_id: Option<u32>,
    pub(crate) app_id: Option<&'a str>,
}

/// Normalize escaped strings as reported by Wayland and the ScreenCast portal.
pub(crate) fn normalize_title(title: &str) -> String {
    let mut result = String::with_capacity(title.len());
    let chars: Vec<char> = title.chars().collect();
    let len = chars.len();
    let mut i = 0;
    while i < len {
        if chars[i] == '\\' && i + 1 < len {
            let next = chars[i + 1];
            match next {
                '"' => {
                    result.push('"');
                    i += 2;
                }
                'n' => {
                    result.push('\n');
                    i += 2;
                }
                't' => {
                    result.push('\t');
                    i += 2;
                }
                '\\' => {
                    result.push('\\');
                    i += 2;
                }
                'u' if i + 2 < len && chars[i + 2] == '{' => {
                    let end = (i + 3..len.min(i + 10)).find(|&j| chars[j] == '}');
                    if let Some(brace_end) = end {
                        let hex_chars = &chars[i + 3..brace_end];
                        let hex_str: String = hex_chars.iter().collect();
                        if (1..=6).contains(&hex_chars.len())
                            && hex_chars.iter().all(|ch| ch.is_ascii_hexdigit())
                        {
                            if let Ok(code) = u32::from_str_radix(&hex_str, 16) {
                                if let Some(ch) = char::from_u32(code) {
                                    result.push(ch);
                                    i = brace_end + 1;
                                    continue;
                                }
                            }
                        }
                    }
                    result.push(chars[i]);
                    i += 1;
                }
                _ => {
                    result.push(chars[i]);
                    i += 1;
                }
            }
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }
    result
}

/// Remove the 32-hex-character suffix added by the portal, then normalize.
pub(crate) fn strip_portal_hash(title: &str) -> String {
    if let Some(pos) = title.rfind(" (") {
        let suffix = &title[pos + 2..];
        if suffix.ends_with(')') {
            let inner = &suffix[..suffix.len() - 1];
            if inner.len() == 32 && inner.chars().all(|c| c.is_ascii_hexdigit()) {
                return normalize_title(title[..pos].trim_end());
            }
        }
    }

    normalize_title(title)
}

/// Find the first stream matching a Wayland title using Dock's established
/// ordered matching rules: exact, partial, starts-with, word-prefix, then
/// significant-word containment. Bound streams and excluded indices are not
/// stolen, and known app IDs must not conflict.
pub(crate) fn find_stream_by_title(
    title: &str,
    candidates: &[StreamTitleCandidate<'_>],
    exclude: &[usize],
    window_id: Option<u32>,
    app_id: Option<&str>,
) -> Option<usize> {
    if title.is_empty() {
        return None;
    }

    let normalized_title = normalize_title(title);
    let title_lower = normalized_title.to_lowercase();
    let title_words: Vec<&str> = title_lower.split_whitespace().collect();
    let is_short_single_word = title_words.len() <= 1 && title.len() <= 4;

    let available = |candidate: &StreamTitleCandidate<'_>| {
        !exclude.contains(&candidate.index)
            && candidate
                .window_id
                .is_none_or(|bound_window_id| Some(bound_window_id) == window_id)
            && !matches!((app_id, candidate.app_id), (Some(query), Some(stream)) if query != stream)
    };

    for candidate in candidates.iter().filter(|candidate| available(candidate)) {
        if strip_portal_hash(candidate.title) == normalized_title {
            return Some(candidate.index);
        }
    }

    if !is_short_single_word {
        for candidate in candidates
            .iter()
            .filter(|candidate| available(candidate) && !candidate.title.is_empty())
        {
            let stream_title = strip_portal_hash(candidate.title).to_lowercase();
            if stream_title.contains(&title_lower) || title_lower.contains(&stream_title) {
                return Some(candidate.index);
            }
        }
    }

    for candidate in candidates
        .iter()
        .filter(|candidate| available(candidate) && !candidate.title.is_empty())
    {
        if strip_portal_hash(candidate.title)
            .to_lowercase()
            .starts_with(&title_lower)
        {
            return Some(candidate.index);
        }
    }

    if title_words.len() >= 3 {
        let prefix_count = title_words.len().min(3);
        for candidate in candidates
            .iter()
            .filter(|candidate| available(candidate) && !candidate.title.is_empty())
        {
            let stream_title = strip_portal_hash(candidate.title).to_lowercase();
            let stream_words: Vec<&str> = stream_title.split_whitespace().collect();
            let stream_prefix_count = stream_words.len().min(prefix_count);
            if stream_prefix_count >= 2 {
                let matches = (0..stream_prefix_count)
                    .filter(|&word| title_words[word] == stream_words[word])
                    .count();
                if matches >= 2 {
                    return Some(candidate.index);
                }
            }
        }
    }

    let significant_words: Vec<&str> = title_lower
        .split_whitespace()
        .filter(|word| word.len() > 4)
        .collect();
    for candidate in candidates
        .iter()
        .filter(|candidate| available(candidate) && !candidate.title.is_empty())
    {
        let stream_title = strip_portal_hash(candidate.title).to_lowercase();
        if significant_words
            .iter()
            .any(|word| stream_title.contains(word))
        {
            return Some(candidate.index);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(index: usize, title: &'static str) -> StreamTitleCandidate<'static> {
        StreamTitleCandidate {
            index,
            title,
            window_id: None,
            app_id: None,
        }
    }

    #[test]
    fn normalizes_supported_escapes_and_preserves_unknown_ones() {
        assert_eq!(
            normalize_title(r#"one\"two\n\t\\\u{200b}\q"#),
            "one\"two\n\t\\\u{200b}\\q"
        );
        assert_eq!(normalize_title(r#"max\u{10ffff}"#), "max\u{10ffff}");
        assert_eq!(normalize_title(r#"bad\u{110000}"#), r#"bad\u{110000}"#);
    }

    #[test]
    fn strips_only_portal_hash_suffix_and_trailing_space() {
        assert_eq!(
            strip_portal_hash("Editor window   (0123456789abcdef0123456789ABCDEF)"),
            "Editor window"
        );
        assert_eq!(
            strip_portal_hash("Editor window (not-a-hash)"),
            "Editor window (not-a-hash)"
        );
    }

    #[test]
    fn exact_match_has_precedence_over_earlier_partial_match() {
        let candidates = [candidate(0, "Browser – report"), candidate(1, "Browser")];
        assert_eq!(
            find_stream_by_title("Browser", &candidates, &[], None, None),
            Some(1)
        );
    }

    #[test]
    fn short_titles_skip_substring_matches_but_allow_prefix_matches() {
        let candidates = [candidate(0, "A dock utility"), candidate(1, "dock – shell")];
        assert_eq!(
            find_stream_by_title("dock", &candidates, &[], None, None),
            Some(1)
        );
    }

    #[test]
    fn longer_titles_support_partial_prefix_and_significant_word_matches() {
        let partial = [candidate(3, "a document - Editor")];
        assert_eq!(
            find_stream_by_title("document", &partial, &[], None, None),
            Some(3)
        );

        let prefix = [candidate(4, "Project report - Editor")];
        assert_eq!(
            find_stream_by_title("Project report version two", &prefix, &[], None, None),
            Some(4)
        );

        let word = [candidate(5, "Notes - Quarterly report")];
        assert_eq!(
            find_stream_by_title("Quarterly status", &word, &[], None, None),
            Some(5)
        );
    }

    #[test]
    fn excludes_other_bound_windows_and_conflicting_apps() {
        let candidates = [
            StreamTitleCandidate {
                index: 0,
                title: "Shared document",
                window_id: Some(11),
                app_id: Some("browser"),
            },
            StreamTitleCandidate {
                index: 1,
                title: "Shared document",
                window_id: Some(12),
                app_id: Some("browser"),
            },
            StreamTitleCandidate {
                index: 2,
                title: "Shared document",
                window_id: None,
                app_id: Some("editor"),
            },
        ];

        assert_eq!(
            find_stream_by_title(
                "Shared document",
                &candidates,
                &[],
                Some(12),
                Some("browser")
            ),
            Some(1)
        );
        assert_eq!(
            find_stream_by_title(
                "Shared document",
                &candidates,
                &[1],
                Some(12),
                Some("browser")
            ),
            None
        );
        assert_eq!(
            find_stream_by_title("Shared document", &candidates, &[], None, Some("browser")),
            None
        );
    }

    #[test]
    fn missing_app_ids_do_not_block_matching_but_empty_titles_do() {
        let candidates = [candidate(0, ""), candidate(1, "Editor - document")];
        assert_eq!(
            find_stream_by_title("Editor - document", &candidates, &[], None, Some("editor")),
            Some(1)
        );
        assert_eq!(find_stream_by_title("", &candidates, &[], None, None), None);
    }
}
