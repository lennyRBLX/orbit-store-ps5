use orbit_catalog_packager::{PackageOptions as Options, Result, write_catalog};
use std::{
    env,
    path::{Path, PathBuf},
};

fn options() -> Result<Options> {
    let mut output = Options {
        root: Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        workers: 32,
        ..Options::default()
    };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => output.root = PathBuf::from(args.next().ok_or("--root needs a path")?),
            "--fetch-html" => output.fetch_html = true,
            "--fetch-artwork" | "--fetch-logos" => output.fetch_artwork = true,
            "--refresh-covers" => output.refresh_covers = true,
            "--refresh-key-art" => output.refresh_key_art = true,
            "--refresh-regions" => {
                output.region_request_limit = Some(
                    args.next()
                        .ok_or("--refresh-regions needs a request limit")?
                        .parse()?,
                )
            }
            "--retry-failed" => output.retry_failed = true,
            "--probe-limit" => {
                output.probe_limit =
                    Some(args.next().ok_or("--probe-limit needs a number")?.parse()?)
            }
            "--workers" => {
                output.workers = args.next().ok_or("--workers needs a number")?.parse()?
            }
            "--help" | "-h" => {
                println!(
                    "Usage: orbit-catalog-packager [--root PATH] [--fetch-html] [--fetch-artwork] [--refresh-key-art] [--refresh-covers] [--refresh-regions N] [--retry-failed] [--probe-limit N] [--workers N]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    output.root = output.root.canonicalize()?;
    if !output.root.join(".tmp/games/manifest.json").is_file() {
        return Err(format!(
            "{} has no staged .tmp/games/manifest.json",
            output.root.display()
        )
        .into());
    }
    Ok(output)
}

fn main() -> Result<()> {
    write_catalog(options()?)
}
