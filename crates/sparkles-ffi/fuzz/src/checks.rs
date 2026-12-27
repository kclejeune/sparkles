//! What the reader of the binding's term batches promises on any input, shared by the fuzz
//! target and by `tests/decoder_corpus.rs`, which includes this file.

use oxrdf::BlankNode;
use sparkles_ffi::encode::{self, Borrowed, Indexed, Item, Reader};

pub type Checked = Result<(), String>;

/// The most triple-term tags in an input that [`reader`] decodes. The reader recurses once
/// for each triple term in a triple term, so this bounds its stack. An input that holds more
/// is not decoded, which keeps the target on findings other than the depth of the recursion.
pub const MAX_TRIPLE_TAGS: usize = 128;

/// A batch of terms. The three ways to read an item agree, and a decoded term survives
/// another round trip.
pub fn reader(data: &[u8]) -> Checked {
    let tags = data.iter().filter(|b| **b == encode::TRIPLE).count();
    if tags > MAX_TRIPLE_TAGS {
        return Err(format!("{tags} bytes may start a triple term"));
    }
    let resolve = |label: &str| (label == "known").then(|| BlankNode::new_unchecked("resolved"));
    let mut items = Reader::new(data, &resolve);
    let mut indexed = Reader::new(data, &resolve);
    let mut borrowed = Some(Reader::new(data, &resolve));
    let mut terms = Vec::new();
    while !items.at_end() {
        let item = items.item();
        let other = indexed.indexed();
        if let Some(b) = borrowed.as_mut().map(Reader::borrowed) {
            match (b, &item) {
                (Some(Borrowed::Term(t)), Ok(Item::Term(owned))) => assert_eq!(t, owned.as_ref()),
                (Some(Borrowed::None), Ok(Item::None))
                | (Some(Borrowed::DefaultGraph), Ok(Item::DefaultGraph))
                | (Some(Borrowed::UnionGraph), Ok(Item::UnionGraph)) => {}
                // the caller starts again with `item` at the first term this cannot lend
                (None, _) => borrowed = None,
                (b, item) => panic!("borrowed {b:?}, decoded {item:?}"),
            }
        }
        let item = match (item, other) {
            (Ok(item), Ok(other)) => {
                match (&item, other) {
                    (Item::Term(t), Indexed::First(first)) => {
                        assert_eq!(*t, first);
                        terms.push(first);
                    }
                    (Item::Term(t), Indexed::Repeat(i)) => assert_eq!(*t, terms[i]),
                    (Item::None, Indexed::None)
                    | (Item::DefaultGraph, Indexed::DefaultGraph)
                    | (Item::UnionGraph, Indexed::UnionGraph) => {}
                    (item, other) => panic!("decoded {item:?}, indexed {other:?}"),
                }
                item
            }
            (Err(e), Err(_)) => return Err(e.to_string()),
            (item, other) => panic!("decoded {item:?}, indexed {other:?}"),
        };
        assert_eq!(items.at_end(), indexed.at_end());
        if let Item::Term(t) = item {
            let mut bytes = Vec::new();
            encode::write_term(&mut bytes, &t, &|_| None);
            let mut again = Reader::new(&bytes, &|_| None);
            assert_eq!(again.item().expect("a written term reads"), Item::Term(t));
            assert!(again.at_end());
        }
    }
    Ok(())
}
