//! Full-text language analyzers, Lucene query parsing, match highlighting, and CJK
//! dictionary segmentation for Sparkles.
//!
//! With default features disabled, only the pure [`Analyzer`] and [`HighlightOpts`]
//! configuration types compile.

use serde::{Deserialize, Serialize};

#[cfg(feature = "text")]
pub mod cjk;
#[cfg(feature = "cjk-dict")]
pub mod dict;
#[cfg(feature = "text")]
pub mod filters;
#[cfg(feature = "text")]
pub mod highlight;
#[cfg(feature = "text")]
pub mod light;
#[cfg(feature = "text")]
pub mod lucene;
#[cfg(feature = "text")]
pub mod porter;
#[cfg(feature = "text")]
pub mod sloppy;
#[cfg(feature = "text")]
pub mod standard;
#[cfg(feature = "text")]
#[rustfmt::skip]
mod standard_tables;

/// Errors returned while compiling, installing, or loading CJK text dictionaries.
#[derive(Debug, thiserror::Error)]
pub enum DictError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Token length cap shared by the standard and Snowball analyzers.
pub const MAX_TOKEN: usize = 40;

/// A language analyzer: Tantivy's Snowball stemmer for the language, after the stop
/// words of the language are removed (where Tantivy has a list for it), `porter`, the
/// English stop words and Porter's stemmer as in Lucene's English analyzer, or `cjk`,
/// the bigrams of Chinese, Japanese and Korean text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Analyzer {
    Arabic,
    Danish,
    Dutch,
    English,
    Finnish,
    French,
    German,
    Greek,
    Hungarian,
    Italian,
    Norwegian,
    Portuguese,
    Romanian,
    Russian,
    Spanish,
    Swedish,
    Tamil,
    Turkish,
    /// overlapping bigrams of Han, Hiragana, Katakana and Hangul, as Lucene's
    /// `CJKAnalyzer` makes them (no stemmer, no dictionary)
    Cjk,
    /// English with the Porter stemmer of Lucene's `EnglishAnalyzer` (and so of
    /// jena-text), where `english` uses the Snowball English stemmer; no tag has it by
    /// default
    Porter,
    /// Lucene's `EnglishAnalyzer` as a whole: Lucene's word boundaries, the possessive
    /// `'s` removed, the English stop words and Porter's stemmer
    #[serde(rename = "english-lucene")]
    EnglishLucene,
    /// Lucene's `FrenchAnalyzer`: elided articles removed, the French stop words and
    /// Savoy's light French stemmer
    #[serde(rename = "french-light")]
    FrenchLight,
    /// Lucene's `SpanishAnalyzer`: the Spanish stop words and Savoy's light stemmer
    #[serde(rename = "spanish-light")]
    SpanishLight,
    /// Lucene's `ItalianAnalyzer`: elided articles removed, the Italian stop words and
    /// Savoy's light stemmer
    #[serde(rename = "italian-light")]
    ItalianLight,
    /// Lucene's `PortugueseAnalyzer`: the Portuguese stop words and Savoy's light
    /// stemmer
    #[serde(rename = "portuguese-light")]
    PortugueseLight,
    /// Lucene's `GermanAnalyzer`: the German stop words, German normalization and
    /// Savoy's light German stemmer
    #[serde(rename = "german-light")]
    GermanLight,
    /// Lucene's `DutchAnalyzer`: the Dutch stop words, its stem dictionary and the
    /// Snowball Dutch stemmer
    #[serde(rename = "dutch-lucene")]
    DutchLucene,
    /// Lucene's `RussianAnalyzer`: the Russian stop words and the Snowball Russian
    /// stemmer, which reads `ё` as `е`
    #[serde(rename = "russian-lucene")]
    RussianLucene,
    /// Lucene's `SwedishAnalyzer`: Lucene's Swedish stop words and the Snowball Swedish
    /// stemmer
    #[serde(rename = "swedish-lucene")]
    SwedishLucene,
    /// Lucene's `CJKAnalyzer`: the bigrams of `cjk` without its stop words
    #[serde(rename = "cjk-lucene")]
    CjkLucene,
    /// Japanese words found in an installed MeCab IPADIC dictionary, after Lucene's
    /// Kuromoji (feature `text-cjk-dict`)
    #[serde(rename = "ja-dict")]
    JaDict,
    /// Chinese words found in an installed word list with frequencies, after Lucene's
    /// SmartChineseAnalyzer (feature `text-cjk-dict`)
    #[serde(rename = "zh-dict")]
    ZhDict,
    /// Korean words found in an installed mecab-ko-dic dictionary, after Lucene's Nori
    /// (feature `text-cjk-dict`)
    #[serde(rename = "ko-dict")]
    KoDict,
}

