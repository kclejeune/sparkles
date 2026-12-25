use super::*;

/// Writes a small MeCab dictionary in IPADIC's layout to `dir`.
pub(crate) fn write_ipadic(dir: &Path) {
    // ids: 0 BOS/EOS, 1 noun, 2 particle, 3 verb, 4 suffix
    std::fs::write(
        dir.join("lex.csv"),
        "東京,1,1,3000,名詞,固有名詞,地域,一般,*,*,東京,トウキョウ,トーキョー\n\
         京都,1,1,2500,名詞,固有名詞,地域,一般,*,*,京都,キョウト,キョート\n\
         東,1,1,6000,名詞,一般,*,*,*,*,東,ヒガシ,ヒガシ\n\
         都,4,4,2000,名詞,接尾,地域,*,*,*,都,ト,ト\n\
         都庁,1,1,3000,名詞,一般,*,*,*,*,都庁,トチョウ,トチョー\n\
         東京都庁,1,1,1000,名詞,固有名詞,組織,*,*,*,東京都庁,トウキョウトチョウ,トーキョートチョー\n\
         に,2,2,500,助詞,格助詞,一般,*,*,*,に,ニ,ニ\n\
         と,2,2,500,助詞,並立助詞,*,*,*,*,と,ト,ト\n\
         住ん,3,3,4000,動詞,自立,*,*,五段・マ行,連用タ接続,住む,スン,スン\n\
         で,2,2,500,助詞,接続助詞,*,*,*,*,で,デ,デ\n\
         いる,3,3,1500,動詞,非自立,*,*,一段,基本形,いる,イル,イル\n",
    )
    .unwrap();
    let mut m = String::from("5 5\n");
    for r in 0..5 {
        for l in 0..5 {
            // a particle after a noun and a verb after a particle are cheap
            let c = match (r, l) {
                (1, 2) | (4, 2) | (2, 3) | (3, 2) | (1, 4) => -500,
                _ => 100,
            };
            m.push_str(&format!("{r} {l} {c}\n"));
        }
    }
    std::fs::write(dir.join("matrix.def"), m).unwrap();
    std::fs::write(
        dir.join("char.def"),
        "DEFAULT 0 1 0\nSPACE 0 1 0\nKANJI 0 0 2\nHIRAGANA 0 1 2\nKATAKANA 1 1 2\n\
         0x0020 SPACE\n0x3041..0x309F HIRAGANA\n0x30A1..0x30FF KATAKANA\n\
         0x30FC KATAKANA\n0x4E00..0x9FFF KANJI\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("unk.def"),
        "DEFAULT,1,1,9000,名詞,一般,*,*,*,*,*\nSPACE,2,2,9000,記号,空白,*,*,*,*,*\n\
         KANJI,1,1,9000,名詞,一般,*,*,*,*,*\nHIRAGANA,1,1,9000,名詞,一般,*,*,*,*,*\n\
         KATAKANA,1,1,4000,名詞,一般,*,*,*,*,*\n",
    )
    .unwrap();
}

/// Writes a small MeCab dictionary in mecab-ko-dic's layout to `dir`.
pub(crate) fn write_kodic(dir: &Path) {
    std::fs::write(
        dir.join("lex.csv"),
        "서울,1,1,1000,NNP,지명,T,서울,*,*,*,*\n\
         은,2,2,500,JX,*,T,은,*,*,*,*\n\
         썸남,1,1,1500,NNG,*,T,썸남,Compound,*,*,썸/NNG/*+남/NNG/*\n\
         이,2,2,500,JKS,*,F,이,*,*,*,*\n\
         입니다,2,2,800,VCP+EF,*,F,입니다,Inflect,VCP,EF,이/VCP/*+ㅂ니다/EF/*\n",
    )
    .unwrap();
    std::fs::write(dir.join("matrix.def"), "3 3\n0 1 0\n1 2 -200\n2 0 0\n").unwrap();
    std::fs::write(
        dir.join("char.def"),
        "DEFAULT 0 1 0\nHANGUL 0 1 2\n0xAC00..0xD7A3 HANGUL\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("unk.def"),
        "DEFAULT,1,1,9000,SY,*,*,*,*,*,*,*\nHANGUL,1,1,9000,UNKNOWN,*,*,*,*,*,*,*\n",
    )
    .unwrap();
}

pub(crate) fn write_frequency(file: &Path) {
    std::fs::write(
        file,
        "研究 2000 vn\n研究生 300 n\n生命 1500 n\n起源 800 n\n命 20 n\n",
    )
    .unwrap();
}

fn texts(d: &Dictionary, s: &str) -> Vec<String> {
    tokens(d, s).into_iter().map(|t| t.text).collect()
}

#[test]
fn japanese_words_parts_of_speech_and_base_forms() {
    let tmp = tempfile::tempdir().unwrap();
    write_ipadic(tmp.path());
    let d = Dictionary::from_bytes(&compile(tmp.path(), Layout::Ipadic).unwrap()).unwrap();
    // particles go and leave a gap, the inflected verb becomes its base form, and
    // いる is one of Kuromoji's stop words
    assert_eq!(texts(&d, "東京都に住んでいる"), ["東京", "都", "住む"]);
    let positions: Vec<usize> = tokens(&d, "東京都に住んでいる")
        .iter()
        .map(|t| t.position)
        .collect();
    assert_eq!(positions, [0, 1, 3]);
    // the search mode penalty splits the four-character compound
    assert_eq!(texts(&d, "東京都庁"), ["東京", "都庁"]);
    // an unknown Katakana run is one word, without its final ー
    assert_eq!(texts(&d, "コンピューター"), ["コンピュータ"]);
    // half-width Katakana is folded first, and offsets point into the original
    let t = tokens(&d, "ｺﾝﾋﾟｭｰﾀｰと東京");
    assert_eq!(t[0].text, "コンピュータ");
    assert_eq!((t[0].offset_from, t[0].offset_to), (0, "ｺﾝﾋﾟｭｰﾀｰ".len()));
    assert_eq!(t[1].text, "東京");
    assert_eq!(
        (t[1].offset_from, t[1].offset_to),
        ("ｺﾝﾋﾟｭｰﾀｰと".len(), "ｺﾝﾋﾟｭｰﾀｰと東京".len())
    );
    // other words pass through
    assert_eq!(texts(&d, "Tokyo 2024 東京"), ["Tokyo", "2024", "東京"]);
}

#[test]
fn categories_need_unknown_words() {
    let tmp = tempfile::tempdir().unwrap();
    write_ipadic(tmp.path());
    // DEFAULT has no unknown words, so a Latin word could end no path
    std::fs::write(
        tmp.path().join("unk.def"),
        "SPACE,2,2,9000,記号,空白,*,*,*,*,*\nKANJI,1,1,9000,名詞,一般,*,*,*,*,*\n\
         HIRAGANA,1,1,9000,名詞,一般,*,*,*,*,*\nKATAKANA,1,1,4000,名詞,一般,*,*,*,*,*\n",
    )
    .unwrap();
    let e = compile(tmp.path(), Layout::Ipadic).unwrap_err().to_string();
    assert!(
        e.contains("unk.def has no entry for the category DEFAULT"),
        "{e}"
    );
}

