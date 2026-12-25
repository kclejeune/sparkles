//! Bookmarks, which name the commit that a transaction read (spec F29 §6.5).

use sparkles_bolt::status::{Failure, Status};
use std::fmt;
use std::sync::Arc;
use uuid::Uuid;

/// `sparkles:DATABASE:LINEAGE.SEQUENCE`
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Bookmark {
    /// the dataset, or `dataset@branch` for another branch than `main`
    pub database: String,
    /// the dataset id on `main` and the branch id on another branch
    pub lineage: Uuid,
    pub seq: u64,
}

impl fmt::Display for Bookmark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "sparkles:{}:{}.{}",
            self.database, self.lineage, self.seq
        )
    }
}

impl Bookmark {
    fn parse(text: &str) -> Option<Bookmark> {
        let (database, commit) = text.strip_prefix("sparkles:")?.split_once(':')?;
        let (lineage, seq) = commit.split_once('.')?;
        // `parse` alone would accept a sign and other forms of the id
        if database.is_empty() || lineage.len() != 36 || !seq.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let database = database.strip_suffix("@main").unwrap_or(database);
        Some(Bookmark {
            database: database.to_string(),
            lineage: lineage.parse().ok()?,
            seq: seq.parse().ok()?,
        })
    }

    /// Read the bookmarks of a request.
    pub fn all(texts: &[Arc<str>]) -> Result<Vec<Bookmark>, Failure> {
        texts
            .iter()
            .map(|t| {
                Bookmark::parse(t).ok_or_else(|| {
                    Failure::new(
                        Status::InvalidBookmark,
                        "invalid-bookmark: a bookmark does not have the form sparkles:DATABASE:COMMIT",
                    )
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bookmark_is_parsed_as_it_is_written() {
        for text in [
            "sparkles:movies:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.42",
            "sparkles:movies@dev:9d0c41e2-51c7-4b0e-8f3a-6a2f0d1c7b94.7",
        ] {
            assert_eq!(Bookmark::parse(text).unwrap().to_string(), text);
        }
        let main = "sparkles:movies@main:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.42";
        assert_eq!(Bookmark::parse(main).unwrap().database, "movies");
        for text in [
            "",
            "FB:kcwQ",
            "sparkles:movies:42",
            "sparkles::3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.42",
            "sparkles:movies:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.",
            "sparkles:movies:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.+4",
            "sparkles:movies:3f1c9a2e7b4d4c1e9a550c2b8e61d7aa.4",
            "sparkles:movies:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.18446744073709551616",
            "sparkles:a:b:3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa.4",
        ] {
            assert_eq!(Bookmark::parse(text), None, "{text}");
        }
    }
}
