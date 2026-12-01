use orbit_catalog_packager::{
    Result, categorize, collect, lock_catalog_stage, qualify, run_command,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

#[derive(Copy, Clone, PartialEq, Eq)]
enum Action {
    Build,
    Update,
    Games,
    Collections,
}

struct Options {
    action: Action,
    root: PathBuf,
    orbit_sources: PathBuf,
    padrino_checkout: Option<PathBuf>,
    offline: bool,
    skip_html: bool,
    keep_stage: bool,
    stage_only: bool,
    insight_feeds: Option<PathBuf>,
    insight_lookups: Option<PathBuf>,
    insight_order: Option<PathBuf>,
}

fn options() -> Result<Options> {
    let default_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut root = default_root;
    let mut orbit_sources = None;
    let mut padrino_checkout = None;
    let mut offline = false;
    let mut skip_html = false;
    let mut keep_stage = false;
    let mut stage_only = false;
    let mut insight_feeds = None;
    let mut insight_lookups = None;
    let mut insight_order = None;
    let mut args = env::args().skip(1).peekable();
    let action = match args.peek().map(String::as_str) {
        Some("games") => Action::Games,
        Some("collections") => Action::Collections,
        Some("update") => Action::Update,
        Some("build") | None => Action::Build,
        Some(arg) if arg.starts_with('-') => Action::Build,
        Some(cmd) => return Err(format!("unknown command {cmd}; run catalog-stage --help").into()),
    };
    if args.peek().is_some_and(|arg| !arg.starts_with('-')) {
        args.next();
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = PathBuf::from(args.next().ok_or("--root needs a path")?),
            "--orbit-sources" => {
                orbit_sources = Some(PathBuf::from(
                    args.next().ok_or("--orbit-sources needs a path")?,
                ))
            }
            "--padrino-checkout" => {
                padrino_checkout = Some(PathBuf::from(
                    args.next().ok_or("--padrino-checkout needs a path")?,
                ));
            }
            "--offline" => offline = true,
            "--skip-html" => skip_html = true,
            "--keep-stage" => keep_stage = true,
            "--stage-only" => stage_only = true,
            "--insight-feeds" => {
                insight_feeds = Some(PathBuf::from(
                    args.next().ok_or("--insight-feeds needs a path")?,
                ));
            }
            "--insight-lookups" => {
                insight_lookups = Some(PathBuf::from(
                    args.next().ok_or("--insight-lookups needs a path")?,
                ));
            }
            "--insight-order" => {
                insight_order = Some(PathBuf::from(
                    args.next().ok_or("--insight-order needs a path")?,
                ));
            }
            "--help" | "-h" => {
                println!(
                    "Usage: catalog-stage [build|update] [--root PATH] [--orbit-sources PATH] [--padrino-checkout PATH] [--offline] [--skip-html] [--keep-stage|--stage-only] [--insight-feeds PATH] [--insight-lookups PATH] [--insight-order PATH]\n       catalog-stage games [--root PATH] [--insight-feeds PATH] [--insight-lookups PATH] [--insight-order PATH] [--offline]\n       catalog-stage collections [--root PATH]\n\nBuild rebuilds the catalogue. Update adds entries newer than the published fetch date. --stage-only leaves the JSON stage in place and skips packaging. --insight-feeds fills gaps from configured exports. --insight-lookups configures individual game page requests after bulk enrichment. --insight-order follows game IDs listed one per line."
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    if matches!(action, Action::Games | Action::Collections)
        && (orbit_sources.is_some()
            || padrino_checkout.is_some()
            || skip_html
            || keep_stage
            || stage_only)
    {
        return Err("source preparation and packaging options require build or update".into());
    }
    if action == Action::Collections
        && (offline
            || insight_feeds.is_some()
            || insight_lookups.is_some()
            || insight_order.is_some())
    {
        return Err("collections accepts only --root".into());
    }
    let root = root.canonicalize()?;
    Ok(Options {
        action,
        orbit_sources: orbit_sources.unwrap_or_else(|| root.join("data/.cache/sources")),
        root,
        padrino_checkout,
        offline,
        skip_html,
        keep_stage,
        stage_only,
        insight_feeds,
        insight_lookups,
        insight_order,
    })
}

fn remove_stage(stage: &Path) -> Result<()> {
    for attempt in 0..6 {
        match fs::remove_dir_all(stage) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty && attempt < 5 => {
                let _ = fs::remove_file(stage.join(".DS_Store"));
                thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err("staging cleanup exhausted retries".into())
}

fn is_finder_residue(stage: &Path) -> Result<bool> {
    Ok(fs::read_dir(stage)?
        .filter_map(std::result::Result::ok)
        .all(|entry| entry.file_name() == ".DS_Store"))
}

fn main() -> Result<()> {
    let options = options()?;
    let _stage_lock = lock_catalog_stage(&options.root)?;
    let feeds = options
        .insight_feeds
        .as_deref()
        .map(collect::InsightFeeds::load)
        .transpose()?;
    let mut lookups = options
        .insight_lookups
        .as_deref()
        .map(collect::InsightLookups::load)
        .transpose()?;
    if let Some(path) = &options.insight_order {
        let order = fs::read_to_string(path)?
            .lines()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        lookups
            .as_mut()
            .ok_or("--insight-order requires --insight-lookups")?
            .set_game_order(order, path.clone());
    }
    let cache_dir = options.root.join("data/.cache/sources");
    fs::create_dir_all(&cache_dir)?;
    match options.action {
        Action::Games => {
            return categorize::stage_games_with_sources(
                &options.root,
                feeds.as_ref(),
                lookups.as_ref(),
                options.offline,
            );
        }
        Action::Collections => return categorize::stage_collections(&options.root),
        Action::Build | Action::Update => {}
    }
    let update = (options.action == Action::Update)
        .then(|| collect::UpdateWindow::load(&options.root, options.offline))
        .transpose()?;
    if update.is_some() && lookups.is_none() {
        lookups = Some(collect::InsightLookups::for_catalogue_update());
    }
    let stage = options.root.join(".tmp");
    let stage_path = stage.canonicalize().unwrap_or_else(|_| stage.clone());
    if let Some(feeds) = &feeds {
        feeds.check_outside_stage(&stage_path)?;
    }
    for (name, source) in [
        ("--orbit-sources", Some(options.orbit_sources.as_path())),
        ("--padrino-checkout", options.padrino_checkout.as_deref()),
        ("--insight-lookups", options.insight_lookups.as_deref()),
        ("--insight-order", options.insight_order.as_deref()),
    ] {
        if let Some(source) = source
            && source
                .canonicalize()
                .is_ok_and(|path| path.starts_with(&stage_path))
        {
            return Err(format!("{name} must be outside the temporary staging directory").into());
        }
    }
    let marker = stage.join(".orbit-catalog-stage");
    if stage.exists() {
        if !marker.is_file() && !is_finder_residue(&stage)? {
            return Err(format!(
                "refusing to remove unmarked staging directory: {}",
                stage.display()
            )
            .into());
        }
        remove_stage(&stage)?;
    }
    let stage_dir = stage.join("games/_sources");
    fs::create_dir_all(&stage_dir)?;
    fs::write(&marker, b"Orbit catalogue staging\n")?;
    let prepared = collect::prepare_sources(
        &options.root,
        &stage_dir,
        &options.orbit_sources,
        options.padrino_checkout.as_deref(),
        options.offline,
    )?;
    qualify::stage_atlas_dates(&stage_dir)?;
    eprintln!("Deduplicate games");
    if let Some(window) = &update {
        categorize::stage_catalogue_update(
            &options.root,
            feeds.as_ref(),
            lookups.as_ref(),
            options.offline,
            window,
        )?;
    } else {
        categorize::stage_games_with_sources(
            &options.root,
            feeds.as_ref(),
            lookups.as_ref(),
            options.offline,
        )?;
    }
    categorize::stage_collections(&options.root)?;
    if options.stage_only {
        if update.is_none() {
            prepared.persist(false)?;
        }
        return Ok(());
    }
    let packager = env::current_exe()?.with_file_name("orbit-catalog-packager");
    if !packager.is_file() {
        return Err(format!(
            "missing sibling packager {}; build both Rust binaries",
            packager.display()
        )
        .into());
    }
    let mut package = Command::new(packager);
    package.arg("--root").arg(&options.root);
    if !options.offline {
        package.args(["--fetch-artwork", "--refresh-regions", "120"]);
    }
    if !options.skip_html && !options.offline {
        package.args(["--fetch-html", "--workers", "24"]);
    }
    run_command(&mut package, "Build compressed Protobuf data")?;
    prepared.persist(!options.offline)?;
    if let Some(window) = &update {
        window.finish(&options.root)?;
    }
    if !options.keep_stage {
        remove_stage(&stage)?;
        eprintln!("Cleaned .tmp/");
    }
    Ok(())
}