impl Analyzer {
    /// The languages whose default analyzer is `cjk`. `"all"` leaves them out, since it
    /// names the stemmed languages; an index lists them.
    pub const CJK: [&'static str; 3] = ["ja", "ko", "zh"];

    /// Every analyzer with the language tag it is used for by default.
    pub const ALL: [(&'static str, Analyzer); 18] = [
        ("ar", Analyzer::Arabic),
        ("da", Analyzer::Danish),
        ("de", Analyzer::German),
        ("el", Analyzer::Greek),
        ("en", Analyzer::English),
        ("es", Analyzer::Spanish),
        ("fi", Analyzer::Finnish),
        ("fr", Analyzer::French),
        ("hu", Analyzer::Hungarian),
        ("it", Analyzer::Italian),
        ("nl", Analyzer::Dutch),
        ("no", Analyzer::Norwegian),
        ("pt", Analyzer::Portuguese),
        ("ro", Analyzer::Romanian),
        ("ru", Analyzer::Russian),
        ("sv", Analyzer::Swedish),
        ("ta", Analyzer::Tamil),
        ("tr", Analyzer::Turkish),
    ];

    /// The analyzer of a primary language tag, if there is one (`nb` and `nn` are
    /// Norwegian too).
    pub fn for_tag(tag: &str) -> Option<Analyzer> {
        let tag = match tag {
            "nb" | "nn" => "no",
            t => t,
        };
        if Self::CJK.contains(&tag) {
            return Some(Analyzer::Cjk);
        }
        Self::ALL.iter().find(|(t, _)| *t == tag).map(|(_, a)| *a)
    }

    /// The analyzers that no tag has by default: `cjk`, which the CJK tags have, and
    /// the analyzers that follow Lucene's.
    pub const NAMED: [Analyzer; 15] = [
        Analyzer::Cjk,
        Analyzer::Porter,
        Analyzer::EnglishLucene,
        Analyzer::FrenchLight,
        Analyzer::SpanishLight,
        Analyzer::ItalianLight,
        Analyzer::PortugueseLight,
        Analyzer::GermanLight,
        Analyzer::DutchLucene,
        Analyzer::RussianLucene,
        Analyzer::SwedishLucene,
        Analyzer::CjkLucene,
        Analyzer::JaDict,
        Analyzer::ZhDict,
        Analyzer::KoDict,
    ];

    /// Whether the analyzer reads an installed dictionary.
    pub fn needs_dictionary(self) -> bool {
        matches!(self, Analyzer::JaDict | Analyzer::ZhDict | Analyzer::KoDict)
    }

    /// The analyzer that follows Lucene's analyzer of a primary language tag, as
    /// jena-text picks it with `text:multilingualSupport`, where this build has one.
    pub fn lucene_for_tag(tag: &str) -> Option<Analyzer> {
        Some(match tag {
            "en" => Analyzer::EnglishLucene,
            "fr" => Analyzer::FrenchLight,
            "es" => Analyzer::SpanishLight,
            "it" => Analyzer::ItalianLight,
            "pt" => Analyzer::PortugueseLight,
            "de" => Analyzer::GermanLight,
            "nl" => Analyzer::DutchLucene,
            "ru" => Analyzer::RussianLucene,
            "sv" => Analyzer::SwedishLucene,
            "ja" | "ko" | "zh" => Analyzer::CjkLucene,
            _ => return None,
        })
    }

    /// Every analyzer, the stemmed languages first.
    pub fn every() -> impl Iterator<Item = Analyzer> {
        Self::ALL.iter().map(|(_, a)| *a).chain(Self::NAMED)
    }

    /// The analyzer of a name (`english`, `cjk`, `french-light`, …), in any case.
    pub fn named(name: &str) -> Option<Analyzer> {
        let name = name.to_ascii_lowercase();
        Self::every().find(|a| a.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Analyzer::Arabic => "arabic",
            Analyzer::Danish => "danish",
            Analyzer::Dutch => "dutch",
            Analyzer::English => "english",
            Analyzer::Finnish => "finnish",
            Analyzer::French => "french",
            Analyzer::German => "german",
            Analyzer::Greek => "greek",
            Analyzer::Hungarian => "hungarian",
            Analyzer::Italian => "italian",
            Analyzer::Norwegian => "norwegian",
            Analyzer::Portuguese => "portuguese",
            Analyzer::Romanian => "romanian",
            Analyzer::Russian => "russian",
            Analyzer::Spanish => "spanish",
            Analyzer::Swedish => "swedish",
            Analyzer::Tamil => "tamil",
            Analyzer::Turkish => "turkish",
            Analyzer::Cjk => "cjk",
            Analyzer::Porter => "porter",
            Analyzer::EnglishLucene => "english-lucene",
            Analyzer::FrenchLight => "french-light",
            Analyzer::SpanishLight => "spanish-light",
            Analyzer::ItalianLight => "italian-light",
            Analyzer::PortugueseLight => "portuguese-light",
            Analyzer::GermanLight => "german-light",
            Analyzer::DutchLucene => "dutch-lucene",
            Analyzer::RussianLucene => "russian-lucene",
            Analyzer::SwedishLucene => "swedish-lucene",
            Analyzer::CjkLucene => "cjk-lucene",
            Analyzer::JaDict => "ja-dict",
            Analyzer::ZhDict => "zh-dict",
            Analyzer::KoDict => "ko-dict",
        }
    }
}

/// Jena's `highlight:` options of `text:query`: the literal output becomes the best
/// fragments of the literal with the matched words marked.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HighlightOpts {
    /// fragments kept at most (`m:`, 3)
    pub max_frags: usize,
    /// the length of a fragment in characters (`z:`, 128)
    pub frag_size: usize,
    /// the marks around a match (`s:` and `e:`, ↦ and ↤)
    pub start: String,
    pub end: String,
    /// between fragments (`f:`, ∣)
    pub frag_sep: String,
    /// marks consecutive matches as one (`jh:`, yes)
    pub join_hi: bool,
    /// merges adjacent fragments (`jf:`, yes)
    pub join_frags: bool,
}

impl Default for HighlightOpts {
    fn default() -> Self {
        HighlightOpts {
            max_frags: 3,
            frag_size: 128,
            start: "\u{21a6}".into(),
            end: "\u{21a4}".into(),
            frag_sep: "\u{2223}".into(),
            join_hi: true,
            join_frags: true,
        }
    }
}

impl HighlightOpts {
    /// Parse the options after `highlight:`, separated by `|`, such as
    /// `s:<em> | e:</em> | z:150`.
    pub fn parse(s: &str) -> std::result::Result<HighlightOpts, String> {
        let mut o = HighlightOpts::default();
        for opt in s.split('|').map(str::trim).filter(|o| !o.is_empty()) {
            let (key, val) = opt
                .split_once(':')
                .ok_or_else(|| format!("highlight option {opt:?} is not key:value"))?;
            let num = |v: &str| {
                v.trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("highlight option {key}: needs a positive number"))
            };
            let flag = |v: &str| match v.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" | "true" => Ok(true),
                "n" | "no" | "false" => Ok(false),
                _ => Err(format!("highlight option {key}: is y or n")),
            };
            match key.trim() {
                "m" => o.max_frags = num(val)?,
                "z" => o.frag_size = num(val)?,
                "s" => o.start = val.to_string(),
                "e" => o.end = val.to_string(),
                "f" => o.frag_sep = val.to_string(),
                "jh" => o.join_hi = flag(val)?,
                "jf" => o.join_frags = flag(val)?,
                k => return Err(format!("unknown highlight option {k:?}")),
            }
        }
        Ok(o)
    }
}

