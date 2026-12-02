//! BCP 47 language tags, as far as captions need them.

/// BCP 47 for a language not known. Translators get it when the recognizer did not say which
/// language it heard.
pub const UNDETERMINED: &str = "und";

/// `en-US` and `en` are the same language for translation purposes.
pub fn primary(tag: &str) -> &str {
    tag.split(['-', '_']).next().unwrap_or(tag)
}

/// The primary language of a spoken language, for engines that take no more; `None` asks them
/// to detect it.
pub fn primary_of(tag: Option<&str>) -> Option<String> {
    tag.map(|tag| primary(tag).to_owned())
}

/// Tags, and each of their parts, are case-insensitive: `zh-Hant` is `zh-hant`.
pub fn same_tag(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Chinese in traditional characters: `zh-Hant`, or a region that writes them.
pub fn traditional_chinese(tag: &str) -> bool {
    same_tag(primary(tag), "zh")
        && tag
            .split(['-', '_'])
            .skip(1)
            .any(|part| ["hant", "tw", "hk", "mo"].iter().any(|t| same_tag(part, t)))
}

/// Text in `a` reads as `b` without translation. Chinese scripts count as different.
pub fn same_language(a: &str, b: &str) -> bool {
    same_tag(primary(a), primary(b)) && traditional_chinese(a) == traditional_chinese(b)
}

/// Words are written with spaces between them. Chinese and Japanese write none.
pub fn spaced(tag: &str) -> bool {
    !["zh", "ja"].iter().any(|t| same_tag(primary(tag), t))
}

/// Punctuation that ends a sentence, in Latin and in full-width (Chinese, Japanese) scripts.
const SENTENCE_ENDS: [char; 6] = ['.', '?', '!', '。', '？', '！'];
/// Punctuation that ends a clause inside a sentence.
const CLAUSE_ENDS: [char; 7] = [',', ';', ':', '、', '，', '；', '：'];

/// `word`, or text, ends with the punctuation that ends a sentence.
pub fn ends_sentence(word: &str) -> bool {
    word.trim_end().ends_with(SENTENCE_ENDS)
}

/// `word`, or text, ends with the punctuation that ends a clause or a sentence.
pub fn ends_clause(word: &str) -> bool {
    ends_sentence(word) || word.trim_end().ends_with(CLAUSE_ENDS)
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
        assert!(!spaced("ja-JP"));
        assert!(!spaced("ZH-Hant"));
        assert!(spaced("id"));
    }

    #[test]
    fn sentences_end_before_clauses() {
        assert!(ends_sentence("home."));
        assert!(ends_sentence("ですか？"));
        assert!(!ends_sentence("Listeners,"));
        assert!(ends_clause("Listeners,"));
        assert!(ends_clause("你好，"));
        assert!(ends_clause("asks."));
        assert!(!ends_clause("3.5"));
    }
}