/// Two readings of `a`: a noun that is cheap but costly to end the text with, and a
/// particle (dropped from the tokens) that costs 1 and ends the text for free.
/// Switching between them costs 10,000.
fn write_homographs(dir: &Path) {
    std::fs::write(
        dir.join("lex.csv"),
        "a,1,1,0,NNG,*,F,a,*,*,*,*\na,2,2,1,JKS,*,F,a,*,*,*,*\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("matrix.def"),
        "3 3\n0 0 0\n0 1 0\n0 2 0\n1 0 30000\n1 1 0\n1 2 10000\n\
         2 0 0\n2 1 10000\n2 2 0\n",
    )
    .unwrap();
    std::fs::write(dir.join("char.def"), "DEFAULT 0 1 0\n").unwrap();
    std::fs::write(dir.join("unk.def"), "DEFAULT,1,1,9000,SY,*,*,*,*,*,*,*\n").unwrap();
}

#[test]
fn a_long_ambiguous_text_commits_to_the_cheapest_path_so_far() {
    let tmp = tempfile::tempdir().unwrap();
    write_homographs(tmp.path());
    let d = Dictionary::from_bytes(&compile(tmp.path(), Layout::KoDic).unwrap()).unwrap();
    // within 1,024 UTF-16 units the best path of the whole text wins: particles
    assert!(texts(&d, &"a".repeat(1000)).is_empty());
    // past them, the tokenizer commits to the cheapest path so far, the nouns, as
    // Nori does
    let t = texts(&d, &"a".repeat(1025));
    assert_eq!(t.len(), 1024);
}

#[test]
fn korean_compounds_and_particles() {
    let tmp = tempfile::tempdir().unwrap();
    write_kodic(tmp.path());
    let d = Dictionary::from_bytes(&compile(tmp.path(), Layout::KoDic).unwrap()).unwrap();
    assert_eq!(texts(&d, "서울은"), ["서울"]);
    assert_eq!(texts(&d, "썸남이"), ["썸", "남"]);
    // an inflected word becomes its morphemes, each over the whole word, and the
    // ending goes
    let t = tokens(&d, "서울입니다");
    assert_eq!(
        t.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        ["서울", "이"]
    );
    assert_eq!((t[1].offset_from, t[1].offset_to), (6, 15));
    // the words of a sentence are segmented together across its spaces, with the
    // offsets of the source
    let t = tokens(&d, "서울은  썸남이");
    assert_eq!(
        t.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        ["서울", "썸", "남"]
    );
    assert_eq!((t[1].offset_from, t[2].offset_to), (11, 17));
}

#[test]
fn chinese_words_by_frequency() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("dict.txt");
    write_frequency(&f);
    let d = Dictionary::from_bytes(&compile(&f, Layout::Frequency).unwrap()).unwrap();
    assert_eq!(texts(&d, "研究生命起源"), ["研究", "生命", "起源"]);
    // characters the list lacks stand alone
    assert_eq!(texts(&d, "研究猫"), ["研究", "猫"]);
    assert_eq!(d.words(), 5);
}

#[test]
fn kuromoji_normal_search_and_extended_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let non_stop_dir = tmp.path().join("non_stop");
    std::fs::create_dir(&non_stop_dir).unwrap();
    write_ipadic(&non_stop_dir);
    let bytes = compile(&non_stop_dir, Layout::Ipadic).unwrap();
    let search = Dictionary::from_bytes(&bytes).unwrap();
    let normal = search.with_mode(JapaneseMode::Normal);
    let extended = search.with_mode(JapaneseMode::Extended);

    // Search mode splits the 4-kanji compound; normal mode keeps it whole.
    assert_eq!(texts(&search, "東京都庁"), ["東京", "都庁"]);
    assert_eq!(texts(&normal, "東京都庁"), ["東京都庁"]);
    assert_eq!(texts(&extended, "東京都庁"), ["東京", "都庁"]);

    // Search and normal modes keep unknown runs grouped; extended mode splits unknown
    // runs into unigrams assigned Lucene's dedicated `CharacterDefinition.NGRAM` POS
    // (`記号-一般`, independent of `unk.def`'s DEFAULT row), which `JapaneseAnalyzer`'s
    // default POS stop filter drops while preserving position gaps (1 per unigram /
    // intact surrogate pair).
    assert_eq!(texts(&search, "コンピューター"), ["コンピュータ"]);
    assert_eq!(texts(&normal, "コンピューター"), ["コンピュータ"]);
    assert!(texts(&extended, "ZZZ").is_empty());
    assert!(texts(&extended, "コンピューター").is_empty());
    let toks = tokens(&extended, "東京ZZZ東京");
    assert_eq!(
        toks.iter()
            .map(|t| (t.position, t.text.as_str()))
            .collect::<Vec<_>>(),
        [(0, "東京"), (4, "東京")]
    );
    // Two astral unknown characters count as 2 unigrams (positions 1 and 2), not 4
    // UTF-16 code units, matching Lucene 9.11.1 `JapaneseAnalyzer(Mode.EXTENDED)`.
    let astral_toks = tokens(&extended, "東京𠀀𠀁東京");
    assert_eq!(
        astral_toks
            .iter()
            .map(|t| (t.position, t.text.as_str()))
            .collect::<Vec<_>>(),
        [(0, "東京"), (3, "東京")]
    );
}

#[test]
fn kuromoji_and_nori_user_dictionaries() {
    let tmp = tempfile::tempdir().unwrap();
    // Kuromoji user dictionary: custom segmentation + POS + comment/blank handling.
    write_ipadic(tmp.path());
    let ja_base = Dictionary::from_bytes(&compile(tmp.path(), Layout::Ipadic).unwrap()).unwrap();
    let ja_user = UserDictionary::parse_japanese(
        "# custom Japanese words\n\n\
         東京都庁,東京 都 庁,トウキョウ ト チョウ,カスタム名詞\n\
         捨て語,捨て語,ステゴ,助詞\n",
    )
    .unwrap()
    .unwrap();
    assert_eq!(ja_user.layout(), Layout::Ipadic);
    assert_eq!(ja_user.words(), 2);
    let ja = ja_base.with_user_dict(Some(Arc::new(ja_user))).unwrap();
    assert_eq!(ja.sha256, ja_base.sha256);
    assert_ne!(ja.fingerprint(), ja_base.fingerprint());
    assert_eq!(texts(&ja, "東京都庁"), ["東京", "都", "庁"]);
    // A user entry with a stop-tag POS is filtered and leaves a position gap.
    let t = tokens(&ja, "東京捨て語京都");
    assert_eq!(
        t.iter()
            .map(|tok| (tok.position, tok.text.as_str()))
            .collect::<Vec<_>>(),
        [(0, "東京"), (2, "京都")]
    );
    // Mismatched segmentation/reading counts are refused.
    assert!(UserDictionary::parse_japanese("東京,東 京,トウキョウ,名詞\n").is_err());
    assert!(UserDictionary::parse_japanese("東京,京都,キョウト,名詞\n").is_err());

    // Nori user dictionary: custom noun + custom compound + comments.
    let ko_dir = tmp.path().join("ko");
    std::fs::create_dir(&ko_dir).unwrap();
    write_kodic(&ko_dir);
    let ko_base = Dictionary::from_bytes(&compile(&ko_dir, Layout::KoDic).unwrap()).unwrap();
    let ko_user = UserDictionary::parse_korean(
        "# custom Korean entries\n\
         세종시 세종 시 # compound\n\
         스파클즈\n",
    )
    .unwrap()
    .unwrap();
    assert_eq!(ko_user.layout(), Layout::KoDic);
    assert_eq!(ko_user.words(), 2);
    let ko = ko_base.with_user_dict(Some(Arc::new(ko_user))).unwrap();
    assert_eq!(ko.sha256, ko_base.sha256);
    assert_ne!(ko.fingerprint(), ko_base.fingerprint());
    assert_eq!(texts(&ko, "세종시 스파클즈"), ["세종", "시", "스파클즈"]);
    // Cross-layout user dict is refused.
    assert!(ja_base.with_user_dict(ko.user_dict().cloned()).is_err());
}

