use orbit_catalog_packager::{Result, write_enrichment_ids};
use std::{
    env,
    path::{Path, PathBuf},
};

fn main() -> Result<()> {
    let mut root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut output = PathBuf::from("data/enrichment-ids.txt");
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = PathBuf::from(args.next().ok_or("--root needs a path")?),
            "--output" => output = PathBuf::from(args.next().ok_or("--output needs a path")?),
            "--help" | "-h" => {
                println!(
                    "Usage: catalog-enrichment-ids [--root PATH] [--output PATH]\n\nBuild an ordered ID list from staged games, cached provider pages, and any published archive."
                );
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    let root = root.canonicalize()?;
    if !output.is_absolute() {
        output = root.join(output);
    }
    let count = write_enrichment_ids(&root, &output)?;
    println!("Wrote {count} game IDs to {}", output.display());
    Ok(())
}