#[cfg(feature = "text")]
pub fn language_analyzer(a: Analyzer) -> tantivy::tokenizer::TextAnalyzer {
    use tantivy::tokenizer::{
        Language as L, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer, StopWordFilter,
        TextAnalyzer,
    };
    let lang = match a {
        Analyzer::Cjk => {
            return TextAnalyzer::builder(cjk::CjkTokenizer)
                .filter(RemoveLongFilter::limit(MAX_TOKEN))
                .filter(LowerCaser)
                .build();
        }
        Analyzer::Porter => {
            return TextAnalyzer::builder(SimpleTokenizer::default())
                .filter(RemoveLongFilter::limit(MAX_TOKEN))
                .filter(LowerCaser)
                .filter(StopWordFilter::new(L::English).expect("English stop words"))
                .filter(porter::PorterStemmer)
                .build();
        }
        Analyzer::CjkLucene => {
            return TextAnalyzer::builder(cjk::CjkLuceneTokenizer)
                .filter(filters::MapFilter(filters::lowercase))
                .filter(StopWordFilter::remove(
                    filters::CJK_STOP_WORDS.map(String::from),
                ))
                .build();
        }
        Analyzer::EnglishLucene
        | Analyzer::FrenchLight
        | Analyzer::SpanishLight
        | Analyzer::ItalianLight
        | Analyzer::PortugueseLight
        | Analyzer::GermanLight
        | Analyzer::DutchLucene
        | Analyzer::RussianLucene
        | Analyzer::SwedishLucene => return lucene_analyzer(a),
        Analyzer::JaDict | Analyzer::ZhDict | Analyzer::KoDict => {
            unreachable!("a dictionary analyzer is built by dictionary_analyzer")
        }
        Analyzer::Arabic => L::Arabic,
        Analyzer::Danish => L::Danish,
        Analyzer::Dutch => L::Dutch,
        Analyzer::English => L::English,
        Analyzer::Finnish => L::Finnish,
        Analyzer::French => L::French,
        Analyzer::German => L::German,
        Analyzer::Greek => L::Greek,
        Analyzer::Hungarian => L::Hungarian,
        Analyzer::Italian => L::Italian,
        Analyzer::Norwegian => L::Norwegian,
        Analyzer::Portuguese => L::Portuguese,
        Analyzer::Romanian => L::Romanian,
        Analyzer::Russian => L::Russian,
        Analyzer::Spanish => L::Spanish,
        Analyzer::Swedish => L::Swedish,
        Analyzer::Tamil => L::Tamil,
        Analyzer::Turkish => L::Turkish,
    };
    let b = TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(MAX_TOKEN))
        .filter(LowerCaser)
        .dynamic();
    let b = match StopWordFilter::new(lang) {
        Some(stop) => b.filter_dynamic(stop),
        None => b,
    };
    b.filter_dynamic(Stemmer::new(lang)).build()
}