#[test]
fn ja_and_ko_cut_long_unknown_run_inside_surrogate_pair() {
    // 1 BMP DEFAULT char + 512 astral chars (U+20000) = 1 + 1024 = 1025 UTF-16 units.
    // At MAX_UNKNOWN = 1024, unit 1023 is the high surrogate and unit 1024 is the
    // low surrogate, so Lucene emits U+FFFD at the end of token 0 and U+FFFD as token 1.
    let mut s = String::from("\u{0530}");
    for _ in 0..512 {
        s.push('\u{20000}');
    }

    let tmp = tempfile::tempdir().unwrap();
    let ja_dir = tmp.path().join("ja");
    std::fs::create_dir(&ja_dir).unwrap();
    write_ipadic(&ja_dir);
    let ja = Dictionary::from_bytes(&compile(&ja_dir, Layout::Ipadic).unwrap()).unwrap();
    let ja_toks = tokens(&ja, &s);
    assert_eq!(ja_toks.len(), 2);
    assert_eq!(ja_toks[0].text.encode_utf16().count(), 1024);
    assert!(ja_toks[0].text.ends_with('\u{FFFD}'));
    assert_eq!(ja_toks[1].text, "\u{FFFD}");

    let ko_dir = tmp.path().join("ko");
    std::fs::create_dir(&ko_dir).unwrap();
    write_kodic(&ko_dir);
    let ko = Dictionary::from_bytes(&compile(&ko_dir, Layout::KoDic).unwrap()).unwrap();
    let ko_toks = tokens(&ko, &s);
    assert_eq!(ko_toks.len(), 2);
    assert_eq!(ko_toks[0].text.encode_utf16().count(), 1024);
    assert!(ko_toks[0].text.ends_with('\u{FFFD}'));
    assert_eq!(ko_toks[1].text, "\u{FFFD}");

    // Legacy v1 compatibility mode (used for immutable pre-upgrade snapshot pins)
    // reproduces the earlier cut before the crossing surrogate pair.
    let ja_legacy = ja.with_legacy_morph_v1();
    let ja_legacy_toks = tokens(&ja_legacy, &s);
    assert_eq!(ja_legacy_toks.len(), 2);
    assert_eq!(ja_legacy_toks[0].text.encode_utf16().count(), 1023);
    assert_eq!(ja_legacy_toks[1].text, "\u{20000}");

    let ko_legacy = ko.with_legacy_morph_v1();
    let ko_legacy_toks = tokens(&ko_legacy, &s);
    assert_eq!(ko_legacy_toks.len(), 2);
    assert_eq!(ko_legacy_toks[0].text.encode_utf16().count(), 1023);
    assert_eq!(ko_legacy_toks[1].text, "\u{20000}");

    // Legacy v1 Kuromoji search-mode penalty counted UTF-16 length while checking only
    // each scalar's high-surrogate category. When 0xD840 is classified as KANJI and low
    // surrogates stay DEFAULT, pre-upgrade v1 applies the 6,000 compound penalty to
    // `𠀀𠀀` (splitting it into `["𠀀", "𠀀"]`), whereas UTF-16 v2 applies no penalty
    // (keeping `["𠀀𠀀"]`).
    let astral_ja_dir = tmp.path().join("ja-astral-kanji");
    std::fs::create_dir(&astral_ja_dir).unwrap();
    std::fs::write(
        astral_ja_dir.join("char.def"),
        "DEFAULT 0 1 0\nKANJI 0 0 2\n0xD840 KANJI\n",
    )
    .unwrap();
    std::fs::write(
        astral_ja_dir.join("matrix.def"),
        "2 2\n0 0 0\n0 1 0\n1 0 0\n1 1 0\n",
    )
    .unwrap();
    std::fs::write(
        astral_ja_dir.join("lex.csv"),
        "\u{20000},1,1,1000,名詞,一般,*,*,*,*,*,*,*\n\
         \u{20000}\u{20000},1,1,0,名詞,一般,*,*,*,*,*,*,*\n",
    )
    .unwrap();
    std::fs::write(
        astral_ja_dir.join("unk.def"),
        "DEFAULT,1,1,9000,名詞,一般,*,*,*,*,*\n\
         KANJI,1,1,9000,名詞,一般,*,*,*,*,*\n",
    )
    .unwrap();
    let astral_ja =
        Dictionary::from_bytes(&compile(&astral_ja_dir, Layout::Ipadic).unwrap()).unwrap();
    assert_eq!(
        texts(&astral_ja, "\u{20000}\u{20000}"),
        ["\u{20000}\u{20000}"]
    );
    assert_eq!(
        texts(&astral_ja.with_legacy_morph_v1(), "\u{20000}\u{20000}"),
        ["\u{20000}", "\u{20000}"]
    );
}

