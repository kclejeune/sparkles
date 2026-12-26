//! The Snowball stemmers of the plain language analyzers (`english`, `dutch` and the
//! others that `--text-lang` names) as a token filter over `rust-stemmers`.
//!
//! Tantivy's own `Stemmer` filter moved from `rust-stemmers` to a library that follows a
//! later Snowball release and gives other stems for most of these languages. A text index
//! holds the stems it was built with, and a search for another stem of the same word finds
//! nothing, so the filter here keeps the stems of existing indexes.

use rust_stemmers::{Algorithm, Stemmer};
use tantivy::tokenizer::{Language, Token, TokenFilter, TokenStream, Tokenizer};

/// The stemmer of one language as a token filter.
#[derive(Clone, Copy)]
pub struct SnowballStemmer {
    algorithm: Algorithm,
}

impl SnowballStemmer {
    pub fn new(language: Language) -> SnowballStemmer {
        let algorithm = match language {
            Language::Arabic => Algorithm::Arabic,
            Language::Danish => Algorithm::Danish,
            Language::Dutch => Algorithm::Dutch,
            Language::English => Algorithm::English,
            Language::Finnish => Algorithm::Finnish,
            Language::French => Algorithm::French,
            Language::German => Algorithm::German,
            Language::Greek => Algorithm::Greek,
            Language::Hungarian => Algorithm::Hungarian,
            Language::Italian => Algorithm::Italian,
            Language::Norwegian => Algorithm::Norwegian,
            Language::Portuguese => Algorithm::Portuguese,
            Language::Romanian => Algorithm::Romanian,
            Language::Russian => Algorithm::Russian,
            Language::Spanish => Algorithm::Spanish,
            Language::Swedish => Algorithm::Swedish,
            Language::Tamil => Algorithm::Tamil,
            Language::Turkish => Algorithm::Turkish,
        };
        SnowballStemmer { algorithm }
    }
}

impl TokenFilter for SnowballStemmer {
    type Tokenizer<T: Tokenizer> = SnowballFilter<T>;

    fn transform<T: Tokenizer>(self, tokenizer: T) -> SnowballFilter<T> {
        SnowballFilter {
            algorithm: self.algorithm,
            inner: tokenizer,
        }
    }
}

#[derive(Clone)]
pub struct SnowballFilter<T> {
    algorithm: Algorithm,
    inner: T,
}

impl<T: Tokenizer> Tokenizer for SnowballFilter<T> {
    type TokenStream<'a> = SnowballStream<T::TokenStream<'a>>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        SnowballStream {
            stemmer: Stemmer::create(self.algorithm),
            tail: self.inner.token_stream(text),
        }
    }
}

pub struct SnowballStream<T> {
    stemmer: Stemmer,
    tail: T,
}

impl<T: TokenStream> TokenStream for SnowballStream<T> {
    fn advance(&mut self) -> bool {
        if !self.tail.advance() {
            return false;
        }
        let token = self.tail.token_mut();
        let stem = self.stemmer.stem(&token.text);
        if stem != token.text {
            token.text = stem.into_owned();
        }
        true
    }

    fn token(&self) -> &Token {
        self.tail.token()
    }

    fn token_mut(&mut self) -> &mut Token {
        self.tail.token_mut()
    }
}

#[cfg(test)]
mod tests {
    use crate::{Analyzer, language_analyzer};

    fn stems(a: Analyzer, text: &str) -> Vec<String> {
        let mut analyzer = language_analyzer(a);
        let mut stream = analyzer.token_stream(text);
        let mut out = Vec::new();
        while stream.advance() {
            out.push(stream.token().text.clone());
        }
        out
    }

    /// Words whose stems differ between `rust-stemmers` and the library of Tantivy 0.27.
    /// Existing indexes hold the stems asserted here.
    #[test]
    fn stems_match_existing_indexes() {
        for (a, word, stem) in [
            (Analyzer::Dutch, "aalmoezen", "aalmoez"),
            (Analyzer::Dutch, "aalsmeer", "aalsmer"),
            (Analyzer::English, "apologists", "apologist"),
            (Analyzer::English, "adding", "ad"),
            (Analyzer::Finnish, "ajatollahin", "ajatollahin"),
            (Analyzer::French, "altaïque", "altaïqu"),
            (Analyzer::German, "abgebildet", "abgebildet"),
            (Analyzer::Italian, "abbandono", "abband"),
            (Analyzer::Norwegian, "asters", "ast"),
            (Analyzer::Romanian, "abandonați", "abandonaț"),
            (Analyzer::Russian, "актёр", "актёр"),
            (Analyzer::Spanish, "alineacion", "alineacion"),
            (Analyzer::Swedish, "aftonbladet", "aftonbladet"),
        ] {
            assert_eq!(stems(a, word), [stem], "{a:?} {word}");
        }
    }

    #[test]
    fn a_word_that_is_its_own_stem_is_kept() {
        assert_eq!(stems(Analyzer::English, "cat Cats"), ["cat", "cat"]);
    }
}