#[cfg(feature = "text")]
fn lucene_analyzer(a: Analyzer) -> tantivy::tokenizer::TextAnalyzer {
    use filters::{self as f, MapFilter};
    use tantivy::tokenizer::{Language as L, StopWordFilter, TextAnalyzer};
    type Map = fn(&str) -> Option<String>;
    let (before, stop, stem): (Option<Map>, Option<L>, Map) = match a {
        Analyzer::EnglishLucene => (Some(f::possessive), Some(L::English), f::porter),
        Analyzer::FrenchLight => (Some(f::french_elision), Some(L::French), f::french_light),
        Analyzer::SpanishLight => (None, Some(L::Spanish), f::spanish_light),
        Analyzer::ItalianLight => (Some(f::italian_elision), Some(L::Italian), f::italian_light),
        Analyzer::PortugueseLight => (None, Some(L::Portuguese), f::portuguese_light),
        Analyzer::GermanLight => (None, Some(L::German), f::german_light),
        Analyzer::DutchLucene => (None, Some(L::Dutch), f::dutch),
        Analyzer::RussianLucene => (None, Some(L::Russian), f::russian),
        // Lucene's Swedish list differs from Tantivy's in one word
        Analyzer::SwedishLucene => (None, None, f::swedish),
        _ => unreachable!("not a Lucene analyzer: {a:?}"),
    };
    let stop = match stop {
        Some(l) => StopWordFilter::new(l).expect("stop words"),
        None => StopWordFilter::remove(f::SWEDISH_STOP_WORDS.map(String::from)),
    };
    let b = TextAnalyzer::builder(standard::StandardTokenizer).dynamic();
    let b = match before {
        Some(g) => b.filter_dynamic(MapFilter(g)),
        None => b,
    };
    b.filter_dynamic(MapFilter(f::lowercase))
        .filter_dynamic(stop)
        .filter_dynamic(MapFilter(stem))
        .build()
}