#[test]
fn sidecar_user_dict_and_ja_mode_variants_load_from_dir() {
    let _turn = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = DirGuard(dir());
    let tmp = tempfile::tempdir().unwrap();
    let dicts = tmp.path().join("dicts");
    set_dir(&dicts);

    let src = tmp.path().join("ja");
    std::fs::create_dir(&src).unwrap();
    write_ipadic(&src);
    let bytes = compile(&src, Layout::Ipadic).unwrap();
    let base_sha = install("ja-dict", &bytes).unwrap();

    // `Layout::of` and `install` accept only canonical installable dictionary names,
    // while `Layout::matches_name` and `load` admit Kuromoji mode aliases.
    assert_eq!(Layout::of("ja-dict"), Some(Layout::Ipadic));
    assert_eq!(Layout::of("ja-dict-normal"), None);
    assert_eq!(Layout::of("ja-dict-extended"), None);
    assert!(install("ja-dict-normal", &bytes).is_err());
    assert!(install("ja-dict-extended", &bytes).is_err());
    assert!(Layout::Ipadic.matches_name("ja-dict-normal"));
    assert!(Layout::Ipadic.matches_name("ja-dict-extended"));

    let d_search = load("ja-dict").unwrap();
    let d_normal = load("ja-dict-normal").unwrap();
    let d_ext = load("ja-dict-extended").unwrap();
    assert_eq!(d_search.mode(), JapaneseMode::Search);
    assert_eq!(d_normal.mode(), JapaneseMode::Normal);
    assert_eq!(d_ext.mode(), JapaneseMode::Extended);
    assert!(Arc::ptr_eq(&d_search.data, &d_normal.data));
    assert!(Arc::ptr_eq(&d_search.data, &d_ext.data));
    // `Dictionary.sha256` and `install()` always match the raw `.sdict` file digest,
    // while `fingerprint()` folds the tokenizer revision, mode, and user dictionary.
    let raw_file_sha = hex(&sha2::Sha256::digest(&bytes));
    assert_eq!(base_sha, raw_file_sha);
    assert_eq!(d_search.sha256, raw_file_sha);
    assert_eq!(d_normal.sha256, raw_file_sha);
    assert_eq!(d_ext.sha256, raw_file_sha);
    assert_ne!(d_search.fingerprint(), raw_file_sha);
    assert_ne!(d_normal.fingerprint(), d_search.fingerprint());
    assert_ne!(d_ext.fingerprint(), d_search.fingerprint());
    assert_ne!(d_normal.fingerprint(), d_ext.fingerprint());
    assert!(d_search.matches_legacy_morph_v1(Some(&raw_file_sha)));
    assert!(!d_normal.matches_legacy_morph_v1(Some(&raw_file_sha)));
    assert_eq!(texts(&d_normal, "東京都庁"), ["東京都庁"]);
    assert_eq!(texts(&d_search, "東京都庁"), ["東京", "都庁"]);

    // Installing a sidecar `ja-dict.user.txt` updates loaded tokens and `fingerprint()`,
    // while keeping `sha256` equal to the raw `.sdict` digest.
    std::fs::write(
        user_dict_path_of("ja-dict"),
        "東京都庁,東京 都 庁,トウキョウ ト チョウ,カスタム名詞\n",
    )
    .unwrap();
    let d_with_user = load("ja-dict").unwrap();
    assert_eq!(d_with_user.sha256, raw_file_sha);
    assert_ne!(d_with_user.fingerprint(), d_search.fingerprint());
    assert_eq!(texts(&d_with_user, "東京都庁"), ["東京", "都", "庁"]);

    // Invalid UTF-8 sidecar bytes (e.g. EUC-JP `A4 A2 0A`) must fail cleanly on normal
    // `load`, while `load_base` still opens the underlying `.sdict` for raw-digest pins.
    let ko_src = tmp.path().join("ko");
    std::fs::create_dir(&ko_src).unwrap();
    write_kodic(&ko_src);
    let ko_bytes = compile(&ko_src, Layout::KoDic).unwrap();
    let ko_raw_sha = hex(&sha2::Sha256::digest(&ko_bytes));
    let ko_sha = install("ko-dict", &ko_bytes).unwrap();
    assert_eq!(ko_sha, ko_raw_sha);
    let ko_loaded = load("ko-dict").unwrap();
    assert_ne!(ko_loaded.fingerprint(), ko_raw_sha);
    assert!(ko_loaded.matches_legacy_morph_v1(Some(&ko_raw_sha)));
    std::fs::write(user_dict_path_of("ko-dict"), [0xA4, 0xA2, 0x0A]).unwrap();
    assert!(load("ko-dict").is_err());
    let ko_base = load_base("ko-dict").unwrap();
    assert_eq!(ko_base.sha256, ko_raw_sha);
    assert!(ko_base.user_dict().is_none());
    assert!(ko_base.matches_legacy_morph_v1(Some(&ko_raw_sha)));

    // Legacy `Layout::Frequency` keeps `fingerprint() == sha256 == raw_file_sha`.
    let freq_file = tmp.path().join("freq.txt");
    write_frequency(&freq_file);
    let freq_bytes = compile(&freq_file, Layout::Frequency).unwrap();
    let freq_raw_sha = hex(&sha2::Sha256::digest(&freq_bytes));
    let freq_d = Dictionary::from_bytes(&freq_bytes).unwrap();
    assert_eq!(freq_d.sha256, freq_raw_sha);
    assert_eq!(freq_d.fingerprint(), freq_raw_sha);
}

#[test]
fn smartcn_segmentation_text_source_and_install() {
    let tmp = tempfile::tempdir().unwrap();
    let sc_dir = tmp.path().join("smartcn");
    std::fs::create_dir(&sc_dir).unwrap();
    std::fs::write(
        sc_dir.join("coredict.txt"),
        "始##始 100000\n末##末 100000\n未##串 10000\n未##数 10000\n\
         研究 5000\n生命 4000\n研究生 200\n的 20000\n起源 3000\n\
         研 50\n究 50\n生 50\n命 50\n起 50\n源 50\n",
    )
    .unwrap();
    std::fs::write(
        sc_dir.join("bigramdict.txt"),
        "始##始@研究 1000\n研究@生命 800\n生命@的 600\n的@起源 500\n起源@末##末 500\n",
    )
    .unwrap();
    let bytes = compile(&sc_dir, Layout::SmartCn).unwrap();
    let d = Dictionary::from_bytes(&bytes).unwrap();
    assert_eq!(d.layout(), Layout::SmartCn);
    assert_eq!(d.words(), 15);
    assert_eq!(texts(&d, "研究生命的起源"), ["研究", "生命", "的", "起源"]);
    // Full-width folding, Basic Latin lowercasing, Porter stemming, and punctuation stop gaps.
    let t = tokens(&d, "Ｈｅｌｌｏ，Running　１２３！");
    assert_eq!(
        t.iter()
            .map(|tok| (tok.position, tok.text.as_str()))
            .collect::<Vec<_>>(),
        [(0, "hello"), (2, "run"), (3, "123")]
    );
    // Layout::SmartCn installs and loads cleanly under `zh-dict`.
    let _turn = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = DirGuard(dir());
    set_dir(tmp.path().join("dicts"));
    let sha = install("zh-dict", &bytes).unwrap();
    let loaded = load("zh-dict").unwrap();
    assert_eq!(loaded.sha256, sha);
    assert_eq!(loaded.layout(), Layout::SmartCn);

    // P2-4: ordinary newlines do not break SmartCN sentences, while U+2029 does.
    assert_eq!(texts(&loaded, "研\n究"), ["研究"]);
    assert_eq!(texts(&loaded, "研\r\n究"), ["研究"]);
    assert_eq!(texts(&loaded, "研\n\n究"), ["研究"]);
    let para = tokens(&loaded, "研\u{2029}究");
    assert_eq!(
        para.iter()
            .map(|t| (t.position, t.text.as_str()))
            .collect::<Vec<_>>(),
        [(0, "研"), (2, "究")]
    );

    // P2-5: SmartCN normalizer preserves full-width characters (matching Lucene's
    // `SmartChineseAnalyzer.normalize`), while legacy Frequency folds widths.
    let norm_zh = |s: &str| {
        let mut an = crate::normalizer(Some(crate::Analyzer::ZhDict));
        let mut st = an.token_stream(s);
        let mut out = String::new();
        while st.advance() {
            out.push_str(&st.token().text);
        }
        out
    };
    assert_eq!(norm_zh("ＦＯＯ"), "ｆｏｏ");
    assert_eq!(norm_zh("FOO"), "foo");

    let freq_file = tmp.path().join("legacy.txt");
    write_frequency(&freq_file);
    let freq_bytes = compile(&freq_file, Layout::Frequency).unwrap();
    install("zh-dict", &freq_bytes).unwrap();
    assert_eq!(norm_zh("ＦＯＯ"), "foo");

    // Replacing `zh-dict` on disk beneath an already-open searcher must not change
    // expanded wildcard/prefix normalization for that open index generation.
    use tantivy::collector::Count;
    use tantivy::schema::{IndexRecordOption, Schema, TextFieldIndexing, TextOptions};
    use tantivy::{Index, doc, tokenizer::TextAnalyzer};

    let make_searcher = |d: Arc<Dictionary>| {
        let mut sb = Schema::builder();
        let opts = TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer("zh-dict")
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        );
        let field = sb.add_text_field("t", opts);
        let idx = Index::create_in_ram(sb.build());
        let tok = TextAnalyzer::builder(DictTokenizer(d))
            .filter(crate::filters::MapFilter(crate::filters::lowercase))
            .build();
        idx.tokenizers().register("zh-dict", tok);
        let mut w = idx.writer_with_num_threads(1, 15_000_000).unwrap();
        w.add_document(doc!(field => "foobar")).unwrap();
        w.commit().unwrap();
        (idx.reader().unwrap().searcher(), field)
    };

    let (freq_searcher, freq_field) = make_searcher(load("zh-dict").unwrap());
    let q1 = crate::lucene::parse(
        "ＦＯＯ*",
        &freq_searcher,
        freq_field,
        Some(crate::Analyzer::ZhDict),
    )
    .unwrap();
    assert_eq!(freq_searcher.search(&q1.query, &Count).unwrap(), 1);

    // Replace on-disk `zh-dict` with SmartCN while `freq_searcher` stays open.
    install("zh-dict", &bytes).unwrap();
    let q2 = crate::lucene::parse(
        "ＦＯＯ*",
        &freq_searcher,
        freq_field,
        Some(crate::Analyzer::ZhDict),
    )
    .unwrap();
    assert_eq!(freq_searcher.search(&q2.query, &Count).unwrap(), 1);
    let q2_adj = crate::lucene::parse_adjusted(
        "ＦＯＯ*",
        &freq_searcher,
        freq_field,
        Some(crate::Analyzer::ZhDict),
        None,
        None,
    )
    .unwrap();
    assert_eq!(freq_searcher.search(&q2_adj.query, &Count).unwrap(), 1);

    // And conversely: an open SmartCN searcher keeps SmartCN normalization when the
    // on-disk dictionary is swapped back to Frequency.
    let (sc_searcher, sc_field) = make_searcher(load("zh-dict").unwrap());
    install("zh-dict", &freq_bytes).unwrap();
    let q3 = crate::lucene::parse(
        "ＦＯＯ*",
        &sc_searcher,
        sc_field,
        Some(crate::Analyzer::ZhDict),
    )
    .unwrap();
    assert_eq!(sc_searcher.search(&q3.query, &Count).unwrap(), 0);
    let q4 = crate::lucene::parse(
        "foo*",
        &sc_searcher,
        sc_field,
        Some(crate::Analyzer::ZhDict),
    )
    .unwrap();
    assert_eq!(sc_searcher.search(&q4.query, &Count).unwrap(), 1);
}

