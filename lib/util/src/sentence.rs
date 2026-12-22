//! A service's wording, written in the lower case and without the full stop a
//! surface's own sentence would end it with, made a sentence of its own: what
//! an alert's detail or a panel's notice states.

use alloc::string::String;

/// `text` as a sentence: its first letter a capital and a full stop at its
/// end, unless it already ends a sentence. No text stays none.
#[must_use]
pub fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut sentence = String::with_capacity(text.len() + 1);
    sentence.extend(first.to_uppercase());
    sentence.push_str(chars.as_str());
    if !sentence.ends_with(['.', '!', '?', '\u{2026}']) {
        sentence.push('.');
    }
    sentence
}

#[cfg(test)]
mod tests {
    use super::sentence;

    #[test]
    fn a_service_wording_becomes_a_sentence_once() {
        assert_eq!(
            sentence("the wireless service is not running"),
            "The wireless service is not running."
        );
        assert_eq!(sentence("Already said."), "Already said.");
        assert_eq!(sentence("is it?"), "Is it?");
        assert_eq!(sentence("and so on\u{2026}"), "And so on\u{2026}");
        assert_eq!(sentence("éclair"), "Éclair.");
        assert_eq!(sentence(""), "");
    }
}