/// A text field's analysis without its tokenizer: a prefix, wildcard, fuzzy or
/// regular expression term is normalized as the indexed tokens are, but not split or
/// stemmed.
#[cfg(feature = "text")]
pub fn normalizer(analyzer: Option<Analyzer>) -> tantivy::tokenizer::TextAnalyzer {
    use filters::{self as f, MapFilter};
    use tantivy::tokenizer::{AsciiFoldingFilter, LowerCaser, RawTokenizer, TextAnalyzer};
    fn width(s: &str) -> Option<String> {
        Some(cjk::fold_word(s))
    }
    fn width_legacy(s: &str) -> Option<String> {
        Some(cjk::fold_legacy(s))
    }
    let raw = || TextAnalyzer::builder(RawTokenizer::default()).dynamic();
    let java = || raw().filter_dynamic(MapFilter(f::lowercase));
    match analyzer {
        None => raw()
            .filter_dynamic(LowerCaser)
            .filter_dynamic(AsciiFoldingFilter)
            .build(),
        Some(Analyzer::Cjk) => raw()
            .filter_dynamic(MapFilter(width_legacy))
            .filter_dynamic(LowerCaser)
            .build(),
        // Nori folds no widths
        Some(Analyzer::KoDict) => java().build(),
        Some(Analyzer::CjkLucene | Analyzer::JaDict | Analyzer::ZhDict) => raw()
            .filter_dynamic(MapFilter(width))
            .filter_dynamic(MapFilter(f::lowercase))
            .build(),
        // Lucene's French and Italian analyzers normalize elisions too
        Some(Analyzer::FrenchLight) => java().filter_dynamic(MapFilter(f::french_elision)).build(),
        Some(Analyzer::ItalianLight) => {
            java().filter_dynamic(MapFilter(f::italian_elision)).build()
        }
        Some(
            Analyzer::EnglishLucene
            | Analyzer::SpanishLight
            | Analyzer::PortugueseLight
            | Analyzer::GermanLight
            | Analyzer::DutchLucene
            | Analyzer::RussianLucene
            | Analyzer::SwedishLucene,
        ) => java().build(),
        Some(_) => raw().filter_dynamic(LowerCaser).build(),
    }
}