#[test]
fn smartcn_validation_and_dense_prefix_graph() {
    let tmp = tempfile::tempdir().unwrap();

    // P2-6a: core frequency i32 overflow is rejected cleanly without panicking.
    let d_ovf = tmp.path().join("ovf");
    std::fs::create_dir(&d_ovf).unwrap();
    std::fs::write(d_ovf.join("coredict.txt"), "北 2147483647\n北 1\n").unwrap();
    std::fs::write(d_ovf.join("bigramdict.txt"), "").unwrap();
    assert!(compile(&d_ovf, Layout::SmartCn).is_err());

    // P2-6b: bigram frequency i32 overflow and non-positive frequencies are rejected.
    let d_bovf = tmp.path().join("bovf");
    std::fs::create_dir(&d_bovf).unwrap();
    std::fs::write(d_bovf.join("coredict.txt"), "北 10\n京 10\n").unwrap();
    std::fs::write(d_bovf.join("bigramdict.txt"), "北@京 2147483647\n北@京 1\n").unwrap();
    assert!(compile(&d_bovf, Layout::SmartCn).is_err());

    let d_neg = tmp.path().join("neg");
    std::fs::create_dir(&d_neg).unwrap();
    std::fs::write(d_neg.join("coredict.txt"), "北 -5\n").unwrap();
    std::fs::write(d_neg.join("bigramdict.txt"), "").unwrap();
    assert!(compile(&d_neg, Layout::SmartCn).is_err());

    // P2-6c: word longer than u16::MAX + 1 UTF-16 code units is rejected before encoding.
    let d_long = tmp.path().join("long");
    std::fs::create_dir(&d_long).unwrap();
    std::fs::write(
        d_long.join("coredict.txt"),
        format!("{} 1\n", "北".repeat(65_537)),
    )
    .unwrap();
    std::fs::write(d_long.join("bigramdict.txt"), "").unwrap();
    assert!(compile(&d_long, Layout::SmartCn).is_err());

    // P2-7a: Java serialized array with a non-null superclass descriptor is rejected.
    let d_super = tmp.path().join("super");
    std::fs::create_dir(&d_super).unwrap();
    let mut bad_super = vec![
        0xAC, 0xED, 0x00, 0x05, // STREAM_MAGIC + STREAM_VERSION
        0x75, // TC_ARRAY
        0x72, 0x00, 0x02, b'[', b'S', // TC_CLASSDESC "[S"
        0, 0, 0, 0, 0, 0, 0, 0,    // serialVersionUID
        0x02, // SC_SERIALIZABLE
        0x00, 0x00, // 0 fields
        0x78, // TC_ENDBLOCKDATA
        0x72, // non-null superclass TC_CLASSDESC (must be TC_NULL 0x70)
    ];
    std::fs::write(d_super.join("coredict.mem"), &bad_super).unwrap();
    std::fs::write(d_super.join("bigramdict.mem"), [0xAC, 0xED, 0x00, 0x05]).unwrap();
    assert!(compile(&d_super, Layout::SmartCn).is_err());

    // P2-7b: Truncated serialized short[] with declared length i32::MAX fails before alloc.
    bad_super.pop();
    bad_super.push(0x70); // TC_NULL superclass
    bad_super.extend_from_slice(&i32::MAX.to_be_bytes());
    let d_trunc = tmp.path().join("trunc");
    std::fs::create_dir(&d_trunc).unwrap();
    std::fs::write(d_trunc.join("coredict.mem"), &bad_super).unwrap();
    std::fs::write(d_trunc.join("bigramdict.mem"), [0xAC, 0xED, 0x00, 0x05]).unwrap();
    assert!(compile(&d_trunc, Layout::SmartCn).is_err());

    // P2-8: Pathological dense prefix chain does not materialize O(L^3) edges.
    let d_dense = tmp.path().join("dense");
    std::fs::create_dir(&d_dense).unwrap();
    let mut core = String::from("始##始 100000\n末##末 100000\n");
    for len in 1..=256 {
        core.push_str(&"北".repeat(len));
        core.push_str(" 10\n");
    }
    std::fs::write(d_dense.join("coredict.txt"), core).unwrap();
    std::fs::write(d_dense.join("bigramdict.txt"), "").unwrap();
    let dense = Dictionary::from_bytes(&compile(&d_dense, Layout::SmartCn).unwrap()).unwrap();
    let out = texts(&dense, &"北".repeat(256));
    assert!(!out.is_empty());
}

