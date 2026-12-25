//! Helpers for the engine's own tests.

/// Options of a dataset whose first index build is `flat`, for tests that read or damage
/// the files of that layout or assert its streaming, staged and block-level partial
/// builds.
pub(crate) fn flat_options() -> super::StoreOptions {
    super::StoreOptions {
        build: crate::builder::BuildOptions::default()
            .with_index_format(crate::builder::IndexFormat::Flat),
        ..Default::default()
    }
}

/// Options of a dataset whose first index build is `partitioned`, whatever the process
/// default is.
pub(crate) fn partitioned_options() -> super::StoreOptions {
    super::StoreOptions {
        build: crate::builder::BuildOptions::default()
            .with_index_format(crate::builder::IndexFormat::Partitioned),
        ..Default::default()
    }
}

/// Run a check that takes the options of its datasets as the tests `<name>::flat` and
/// `<name>::partitioned`. Behaviour that does not depend on the layout is tested on both.
macro_rules! for_each_layout {
    ($name:ident) => {
        mod $name {
            #[test]
            fn flat() {
                super::$name(crate::store::flat_options);
            }

            #[test]
            fn partitioned() {
                super::$name(crate::store::partitioned_options);
            }
        }
    };
}
pub(crate) use for_each_layout;

/// Shorthands that do what the methods of the same names on the `sparkles` crate's
/// `Dataset` do, so the tests that used a `Dataset` before it moved out of the engine run
/// unchanged on a `Store`. The geometry tests are the only users.
#[cfg(feature = "geo")]
mod shorthands {
    use crate::error::Result;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::update::UpdateStats;
    use crate::sparql::{QueryOptions, QueryResult};
    use crate::store::Store;

    impl Store {
        /// Load RDF text in one commit and return the number of new quads.
        pub(crate) fn load_str(&self, data: &str, format: RdfFormat) -> Result<u64> {
            self.load(&[Source::from_bytes(data.as_bytes().to_vec(), format, None)])
        }

        /// Run a SPARQL query with the store's DESCRIBE setting.
        pub(crate) fn query(&self, query: &str) -> Result<QueryResult> {
            let opts = QueryOptions {
                describe: self.describe_settings(),
                ..Default::default()
            };
            crate::sparql::query(self.snapshot(), query, &opts)
        }

        /// Run a SPARQL Update request with the default options.
        pub(crate) fn update(&self, update: &str) -> Result<UpdateStats> {
            crate::sparql::update::update(self, update, &QueryOptions::default())
        }
    }
}
