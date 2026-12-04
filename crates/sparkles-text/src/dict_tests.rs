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
    newer[8..12].copy_from_slice(&2u32.to_le_bytes());
    let e = Dictionary::from_bytes(&newer).err().unwrap().to_string();
    assert!(e.contains("format version 2"), "{e}");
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