/// Compares `Layout::SmartCn` compiled from `$SPARKLES_SMARTCN_DIR` (`coredict.mem`
/// and `bigramdict.mem`) against Lucene 9.11.1 `SmartChineseAnalyzer` output in
/// `$SPARKLES_SMARTCN_IN` / `$SPARKLES_SMARTCN_OUT`.
#[test]
#[ignore]
fn smartcn_agrees_with_lucene() {
    let dir = PathBuf::from(std::env::var("SPARKLES_SMARTCN_DIR").unwrap());
    let bytes = compile(&dir, Layout::SmartCn).unwrap();
    let d = Dictionary::from_bytes(&bytes).unwrap();
    let input = std::fs::read_to_string(std::env::var("SPARKLES_SMARTCN_IN").unwrap()).unwrap();
    let expected = std::fs::read_to_string(std::env::var("SPARKLES_SMARTCN_OUT").unwrap()).unwrap();
    let input_lines: Vec<&str> = input.lines().collect();
    let expected_lines: Vec<&str> = expected.lines().collect();
    assert!(!input_lines.is_empty(), "SPARKLES_SMARTCN_IN is empty");
    assert_eq!(
        input_lines.len(),
        expected_lines.len(),
        "SPARKLES_SMARTCN_IN ({}) and SPARKLES_SMARTCN_OUT ({}) line counts differ",
        input_lines.len(),
        expected_lines.len()
    );
    let mut diffs = Vec::new();
    for (idx, (line, exp)) in input_lines.into_iter().zip(expected_lines).enumerate() {
        let mut last: Option<usize> = None;
        let mut words = Vec::new();
        for tok in tokens(&d, line) {
            let inc = match last {
                Some(l) => tok.position - l,
                None => tok.position + 1,
            };
            last = Some(tok.position);
            words.push(if inc == 1 {
                tok.text
            } else {
                format!("+{inc}:{}", tok.text)
            });
        }
        let got = words.join(" ");
        if got != exp {
            diffs.push(format!("line {}: expected {exp:?}, got {got:?}", idx + 1));
        }
    }
    assert!(diffs.is_empty(), "diffs:\n{}", diffs.join("\n"));
}

/// Segments the lines of `$SPARKLES_SEGMENT_IN` with the installed dictionary
/// `$SPARKLES_DICT` and writes them to `$SPARKLES_SEGMENT_OUT` (for checking a real
/// dictionary by hand).
#[test]
#[ignore]
fn segment_file() {
    let d = load(&std::env::var("SPARKLES_DICT").unwrap()).unwrap();
    let input = std::fs::read_to_string(std::env::var("SPARKLES_SEGMENT_IN").unwrap()).unwrap();
    let out: Vec<String> = input.lines().map(|l| texts(&d, l).join(" ")).collect();
    std::fs::write(
        std::env::var("SPARKLES_SEGMENT_OUT").unwrap(),
        out.join("\n") + "\n",
    )
    .unwrap();
}

#[test]
fn the_format_is_versioned_and_checked() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("dict.txt");
    write_frequency(&f);
    let bytes = compile(&f, Layout::Frequency).unwrap();
    let mut newer = bytes.clone();
    let next_version = FORMAT_VERSION + 1;
    newer[8..12].copy_from_slice(&next_version.to_le_bytes());
    let e = Dictionary::from_bytes(&newer).err().unwrap().to_string();
    assert!(e.contains(&format!("format version {next_version}")), "{e}");
    // format version 1 files remain readable
    let mut v1 = bytes.clone();
    v1[8..12].copy_from_slice(&1u32.to_le_bytes());
    let n = v1.len();
    let digest = sha2::Sha256::digest(&v1[..n - 32]);
    v1[n - 32..].copy_from_slice(&digest);
    assert_eq!(Dictionary::from_bytes(&v1).unwrap().words(), 5);
    let mut damaged = bytes.clone();
    let n = damaged.len();
    damaged[n / 2] ^= 1;
    let e = Dictionary::from_bytes(&damaged).err().unwrap().to_string();
    assert!(e.contains("damaged"), "{e}");
    assert!(Dictionary::from_bytes(b"not a dictionary at all, really not").is_err());
    // the same source compiles to the same bytes
    assert_eq!(bytes, compile(&f, Layout::Frequency).unwrap());
    // a malformed source is refused with its line
    std::fs::write(&f, "研究 lots\n").unwrap();
    let e = compile(&f, Layout::Frequency).err().unwrap().to_string();
    assert!(e.contains(":1:"), "{e}");
}

/// Replaces the checksum of `bytes` with that of its body, as a crafted file would.
fn reseal(bytes: &mut [u8]) {
    let (body, digest) = bytes.split_at_mut(bytes.len() - 32);
    digest.copy_from_slice(&sha2::Sha256::digest(body));
}

fn refusal(bytes: &[u8]) -> String {
    Dictionary::from_bytes(bytes)
        .err()
        .expect("the file is refused")
        .to_string()
}

/// The parsed source of the small word list of [`write_frequency`].
fn frequency_parts() -> Parts {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("dict.txt");
    write_frequency(&f);
    parse_frequency(&f).unwrap()
}

#[test]
fn a_matrix_larger_than_the_file_is_refused_before_it_is_allocated() {
    let mut parts = frequency_parts();
    parts.matrix = (u16::MAX, u16::MAX, Vec::new());
    let e = refusal(&encode(&parts, Layout::Frequency).unwrap());
    assert!(e.contains("a count runs past the end"), "{e}");
}

#[test]
fn categories_are_limited_to_the_bits_of_a_mask() {
    let with_categories = |n: usize, range: Option<(u32, u8)>| {
        let mut parts = frequency_parts();
        let default = parts.categories.pop().unwrap();
        for i in 1..n {
            parts.categories.push(Category {
                name: format!("C{i}"),
                ..default.clone()
            });
        }
        parts.categories.push(default);
        parts.unknown = vec![parts.unknown[0]; n];
        parts
            .ranges
            .extend(range.map(|(mask, d)| (0x4E00, 0x9FFF, mask, d)));
        encode(&parts, Layout::Frequency).unwrap()
    };
    // DEFAULT is last, so its bit is the highest one
    let d = Dictionary::from_bytes(&with_categories(32, Some((1 << 31, 31)))).unwrap();
    assert_eq!(d.category('a'), (1 << 31, 31));
    let e = refusal(&with_categories(33, None));
    assert!(e.contains("33 character categories"), "{e}");
    // a mask bit without a category
    let e = refusal(&with_categories(2, Some((0b110, 1))));
    assert!(e.contains("names no category"), "{e}");
}

#[test]
fn a_word_index_past_the_word_table_is_refused() {
    let bytes = encode(&frequency_parts(), Layout::Frequency).unwrap();
    // the word table follows the header, no strings and six entries of 19 bytes
    let at = 13 + 4 + 4 + 6 * 19;
    assert_eq!(bytes[at..at + 4], 5u32.to_le_bytes());
    let mut short = bytes.clone();
    short[at..at + 4].copy_from_slice(&4u32.to_le_bytes());
    short.drain(at + 4 + 4 * 8..at + 4 + 5 * 8);
    reseal(&mut short);
    let e = refusal(&short);
    assert!(e.contains("past the end of its table"), "{e}");
}

#[test]
fn a_korean_entry_without_a_part_of_speech_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_kodic(tmp.path());
    let mut parts = parse_mecab(tmp.path(), Layout::KoDic).unwrap();
    parts.entries[0].pos = NONE;
    let e = refusal(&encode(&parts, Layout::KoDic).unwrap());
    assert!(e.contains("refers past the end"), "{e}");
}

