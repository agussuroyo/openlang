//! BCP 47 language tags, as far as captions need them.

/// `en-US` and `en` are the same language for translation purposes.
pub fn primary(tag: &str) -> &str {
    tag.split(['-', '_']).next().unwrap_or(tag)
}

/// Chinese in traditional characters: `zh-Hant`, or a region that writes them.
pub fn traditional_chinese(tag: &str) -> bool {
    primary(tag).eq_ignore_ascii_case("zh")
        && tag.split(['-', '_']).skip(1).any(|part| {
            ["hant", "tw", "hk", "mo"]
                .iter()
                .any(|t| part.eq_ignore_ascii_case(t))
        })
}

/// Text in `a` reads as `b` without translation. Chinese scripts count as different.
pub fn same_language(a: &str, b: &str) -> bool {
    primary(a).eq_ignore_ascii_case(primary(b)) && traditional_chinese(a) == traditional_chinese(b)
}

/// Chinese and Japanese are written without spaces between words.
pub fn word_separator(tag: &str) -> &'static str {
    match primary(tag).to_ascii_lowercase().as_str() {
        "zh" | "ja" => "",
        _ => " ",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_scripts_are_different_languages() {
        assert!(same_language("id-ID", "id"));
        assert!(same_language("zh", "zh-Hans"));
        assert!(same_language("zh-TW", "zh_Hant"));
        assert!(!same_language("zh-CN", "zh-Hant"));
        assert!(!same_language("en", "id"));
    }

    #[test]
    fn only_chinese_and_japanese_go_without_spaces() {
        assert_eq!(word_separator("ja-JP"), "");
        assert_eq!(word_separator("zh-Hant"), "");
        assert_eq!(word_separator("id"), " ");
    }
}
