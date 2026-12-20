//! ICU dictionary boundaries in UTF-8 byte offsets for the Thai analyzer.
use icu_segmenter::{WordSegmenter, iterators::WordBreakIterator, scaffold::Utf8};
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

#[derive(Clone)]
pub(super) struct ThaiTokenizer;

pub(super) struct Words<'a> {
    text: &'a str,
    boundaries: WordBreakIterator<'static, 'a, Utf8>,
    start: usize,
    token: Token,
}

impl Tokenizer for ThaiTokenizer {
    type TokenStream<'a> = Words<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Words<'a> {
        Words {
            text,
            boundaries: WordSegmenter::new_dictionary(Default::default()).segment_str(text),
            start: 0,
            token: Token::default(),
        }
    }
}

impl TokenStream for Words<'_> {
    fn advance(&mut self) -> bool {
        while let Some(end) = self.boundaries.next() {
            let start = std::mem::replace(&mut self.start, end);
            if !self.boundaries.is_word_like() {
                continue;
            }
            self.token.position = self.token.position.wrapping_add(1);
            self.token.offset_from = start;
            self.token.offset_to = end;
            self.token.text.clear();
            self.token.text.push_str(&self.text[start..end]);
            return true;
        }
        false
    }

    fn token(&self) -> &Token {
        &self.token
    }
    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}

#[test]
fn dictionary_boundaries_stopwords_digits_and_offsets() {
    let text = "ภาษาไทย และ Rust ๑๒๓";
    let mut analyzer = super::lucene_analyzer(super::Analyzer::ThaiLucene);
    let mut words = analyzer.token_stream(text);
    let mut actual = Vec::new();
    while words.advance() {
        let token = words.token();
        actual.push((
            token.text.clone(),
            &text[token.offset_from..token.offset_to],
            token.position,
        ));
    }
    assert_eq!(
        actual,
        [
            ("ภาษา".into(), "ภาษา", 0),
            ("ไทย".into(), "ไทย", 1),
            ("rust".into(), "Rust", 3),
            ("123".into(), "๑๒๓", 4),
        ]
    );
}