#[test]
fn a_korean_compound_keeps_only_the_parts_that_its_word_covers() {
    let tmp = tempfile::tempdir().unwrap();
    write_kodic(tmp.path());
    let lex = tmp.path().join("lex.csv");
    let text = std::fs::read_to_string(&lex).unwrap();
    std::fs::write(&lex, text.replace("남/NNG/*", "남/NNG/*+자/NNG/*")).unwrap();
    let d = Dictionary::from_bytes(&compile(tmp.path(), Layout::KoDic).unwrap()).unwrap();
    let words = |text: &str| -> Vec<(String, usize, usize, usize)> {
        tokens(&d, text)
            .into_iter()
            .map(|t| (t.text, t.offset_from, t.offset_to, t.position))
            .collect()
    };
    // the word ends the text, and the word is followed by another
    let first = [("썸".to_string(), 0, 3, 0), ("남".to_string(), 3, 6, 1)];
    assert_eq!(words("썸남"), first);
    let mut both = first.to_vec();
    both.push(("서울".to_string(), 7, 13, 2));
    assert_eq!(words("썸남 서울"), both);
}

#[test]
fn the_word_index_check_accepts_what_the_builder_writes() {
    let build = |keys: &std::collections::BTreeSet<Vec<u8>>| {
        let mut b = tantivy_fst::MapBuilder::memory();
        for (i, k) in keys.iter().enumerate() {
            b.insert(k, i as u64).unwrap();
        }
        b.into_inner().unwrap()
    };
    // keys that give nodes of every kind: up to 256 transitions, final nodes with
    // transitions, shared suffixes and distances of several bytes
    let mut keys = std::collections::BTreeSet::new();
    fst_check::open(&build(&keys), 0).unwrap();
    for i in 0..40_000u32 {
        let h = i.wrapping_mul(0x9E37_79B1).to_be_bytes();
        keys.insert(h[..1 + i as usize % 4].to_vec());
        keys.insert(format!("word{}", i % 5000).into_bytes());
    }
    let bytes = build(&keys);
    fst_check::open(&bytes, keys.len()).unwrap();
    assert!(fst_check::open(&bytes, keys.len() - 1).is_err());
    assert!(fst_check::open(&bytes, 0).is_err());
}

#[test]
fn the_word_index_check_reads_fst_version_1() {
    // Written by version 0.2.0 of the `fst` crate, whose nodes with more than 32
    // transitions have no index by input byte: the keys A to h and Az, in order, each
    // with its position.
    const V1: &str = "010000000000000000000000000000000001007a11412827262524232221201f\
                      1e1d1c1b1a191817161514131211100f0e0d0c0b0a0908070605040302000000\
                      0000000000000000000000000000000000000000000000000000000000000000\
                      0000000000016867666564636261605f5e5d5c5b5a595857565554535251504f\
                      4e4d4c4b4a494847464544434241112829000000000000008f00000000000000";
    let mut bytes: Vec<u8> = (0..V1.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&V1[i..i + 2], 16).unwrap())
        .collect();
    let mut keys: Vec<Vec<u8>> = (b'A'..=b'h').map(|b| vec![b]).collect();
    keys.insert(1, b"Az".to_vec());
    let fst = fst_check::open(&bytes, keys.len()).unwrap();
    for (i, k) in keys.iter().enumerate() {
        assert_eq!(fst.get(k).map(|o| o.value()), Some(i as u64), "{k:?}");
    }
    assert!(fst_check::open(&bytes, keys.len() - 1).is_err());
    // version 2 has the index, which these bytes have no room for
    bytes[0] = 2;
    assert!(fst_check::open(&bytes, keys.len()).is_err());
}

#[test]
fn a_file_with_any_byte_changed_never_panics() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("dict.txt");
    write_frequency(&file);
    let (ja, ko) = (tmp.path().join("ja"), tmp.path().join("ko"));
    std::fs::create_dir(&ja).unwrap();
    std::fs::create_dir(&ko).unwrap();
    write_ipadic(&ja);
    write_kodic(&ko);
    let mut panics = Vec::new();
    for (source, layout, text) in [
        (&file, Layout::Frequency, "研究生命起源と"),
        (&ja, Layout::Ipadic, "東京都庁に住んでいるコンピューター a"),
        (&ko, Layout::KoDic, "서울은 썸남 입니다 a"),
    ] {
        let bytes = compile(source, layout).unwrap();
        let body = bytes.len() - 32;
        // a cut anywhere is refused
        for n in 0..body {
            let mut cut = bytes[..n].to_vec();
            cut.extend_from_slice(&[0; 32]);
            reseal(&mut cut);
            assert!(
                Dictionary::from_bytes(&cut).is_err(),
                "{layout:?} cut at {n}"
            );
        }
        for at in 0..body {
            for value in [0x00, 0x01, 0x7F, 0x80, 0xFF, bytes[at] ^ 0x40] {
                let mut changed = bytes.clone();
                changed[at] = value;
                reseal(&mut changed);
                let read = std::panic::catch_unwind(|| {
                    if let Ok(d) = Dictionary::from_bytes(&changed) {
                        tokens(&d, text);
                    }
                });
                if read.is_err() {
                    panics.push((layout, at, value));
                }
            }
        }
    }
    assert!(panics.is_empty(), "{panics:?}");
}

#[test]
fn install_with_empty_dir_syncs_current_directory() {
    const CHILD: &str = "SPARKLES_TEXT_DICT_EMPTY_DIR_TEST";
    if std::env::var_os(CHILD).is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "dict::tests::install_with_empty_dir_syncs_current_directory",
                "--nocapture",
                "--test-threads=1",
            ])
            .current_dir(tmp.path())
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success(), "child test failed with {status}");
        assert!(tmp.path().join("zh-dict.sdict").is_file());
        return;
    }

    let src = Path::new("dict.txt");
    write_frequency(src);
    let bytes = compile(src, Layout::Frequency).unwrap();
    set_dir("");
    assert_eq!(path_of("zh-dict"), PathBuf::from("zh-dict.sdict"));
    let sha = install("zh-dict", &bytes).unwrap();
    sync_dir(Path::new("")).unwrap();
    let loaded = load("zh-dict").unwrap();
    assert_eq!(loaded.sha256, sha);
    assert_eq!(loaded.words(), 5);
}

static TEST_DIR_LOCK: Mutex<()> = Mutex::new(());

struct DirGuard(PathBuf);
impl Drop for DirGuard {
    fn drop(&mut self) {
        set_dir(&self.0);
    }
}

