//! Pure helpers for the Memory page: highlighting search matches and encoding the query.

/// One run of the entry text: either a search match or the plain text around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub text: String,
    pub matched: bool,
}

/// Split `text` into runs around every case-insensitive occurrence of `query`. The returned
/// runs cover the original text exactly, so joining them gives `text` back.
pub fn highlight(text: &str, query: &str) -> Vec<Part> {
    let needle = query.trim();
    if needle.is_empty() || text.is_empty() {
        return vec![Part {
            text: text.to_owned(),
            matched: false,
        }];
    }
    let needle: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return vec![Part {
            text: text.to_owned(),
            matched: false,
        }];
    }

    let original: Vec<char> = text.chars().collect();
    let mut lowered: Vec<(usize, char)> = Vec::new();
    for (index, character) in original.iter().enumerate() {
        for lower in character.to_lowercase() {
            lowered.push((index, lower));
        }
    }
    let flat: Vec<char> = lowered.iter().map(|(_, character)| *character).collect();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut cursor = 0;
    while cursor + needle.len() <= flat.len() {
        if flat[cursor..cursor + needle.len()] == needle[..] {
            let start = lowered[cursor].0;
            let end = lowered[cursor + needle.len() - 1].0 + 1;
            if let Some(last) = ranges.last_mut() {
                if start <= last.1 {
                    last.1 = end;
                } else {
                    ranges.push((start, end));
                }
            } else {
                ranges.push((start, end));
            }
            cursor += needle.len();
        } else {
            cursor += 1;
        }
    }
    if ranges.is_empty() {
        return vec![Part {
            text: text.to_owned(),
            matched: false,
        }];
    }

    let mut parts = Vec::new();
    let mut cursor = 0;
    for (start, end) in ranges {
        if start > cursor {
            parts.push(Part {
                text: original[cursor..start].iter().collect(),
                matched: false,
            });
        }
        parts.push(Part {
            text: original[start..end].iter().collect(),
            matched: true,
        });
        cursor = end;
    }
    if cursor < original.len() {
        parts.push(Part {
            text: original[cursor..].iter().collect(),
            matched: false,
        });
    }
    parts
}

/// Percent-encode one query-string component.
pub fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(parts: &[Part]) -> String {
        parts.iter().map(|part| part.text.as_str()).collect()
    }

    #[test]
    fn highlight_keeps_the_original_text_and_marks_every_hit() {
        let parts = highlight("Dark mode and dark coffee", "dark");
        assert_eq!(joined(&parts), "Dark mode and dark coffee");
        assert_eq!(
            parts,
            vec![
                Part {
                    text: "Dark".to_owned(),
                    matched: true
                },
                Part {
                    text: " mode and ".to_owned(),
                    matched: false
                },
                Part {
                    text: "dark".to_owned(),
                    matched: true
                },
                Part {
                    text: " coffee".to_owned(),
                    matched: false
                },
            ]
        );
    }

    #[test]
    fn highlight_handles_unicode_case_and_no_match() {
        let parts = highlight("Prefers warm interiors", "WARM");
        assert_eq!(joined(&parts), "Prefers warm interiors");
        assert_eq!(parts[1].text, "warm");
        assert!(parts[1].matched);

        let accented = highlight("Likes café au lait", "CAFÉ");
        assert_eq!(joined(&accented), "Likes café au lait");
        assert_eq!(accented[1].text, "café");
        assert!(accented[1].matched);

        let none = highlight("Prefers warm interiors", "coffee");
        assert_eq!(none.len(), 1);
        assert!(!none[0].matched);
    }

    #[test]
    fn highlight_handles_empty_query_and_overlapping_lookalikes() {
        let plain = highlight("abc", "  ");
        assert_eq!(
            plain,
            vec![Part {
                text: "abc".to_owned(),
                matched: false
            }]
        );
        let repeated = highlight("aaaa", "aa");
        assert_eq!(joined(&repeated), "aaaa");
        assert_eq!(
            repeated,
            vec![Part {
                text: "aaaa".to_owned(),
                matched: true
            }]
        );
    }

    #[test]
    fn encode_component_escapes_query_characters() {
        assert_eq!(
            encode_component("dark mode / café & more"),
            "dark%20mode%20%2F%20caf%C3%A9%20%26%20more"
        );
    }
}
