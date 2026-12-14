//! `sparkles vocab-index`: add the numeric column (`vocab.num`) to an existing generation.

use anyhow::Result;
use sparkles::store::{Store, StoreOptions};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct VocabIndexArgs {
    #[arg(long)]
    pub loc: PathBuf,
}

pub fn run(args: VocabIndexArgs, opts: StoreOptions) -> Result<()> {
    let store = Store::open_existing(&args.loc, opts, None)?;
    match store.add_numeric_column()? {
        Some(0) => println!("the vocabulary holds no numeric literals, no vocab.num"),
        Some(n) => println!("wrote vocab.num ({n} values)"),
        None => println!("the current index already has vocab.num"),
    }
    Ok(())
}