#[test]
fn wrapper_constructor_runs_outside_cache_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let _turn = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = DirGuard(dir());
    let tmp = tempfile::tempdir().unwrap();
    set_dir(tmp.path().join("dicts"));

    let src = tmp.path().join("dict.txt");
    std::fs::write(&src, "研究 100\n生命 100\n").unwrap();
    let v1 = compile(&src, Layout::Frequency).unwrap();
    std::fs::write(&src, "研究 200\n起源 100\n").unwrap();
    let v2 = compile(&src, Layout::Frequency).unwrap();
    let sha_v1 = install("zh-dict", &v1).unwrap();

    // A panic in the wrapper constructor must not poison LOADED.
    let panicked = std::panic::catch_unwind(|| {
        load_with_wrapper::<()>("zh-dict", |_| panic!("test wrapper constructor"))
    });
    assert!(panicked.is_err());

    let plain = load("zh-dict").unwrap();
    assert_eq!(plain.sha256, sha_v1);

    // Re-entering load_with_wrapper from inside the constructor must not deadlock,
    // must reuse the winning wrapper, and must drop the unused wrapper outside LOADED.
    struct ReentrantWrapper {
        inner: Arc<Dictionary>,
        drop_reentered: Option<Arc<AtomicBool>>,
    }
    impl Drop for ReentrantWrapper {
        fn drop(&mut self) {
            if let Some(flag) = &self.drop_reentered {
                let loaded = load("zh-dict").unwrap();
                assert!(!loaded.sha256.is_empty());
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    let loser_dropped_outside_lock = Arc::new(AtomicBool::new(false));
    let loser_flag = loser_dropped_outside_lock.clone();
    let mut inner_winner: Option<Arc<ReentrantWrapper>> = None;
    let outer = load_with_wrapper::<ReentrantWrapper>("zh-dict", |inner| {
        let winner = load_with_wrapper::<ReentrantWrapper>("zh-dict", |d| {
            Arc::new(ReentrantWrapper {
                inner: d,
                drop_reentered: None,
            })
        })
        .unwrap();
        inner_winner = Some(winner);
        Arc::new(ReentrantWrapper {
            inner,
            drop_reentered: Some(loser_flag),
        })
    })
    .unwrap();
    let winner = inner_winner.expect("inner load_with_wrapper ran");
    assert!(Arc::ptr_eq(&outer, &winner));
    assert!(Arc::ptr_eq(&outer.inner, &plain));
    assert!(loser_dropped_outside_lock.load(Ordering::SeqCst));

    let hit = load_with_wrapper::<ReentrantWrapper>("zh-dict", |_| {
        panic!("cached wrapper should be reused")
    })
    .unwrap();
    assert!(Arc::ptr_eq(&outer, &hit));

    // Replacing the dictionary while a wrapper constructor is in flight must not let
    // the stale constructor overwrite the newer version's cached wrapper.
    let sha_v2_cell = std::cell::RefCell::new(String::new());
    let stale = load_with_wrapper::<usize>("zh-dict", |_| {
        let sha_v2 = install("zh-dict", &v2).unwrap();
        *sha_v2_cell.borrow_mut() = sha_v2;
        let installed_v2 = load_with_wrapper::<usize>("zh-dict", |_| Arc::new(2)).unwrap();
        assert_eq!(*installed_v2, 2);
        Arc::new(1)
    })
    .unwrap();
    assert_eq!(*stale, 1);
    let current =
        load_with_wrapper::<usize>("zh-dict", |_| panic!("v2 wrapper should still be cached"))
            .unwrap();
    assert_eq!(*current, 2);
    assert_eq!(load("zh-dict").unwrap().sha256, *sha_v2_cell.borrow());
}

#[test]
fn install_retires_only_superseded_cache_entry() {
    use std::fs::{File, FileTimes};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    let _turn = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = DirGuard(dir());
    let tmp = tempfile::tempdir().unwrap();
    set_dir(tmp.path().join("dicts"));

    let src = tmp.path().join("dict.txt");
    std::fs::write(&src, "研究 100\n生命 100\n").unwrap();
    let v1 = compile(&src, Layout::Frequency).unwrap();
    std::fs::write(&src, "研究 200\n起源 100\n").unwrap();
    let v2 = compile(&src, Layout::Frequency).unwrap();
    std::fs::write(&src, "研究 300\n生命 150\n起源 90\n").unwrap();
    let v3 = compile(&src, Layout::Frequency).unwrap();

    struct TestWrapper {
        inner: Arc<Dictionary>,
        on_drop_reenter: Option<Arc<AtomicBool>>,
    }
    impl Drop for TestWrapper {
        fn drop(&mut self) {
            if let Some(flag) = &self.on_drop_reenter {
                let loaded = load("zh-dict").unwrap();
                assert!(!loaded.sha256.is_empty());
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    // 1. Install v1, cache it with a wrapper, then overwrite the file on disk with v2
    // without reloading first. Retirement must evict the superseded v1 entry and drop
    // it outside LOADED.lock().
    let sha_v1 = install("zh-dict", &v1).unwrap();
    let path = path_of("zh-dict");
    File::open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1)))
        .unwrap();
    let dropped_outside_lock = Arc::new(AtomicBool::new(false));
    let drop_flag = dropped_outside_lock.clone();
    let w1 = load_with_wrapper::<TestWrapper>("zh-dict", |inner| {
        Arc::new(TestWrapper {
            inner,
            on_drop_reenter: Some(drop_flag),
        })
    })
    .unwrap();
    assert_eq!(w1.inner.sha256, sha_v1);
    let weak_w1 = Arc::downgrade(&w1);
    drop(w1);

    let sha_v2 = Dictionary::from_bytes(&v2).unwrap().sha256;
    std::fs::write(&path, &v2).unwrap();
    File::open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(2)))
        .unwrap();
    let v2_stamp = file_stamp(&path).ok();
    retire_superseded_after_install(&path, &sha_v2, v2_stamp);
    assert!(weak_w1.upgrade().is_none());
    assert!(dropped_outside_lock.load(Ordering::SeqCst));

    // 2. If a concurrent reader already loaded and cached v2 before install acquires
    // LOADED.lock(), retirement must leave that v2 entry untouched (Arc::ptr_eq).
    let w2_first = load_with_wrapper::<TestWrapper>("zh-dict", |inner| {
        Arc::new(TestWrapper {
            inner,
            on_drop_reenter: None,
        })
    })
    .unwrap();
    assert_eq!(w2_first.inner.sha256, sha_v2);
    let w2_second =
        load_with_wrapper::<TestWrapper>("zh-dict", |_| panic!("v2 wrapper should be cached"))
            .unwrap();
    assert!(Arc::ptr_eq(&w2_first, &w2_second));

    retire_superseded_after_install(&path, &sha_v2, v2_stamp);

    let w2_third = load_with_wrapper::<TestWrapper>("zh-dict", |_| {
        panic!("install retirement must not evict an already-cached v2")
    })
    .unwrap();
    assert!(Arc::ptr_eq(&w2_first, &w2_third));
    assert!(Arc::ptr_eq(&w2_first.inner, &w2_third.inner));

    // 3. Even if a file stamp collides, a mismatched sha256 still retires the entry.
    let weak_w2 = Arc::downgrade(&w2_first);
    drop((w2_first, w2_second, w2_third));
    retire_superseded_after_install(&path, &sha_v1, v2_stamp);
    assert!(weak_w2.upgrade().is_none());

    // 4. If a newer v3 already replaced v2 on disk and was cached, a lagging v2
    // retirement must not evict the cached v3 entry.
    let sha_v3 = install("zh-dict", &v3).unwrap();
    let w3_first = load_with_wrapper::<TestWrapper>("zh-dict", |inner| {
        Arc::new(TestWrapper {
            inner,
            on_drop_reenter: None,
        })
    })
    .unwrap();
    assert_eq!(w3_first.inner.sha256, sha_v3);
    retire_superseded_after_install(&path, &sha_v2, v2_stamp);
    let w3_second = load_with_wrapper::<TestWrapper>("zh-dict", |_| {
        panic!("lagging v2 retirement must not evict cached v3")
    })
    .unwrap();
    assert!(Arc::ptr_eq(&w3_first, &w3_second));
}
