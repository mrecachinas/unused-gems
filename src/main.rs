use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser;
use rayon::prelude::*;

use unused_gems::types::GemStatus;
use unused_gems::{
    adapters, cache, dependencies, diff, gemfile, ignore, introspect, known, lockfile, matcher,
    output, platforms, scanner, scripts, types,
};

/// Exit codes: 0 = no unused gems, 1 = unused gems found, 2 = fatal error.
const EXIT_ERROR: i32 = 2;

struct BundleIndex {
    names: Vec<String>,
    installed: HashMap<String, PathBuf>,
    vendor: HashMap<String, PathBuf>,
}

/// A gem that Rails loads because of a setting, not a require or constant.
struct ConfigEvidence {
    gem: String,
    adapter: String,
    kind: &'static str,
    source: String,
}

impl BundleIndex {
    fn declares(&self, gem: &types::GemEntry) -> bool {
        self.names.binary_search(&gem.name).is_ok()
    }

    fn build(
        project_dirs: &[PathBuf],
        gem_paths: &[PathBuf],
        manifests: &[Vec<types::GemEntry>],
        locks: &[(PathBuf, lockfile::Lockfile)],
        platform: Option<&str>,
    ) -> (Vec<BundleIndex>, introspect::ArtifactCandidates) {
        let (registry, cached) = rayon::join(
            || introspect::installed_candidates(gem_paths),
            || introspect::vendor_candidates(project_dirs),
        );
        let indexes = manifests.par_iter().zip(locks).map(|(manifest, (path, lock))| {
            let mut names: Vec<_> = manifest.iter().map(|gem| gem.name.clone()).collect();
            names.sort();
            let mut installed = registry.select_declared(&names, lock, platform);
            let mut vendor = cached.select_declared(&names, lock, platform);
            introspect::index_declared_gem_sources(
                &project_dirs[0], manifest, gem_paths, std::slice::from_ref(path), &mut installed,
            );
            for gem in manifest {
                if gem.source.is_some() || installed.contains_key(&gem.name) {
                    vendor.remove(&gem.name);
                }
                let locked = lock.artifacts(&gem.name);
                if !installed.contains_key(&gem.name) && !locked.is_empty()
                    && !matches!(gem.source, Some(types::GemSource::Path(_)))
                    && !locked.iter().any(|artifact| {
                        introspect::is_default_gem(gem_paths, &artifact.full_name(&gem.name))
                    }) {
                    eprintln!(
                        "Warning: locked artifact for gem '{}' is not installed; falling back to curated metadata, heuristics and vendor/cache",
                        gem.name
                    );
                }
            }
            BundleIndex { names, installed, vendor }
        }).collect();
        (indexes, registry)
    }
}

#[derive(Parser)]
#[command(name = "unused-gems")]
#[command(about = "High-performance scanner for unused gems in Ruby projects")]
#[command(version = env!("CARGO_PKG_VERSION"))]
struct Cli {
    /// Output format: text (default), json, github
    #[arg(short, long, default_value = "text", value_parser = ["text", "json", "github"])]
    output: String,

    /// Number of parallel scanning threads. When set, this also overrides the
    /// scanner's conservative walker thread cap (default 4) — useful for large
    /// cold scans on many-core machines. Leave unset to keep the default cap.
    #[arg(short, long)]
    jobs: Option<NonZeroUsize>,

    /// Show detailed output (file locations, require paths, transitive deps)
    #[arg(short, long)]
    verbose: bool,

    /// Suppress progress messages, only show results
    #[arg(short, long)]
    quiet: bool,

    /// Path to ignore file (default: .unused_gems.yml in project root). Relative
    /// paths resolve against the scanned directory.
    #[arg(long)]
    ignore_file: Option<String>,

    /// Gemfile path(s) to analyze. Repeat for monorepos. Defaults to <directory>/Gemfile,
    /// falling back to <directory>/gems.rb. Each Gemfile uses its own lockfile
    /// (`<gemfile>.lock`, or `gems.locked` for `gems.rb`).
    #[arg(long)]
    gemfile: Vec<String>,

    /// Compare against a previous JSON output file and show changes
    /// (rendered as text, json or github annotations per --output)
    #[arg(long)]
    diff: Option<String>,

    /// Additional directories to skip (comma-separated names or root-relative paths)
    #[arg(long, value_delimiter = ',')]
    skip_dirs: Option<Vec<String>>,

    /// Rails environment(s) whose Gemfile groups should be considered active
    /// (comma-separated or repeated, e.g. --rails-env development,test)
    #[arg(long, value_delimiter = ',')]
    rails_env: Vec<String>,

    /// Disable file cache (always scan all files fresh)
    #[arg(long)]
    no_cache: bool,

    /// Exit code policy: none (always 0), any (1 if unused), new (1 only for new unused in diff)
    #[arg(long, default_value = "any", value_parser = ["none", "any", "new"])]
    fail_on: String,

    /// Emit SARIF JSON to stdout (overrides output format)
    #[arg(long)]
    sarif: bool,

    /// Exit 0 with a notice when Gemfile is missing instead of failing
    #[arg(long)]
    allow_missing_gemfile: bool,

    /// Directory to scan (default: current directory)
    #[arg(default_value = ".")]
    directory: String,
}

/// Prism and its visitors recurse on nested code, up to 10,000 levels, which
/// overflows the default 2 MiB. Unused stack doesn't take up memory.
const WORKER_STACK_BYTES: usize = 64 * 1024 * 1024;

fn main() {
    // Read when the first thread starts. The walker has no setting for it.
    if std::env::var_os("RUST_MIN_STACK").is_none() {
        std::env::set_var("RUST_MIN_STACK", WORKER_STACK_BYTES.to_string());
    }

    let cli = Cli::parse();

    let dir = Path::new(&cli.directory)
        .canonicalize()
        .unwrap_or_else(|_| {
            eprintln!("Error: {} is not a valid directory", cli.directory);
            std::process::exit(EXIT_ERROR);
        });

    if !dir.is_dir() {
        eprintln!("Error: {} is not a directory", dir.display());
        std::process::exit(EXIT_ERROR);
    }

    // Load the diff baseline up front so a bad path fails before scanning.
    let baseline = cli.diff.as_deref().map(|path| {
        diff::load_baseline(path).unwrap_or_else(|e| {
            eprintln!("Error: {}", e);
            std::process::exit(EXIT_ERROR);
        })
    });
    if cli.fail_on == "new" && baseline.is_none() {
        eprintln!(
            "Warning: --fail-on new only applies with --diff; exit code will be 0 regardless of unused gems"
        );
    }
    if cli.sarif && baseline.is_some() {
        eprintln!("Warning: --sarif is ignored with --diff; use -o json or -o github");
    }

    // Configure the rayon global pool when --jobs specified. This affects
    // `par_iter`/`rayon::join` work throughout the pipeline. The walker's
    // thread count is plumbed explicitly below via `scan_source_tree_with_threads`
    // so an explicit `--jobs` actually raises the walker fan-out past the
    // conservative default cap of 4.
    if let Some(jobs) = cli.jobs.map(NonZeroUsize::get) {
        rayon::ThreadPoolBuilder::new()
            .num_threads(jobs)
            .build_global()
            .ok();
    }
    let walker_threads = cli.jobs.map(NonZeroUsize::get);

    let mut skip_dirs: Vec<&str> = scanner::default_skip_dirs();
    let extra_skip: Vec<String> = cli.skip_dirs.unwrap_or_default();
    let extra_refs: Vec<&str> = extra_skip.iter().map(|s| s.as_str()).collect();
    skip_dirs.extend(extra_refs.iter().copied());

    let bench = std::env::var("BENCH").is_ok();
    macro_rules! timed {
        ($label:expr, $block:expr) => {{
            let _start = std::time::Instant::now();
            let _result = $block;
            if bench {
                eprintln!(
                    "  {:30} {:>6.2}ms",
                    $label,
                    _start.elapsed().as_secs_f64() * 1000.0
                );
            }
            _result
        }};
    }

    if !cli.quiet {
        eprintln!("Scanning for unused gems in {}...", dir.display());
        eprintln!();
    }

    let explicit_gemfiles = !cli.gemfile.is_empty();
    let gemfile_paths: Vec<PathBuf> = if explicit_gemfiles {
        cli.gemfile
            .iter()
            .map(|p| {
                let path = PathBuf::from(p);
                if path.is_absolute() {
                    path
                } else {
                    dir.join(path)
                }
            })
            .collect()
    } else {
        vec![gemfile::default_gemfile_path(&dir)]
    };

    // Bundler keeps settings, scripts, vendored gems and caches next to each
    // Gemfile. The scan root comes first.
    let mut project_dirs = vec![dir.clone()];
    for path in &gemfile_paths {
        let mut project = path.parent().unwrap_or(&dir).to_path_buf();
        if project.components().any(|part| part.as_os_str() == "..") {
            project = project.canonicalize().unwrap_or(project);
        }
        if !project_dirs.contains(&project) {
            project_dirs.push(project);
        }
    }

    // Check Gemfile existence before parsing (exit 2 if missing)
    let missing_gemfiles: Vec<&PathBuf> = gemfile_paths.iter().filter(|p| !p.exists()).collect();
    if !missing_gemfiles.is_empty() {
        if cli.allow_missing_gemfile {
            eprintln!(
                "Notice: Missing Gemfile(s): {} — skipping.",
                missing_gemfiles
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            std::process::exit(0);
        } else {
            eprintln!(
                "Error: Missing Gemfile(s): {}",
                missing_gemfiles
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            std::process::exit(EXIT_ERROR);
        }
    }

    // Load file cache
    let file_cache = if cli.no_cache {
        Arc::new(cache::FileCache::disabled())
    } else {
        Arc::new(timed!("cache_load", cache::FileCache::load(&dir)))
    };

    // Keep each Gemfile paired with its own lock until artifact selection.
    let mut manifests: Vec<_> = timed!(
        "parse_gemfile",
        gemfile_paths
            .iter()
            .map(|path| gemfile::parse_gemfiles(&dir, std::slice::from_ref(path)))
            .collect()
    );

    // 2. Resolve installed artifacts while walking the project.
    let cache_for_scan = Arc::clone(&file_cache);
    let ignore_file_ref = cli.ignore_file.as_deref();
    let ignore_config = timed!(
        "load_ignore_file",
        crate::ignore::load_ignore_file(&dir, ignore_file_ref)
    );
    let adapter_overrides = &ignore_config.adapter_overrides;
    let locks: Vec<_> = timed!(
        "parse_gemfile_lock",
        gemfile_paths
            .iter()
            .map(|file| {
                let path = lockfile::lockfile_path_for(file);
                let lock = lockfile::parse_lockfile_path(&path);
                (path, lock)
            })
            .collect()
    );
    let needs_runtime_platform = manifests
        .iter()
        .flatten()
        .any(types::GemEntry::has_platform_constraints)
        || locks
            .iter()
            .any(|(_, lock)| lock.has_platform_specific_registry_artifacts());
    let path_gems: Vec<_> = manifests
        .iter()
        .flatten()
        .filter(|g| matches!(g.source, Some(types::GemSource::Path(_))))
        .cloned()
        .collect();
    // Asking Ruby for its platform or gem path can take longer than the walk.
    let ((runtime_platform, (indexes, registry)), (mut scan_results, cache_updates)) = timed!(
        "concurrent_init",
        rayon::join(
            || {
                let runtime_platform = needs_runtime_platform
                    .then(|| timed!("resolve_platform", platforms::resolve_current_runtime(&dir)));
                // Declarations for other platforms never reach Bundler.require on this one.
                if let Some(runtime_platform) = &runtime_platform {
                    drop_other_platforms(&mut manifests, runtime_platform.dsl_tokens());
                }
                let gem_paths = timed!("find_gem_paths", {
                    let mut paths = introspect::find_gem_paths(&dir);
                    for project in &project_dirs[1..] {
                        let bundled = introspect::bundled_gem_path(project);
                        paths.extend(bundled.filter(|path| !paths.contains(path)));
                    }
                    paths
                });
                let gem_platform = runtime_platform
                    .as_ref()
                    .and_then(platforms::RuntimePlatform::gem_platform);
                let bundle = timed!(
                    "build_gem_index",
                    BundleIndex::build(&project_dirs, &gem_paths, &manifests, &locks, gem_platform)
                );
                (runtime_platform, bundle)
            },
            || {
                timed!(
                    "scan_source_tree",
                    scanner::scan_source_tree_with_options(
                        &dir,
                        cache_for_scan,
                        &scanner::WalkOptions {
                            skip_dirs: &skip_dirs,
                            explicit_skip_dirs: &extra_refs,
                            threads: walker_threads,
                            gems: &path_gems,
                            project_dirs: &project_dirs,
                        },
                    )
                )
            },
        )
    );
    let current_gem_platform = runtime_platform
        .as_ref()
        .and_then(platforms::RuntimePlatform::gem_platform);
    let mut gems = if manifests.len() == 1 {
        manifests.pop().unwrap()
    } else {
        gemfile::merge_entries(manifests.into_iter().flatten())
    };
    let lockfile = locks
        .into_iter()
        .map(|(_, lock)| lock)
        .reduce(|mut merged, lock| {
            merged.merge(lock);
            merged
        })
        .unwrap_or_default();
    if !cli.quiet {
        eprintln!("Found {} gem(s) in Gemfile", gems.len());
    }
    let gem_names: Vec<_> = gems.iter().map(|g| g.name.clone()).collect();
    let config_evidence = timed!(
        "scan_rails_config",
        scan_rails_config(
            &scan_results,
            gem_names.iter().chain(lockfile.dependencies().keys()),
            adapter_overrides
        )
    );

    // Apply cache updates from the walk
    let mut file_cache = Arc::into_inner(file_cache).expect("all walker threads have joined");
    for update in cache_updates {
        file_cache.put(update);
    }

    // Synthesize active bundler groups when `Bundler.require(*Rails.groups)` (or equivalent)
    // is detected. See `synthesize_bundler_groups` for rationale.
    if scan_results.bundler_require_all {
        synthesize_bundler_groups(&gems, &cli.rails_env, &mut scan_results.bundler_groups);
    }

    // 2b+3. Script scanning || resolve require paths (concurrent)
    // Unrelated installed gems own nothing in a locked bundle.
    let bundled: Vec<&String> = if lockfile.dependencies().is_empty() {
        registry.names().collect()
    } else {
        lockfile.dependencies().keys().collect()
    };
    let namespace_claims = introspect::NamespaceClaims::build(&gem_names, bundled)
        .with_dependencies(&gem_names, lockfile.dependencies());
    let (script_refs, _) = timed!(
        "scripts+resolve",
        rayon::join(
            || {
                let mut refs: HashMap<String, HashSet<String>> = HashMap::new();
                for index in &indexes {
                    for (name, files) in scripts::resolve_commands(
                        &index.names,
                        &index.installed,
                        &scan_results.script_files,
                    ) {
                        refs.entry(name).or_default().extend(files);
                    }
                }
                refs
            },
            || {
                gems.par_iter_mut().for_each(|gem| {
                    let mut declared = std::mem::take(&mut gem.require_paths);
                    for index in indexes.iter().filter(|index| index.declares(gem)) {
                        for p in resolve_require_paths(gem, &index.installed, &namespace_claims) {
                            if !declared.contains(&p) {
                                declared.push(p);
                            }
                        }
                    }
                    if indexes.len() > 1 {
                        declared.sort();
                    }
                    gem.require_paths = declared;
                })
            },
        )
    );

    // 4. Collect independent evidence before lazy introspection.
    let detailed = baseline.is_none()
        && !cli.sarif
        && (cli.output == "json" || (cli.output == "text" && cli.verbose));
    let match_all = |gems: &[types::GemEntry]| {
        let mut results = timed!(
            "match_gem_usage",
            matcher::match_subset(
                gems,
                &(0..gems.len()).collect::<Vec<_>>(),
                &scan_results,
                detailed
            )
        );
        merge_config_evidence(&mut results, &config_evidence, &scan_results, detailed);
        merge_script_refs(&mut results, &script_refs, &scan_results, detailed);
        results
    };
    let mut results = match_all(&gems);

    // 5. Each gem is introspected once. A more specific vendor root can
    // displace a previous winner, which then needs its own lazy lookup.
    loop {
        let unresolved: Vec<usize> = gems
            .iter()
            .enumerate()
            .filter(|(_, gem)| {
                gem.module_names.is_empty()
                    && !results
                        .get(&gem.name)
                        .is_some_and(|r| r.status == GemStatus::Used)
            })
            .map(|(i, _)| i)
            .collect();

        if unresolved.is_empty() {
            break;
        }
        let mut roots_changed = false;
        timed!("lazy_introspect_modules", {
            let module_results: Vec<(usize, Vec<String>, Vec<String>)> = unresolved
                .par_iter()
                .map(|&i| {
                    let gem = &gems[i];
                    let mut modules = Vec::new();
                    let mut vendor_paths = Vec::new();
                    for index in indexes.iter().filter(|index| index.declares(gem)) {
                        modules.extend(resolve_module_names(
                            gem,
                            &index.installed,
                            &namespace_claims,
                        ));
                        if let Some(path) = index.vendor.get(&gem.name) {
                            if let Some(paths) = introspect::vendor_gem_require_paths(
                                path,
                                &gem.name,
                                &namespace_claims,
                            ) {
                                vendor_paths.extend(paths);
                            }
                        }
                    }
                    if indexes.len() > 1 {
                        modules.sort();
                        modules.dedup();
                        vendor_paths.sort();
                    }
                    (i, modules, vendor_paths)
                })
                .collect();
            for (i, modules, vendor_paths) in module_results {
                gems[i].module_names = modules;
                for path in vendor_paths {
                    if !gems[i].require_paths.contains(&path) {
                        gems[i].require_paths.push(path);
                        roots_changed = true;
                    }
                }
            }
        });
        if roots_changed {
            results = match_all(&gems);
            continue;
        }
        timed!("rematch_unresolved", {
            results.extend(matcher::match_subset(
                &gems,
                &unresolved,
                &scan_results,
                detailed,
            ));
        });
        break;
    }

    // 6. A dependency that only one gem brings in proves that gem is needed.
    timed!("match_dependencies", {
        let candidates = undeclared_dependencies(&results, &lockfile, &namespace_claims);
        let mut names: Vec<_> = candidates.iter().map(|(_, name)| name.clone()).collect();
        names.sort();
        names.dedup();
        if !names.is_empty() {
            let installed = registry.select_declared(&names, &lockfile, current_gem_platform);
            let mut entries = gems.clone();
            entries.par_extend(names.par_iter().map(|name| {
                let mut gem = types::GemEntry {
                    name: name.clone(),
                    ..types::GemEntry::default()
                };
                gem.require_paths = resolve_require_paths(&gem, &installed, &namespace_claims);
                let constants_count = candidates.iter().any(|(gem, dependency)| {
                    dependency == name && dependencies::is_related(gem, name)
                });
                if constants_count {
                    gem.module_names = resolve_module_names(&gem, &installed, &namespace_claims);
                }
                gem
            }));
            let indices: Vec<_> = (gems.len()..entries.len()).collect();
            let mut found = matcher::match_subset(&entries, &indices, &scan_results, true);
            merge_config_evidence(&mut found, &config_evidence, &scan_results, true);
            let commands =
                scripts::resolve_commands(&names, &installed, &scan_results.script_files);
            merge_script_refs(&mut found, &commands, &scan_results, true);
            for (gem, dependency) in &candidates {
                let result = results.get_mut(gem).expect("candidates come from results");
                credit_dependency(result, &found[dependency], &scan_results);
            }
        }
    });

    if !cli.quiet {
        eprintln!(
            "Scanned source tree ({} unique requires found)",
            scan_results.requires.len()
        );
    }

    // 7. Apply platform filter
    if let Some(runtime_platform) = runtime_platform.as_ref() {
        let current_platforms = runtime_platform.dsl_tokens();
        for result in results.values_mut() {
            if !result.gem.platforms.is_empty()
                && !result
                    .gem
                    .platforms
                    .iter()
                    .any(|p| current_platforms.contains(p.as_str()))
            {
                result.status = GemStatus::PlatformExcluded;
            }
        }
    }

    // 8. Apply ignore file (computed in concurrent init)
    for (name, result) in &mut results {
        if ignore_config.ignored.contains(name) {
            result.status = GemStatus::Ignored;
        }
    }
    if let Some(ref path) = ignore_config.path {
        if !cli.quiet {
            let ignored_count = results
                .values()
                .filter(|v| v.status == GemStatus::Ignored)
                .count();
            if ignored_count > 0 {
                eprintln!("Loaded {} ({} ignored)", path, ignored_count);
            }
        }
    }

    for result in results.values_mut() {
        result.files.sort();
        result.files.dedup();
        result.evidence.sort();
        result.evidence.dedup();
    }

    // Gemfile.lock transitive dep info (computed in concurrent init)

    if !cli.quiet {
        eprintln!();
    }

    // 9. Diff mode: compare and exit
    if let Some(ref baseline) = baseline {
        let report = diff::compute_diff(&results, baseline);
        match cli.output.as_str() {
            "json" => diff::print_diff_json(&report),
            "github" => diff::print_diff_github(&report, &results, &dir),
            _ => diff::print_diff_text(&report),
        }
        let new_unused_count = report.new_unused_count();
        // Save cache before exit
        timed!("cache_save", file_cache.save());
        let exit_code = match cli.fail_on.as_str() {
            "none" => 0,
            "new" => {
                if new_unused_count > 0 {
                    1
                } else {
                    0
                }
            }
            _ => {
                // "any"
                let total_unused = results
                    .values()
                    .filter(|r| matches!(r.status, GemStatus::Unused))
                    .count();
                if total_unused > 0 {
                    1
                } else {
                    0
                }
            }
        };
        std::process::exit(exit_code);
    }

    // 10. Output results
    let unused_count = if cli.sarif {
        timed!(
            "output_sarif",
            output::print_results_sarif(&results, &dir, lockfile.dependencies())
        )
    } else {
        timed!(
            "output",
            match cli.output.as_str() {
                "json" => output::print_results_json(&results, lockfile.dependencies()),
                "github" => output::print_results_github(&results, &dir, lockfile.dependencies()),
                _ => output::print_results_text(&results, cli.verbose, lockfile.dependencies(),),
            }
        )
    };

    // Save cache
    timed!("cache_save", file_cache.save());

    let exit_code = match cli.fail_on.as_str() {
        "none" => 0,
        "any" if unused_count > 0 => 1,
        "any" => 0,
        // "new" only meaningful in diff mode (warned above); non-diff treats as none
        _ => 0,
    };
    std::process::exit(exit_code);
}

/// Keep the declarations that apply to the current platform. A gem is only
/// reported as platform-excluded when no Gemfile declares it for this one.
fn drop_other_platforms(manifests: &mut [Vec<types::GemEntry>], tokens: &HashSet<String>) {
    for gem in manifests.iter_mut().flatten() {
        gem.retain_declarations_for_platform(tokens);
    }
    if manifests.len() > 1 {
        let active = |gem: &types::GemEntry| {
            gem.platforms.is_empty() || gem.platforms.iter().any(|p| tokens.contains(p))
        };
        let active_names: HashSet<_> = manifests
            .iter()
            .flatten()
            .filter(|g| active(g))
            .map(|g| g.name.clone())
            .collect();
        for manifest in manifests {
            manifest.retain(|g| active(g) || !active_names.contains(&g.name));
        }
    }
}

/// Undeclared dependencies whose use proves that a gem without evidence of its
/// own is needed, as (gem, dependency).
fn undeclared_dependencies(
    results: &HashMap<String, types::GemResult>,
    lockfile: &lockfile::Lockfile,
    claims: &introspect::NamespaceClaims,
) -> Vec<(String, String)> {
    let needed = results
        .iter()
        .filter(|(_, result)| result.status != GemStatus::Unused)
        .map(|(name, _)| name.as_str());
    let declared = results.keys().map(String::as_str);
    let providers = dependencies::Providers::new(declared, needed, lockfile.dependencies());
    results
        .iter()
        .filter(|(_, result)| result.status != GemStatus::Used)
        .flat_map(|(gem, _)| {
            let dependencies = providers.only_through(gem, claims);
            dependencies
                .into_iter()
                .map(|name| (gem.clone(), name.to_string()))
        })
        .collect()
}

/// Turn the evidence for an undeclared dependency into evidence for the gem
/// that brings it in, except in files of the gem itself.
fn credit_dependency(
    result: &mut types::GemResult,
    dependency: &types::GemResult,
    scan_results: &types::ScanResults,
) {
    let related = dependencies::is_related(&result.gem.name, &dependency.gem.name);
    for evidence in &dependency.evidence {
        let Some(file) = evidence.file() else {
            continue;
        };
        let counts = related || !matches!(evidence, types::Evidence::Module { .. });
        if counts && !scan_results.file_is_owned_by(file, &result.gem.name) {
            result.status = GemStatus::Used;
            result.files.push(file.to_string());
            result.evidence.push(evidence.clone());
        }
    }
}

/// Merge evidence from Rails configuration into gem results.
fn merge_config_evidence(
    results: &mut HashMap<String, types::GemResult>,
    config_evidence: &[ConfigEvidence],
    scan_results: &types::ScanResults,
    detailed: bool,
) {
    for found in config_evidence {
        if scan_results.file_is_owned_by(&found.source, &found.gem) {
            continue;
        }
        if let Some(result) = results.get_mut(&found.gem) {
            result.status = GemStatus::Used;
            if !detailed {
                continue;
            }
            result.evidence.push(types::Evidence::DatabaseAdapter {
                adapter: found.adapter.clone(),
                kind: found.kind.to_string(),
                source: found.source.clone(),
            });
            result.files.push(found.source.clone());
        }
    }
}

/// Merge script/CI evidence into gem results.
fn merge_script_refs(
    results: &mut HashMap<String, types::GemResult>,
    script_refs: &HashMap<String, HashSet<String>>,
    scan_results: &types::ScanResults,
    detailed: bool,
) {
    for (gem_name, files) in script_refs {
        if let Some(result) = results.get_mut(gem_name) {
            for f in files
                .iter()
                .filter(|f| !scan_results.file_is_owned_by(f, gem_name))
            {
                result.status = GemStatus::Used;
                if !detailed {
                    break;
                }
                result.files.push(f.clone());
                result
                    .evidence
                    .push(types::Evidence::Script { file: f.clone() });
            }
        }
    }
}

/// Resolve require paths for a gem: union of the installed gem's require
/// names and the curated known table; heuristics only when neither applies.
fn resolve_require_paths(
    gem: &types::GemEntry,
    gem_index: &std::collections::HashMap<String, std::path::PathBuf>,
    claims: &introspect::NamespaceClaims,
) -> Vec<String> {
    let mut paths =
        introspect::discover_gem_require_paths(&gem.name, gem_index, claims).unwrap_or_default();
    let discovered = !paths.is_empty();

    // Known divergent gem→require mappings (gems where require path ≠ gem name)
    let known = known::require_paths_for(gem.name.as_str());
    if let Some(known) = known {
        for path in known {
            if !paths.iter().any(|p| p == path) {
                paths.push(path.to_string());
            }
        }
    }

    if !discovered && known.is_none() && gem.name.contains('-') {
        // Fallback heuristics. We deliberately do NOT add the bare first
        // segment (e.g. "aws" for "aws-sdk-s3"): it almost never is a real
        // require path and over-attributes usage to the gem family.
        paths.push(gem.name.replace('-', "/"));
        paths.push(gem.name.replace('-', "_"));
    }
    if !paths.contains(&gem.name) {
        paths.push(gem.name.clone());
    }
    paths.dedup();
    paths
}

/// Resolve module names for a gem: union of discovered names (from installed gem)
/// AND curated KNOWN_MODULE_NAMES AND PascalCase heuristics. Discovery alone can
/// miss canonical module names (e.g. discover picks up a generic helper module
/// instead of the gem's primary constant), so we always merge all sources.
fn resolve_module_names(
    gem: &types::GemEntry,
    gem_index: &std::collections::HashMap<String, std::path::PathBuf>,
    claims: &introspect::NamespaceClaims,
) -> Vec<String> {
    // `require: "stripe_mock"` names an entry point like the gem's own files do.
    let declared = gem.declarations.iter().flat_map(|gem| &gem.require_paths);
    let roots = gem.require_paths.iter().filter(|path| !path.contains('/'));
    let entry_points: Vec<&str> = declared.clone().chain(roots).map(String::as_str).collect();
    let mut names =
        introspect::discover_gem_module_names(&gem.name, &entry_points, gem_index, claims);
    names.extend(introspect::own_module_forms(&gem.name));
    let camelize = |path: &String| {
        let segments = path.split('/');
        let names = segments.map(|part| part.split(['-', '_']).map(capitalize).collect::<String>());
        names.collect::<Vec<_>>().join("::")
    };
    names.extend(
        declared
            .map(camelize)
            .filter(|name| !name.is_empty() && !claims.module_owned_by_other(name, &gem.name)),
    );
    if gem.name.contains('-') {
        let segments: Vec<String> = gem
            .name
            .split('-')
            .map(|p| p.split('_').map(capitalize).collect::<String>())
            .collect();

        // Proper-prefix variants from 2 segments (e.g. "Some::Unknown"). The
        // bare 1-segment prefix ("Aws") is never emitted, and a prefix is
        // dropped when it names another gem's namespace or a shared gem
        // family ("Google::Cloud" for google-cloud-*, "OpenTelemetry::
        // Instrumentation" for opentelemetry-instrumentation-*): code using
        // a sibling gem must not mark this one Used.
        let raw_segments: Vec<&str> = gem.name.split('-').collect();
        for i in 2..segments.len() {
            let prefix = segments[..i].join("::");
            let name_prefix = raw_segments[..i].join("-");
            if !claims.is_shared_name_prefix(&name_prefix, &gem.name)
                && !claims.module_owned_by_other(&prefix, &gem.name)
            {
                names.push(prefix);
            }
        }
    }
    if !gem.name.contains('-') && gem.name.matches('_').count() >= 2 {
        // Underscore compound prefixes ("foo_bar_baz" → "FooBar"), with the
        // same guard: "ActiveModel" for active_model_serializers belongs to
        // activemodel, "ActionPolicy" for action_policy_graphql to action_policy.
        let segments: Vec<&str> = gem.name.split('_').filter(|s| !s.is_empty()).collect();
        if segments.len() >= 3 {
            for i in 2..segments.len() {
                let prefix = segments[..i]
                    .iter()
                    .map(|s| capitalize(s))
                    .collect::<String>();
                let name_prefix = segments[..i].join("_");
                if prefix.len() >= 4
                    && !claims.is_shared_name_prefix(&name_prefix, &gem.name)
                    && !claims.module_owned_by_other(&prefix, &gem.name)
                {
                    names.push(prefix);
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(c) => c.to_uppercase().to_string() + chars.as_str(),
    }
}

fn scan_rails_config<'a>(
    scan: &types::ScanResults,
    gem_names: impl IntoIterator<Item = &'a String>,
    overrides: &adapters::AdapterOverrides,
) -> Vec<ConfigEvidence> {
    let mut found = scan_database_adapters(scan, overrides);
    found.extend(scan_cable_adapters(scan, overrides));
    found.extend(scan_storage_adapters(scan, overrides));
    found.extend(scan_rails_settings(scan, gem_names, overrides));
    found.extend(scan_implicit_drivers(scan));
    found
}

/// Every app's copy of a Rails YAML file as (path, content), e.g. the root
/// app's `config/database.yml` and `spec/dummy/config/database.yml`. The
/// `.erb` variant only counts where there is no plain file.
fn yaml_configs<'a>(scan: &'a types::ScanResults, name: &str) -> Vec<(&'a str, &'a str)> {
    let mut configs: Vec<_> = scan
        .config_files
        .iter()
        .filter(|(path, _)| match path.strip_suffix(".erb") {
            Some(plain) => plain.ends_with(name) && !scan.config_files.contains_key(plain),
            None => path.ends_with(name),
        })
        .map(|(path, content)| (path.as_str(), content.as_str()))
        .collect();
    configs.sort();
    configs
}

fn strip_erb_blocks(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(start_rel) = memchr::memmem::find(&bytes[i..], b"<%") {
            let start = i + start_rel;
            out.push_str(&input[i..start]);
            let body_start = start + 2;
            if let Some(end_rel) = memchr::memmem::find(&bytes[body_start..], b"%>") {
                let end = body_start + end_rel;
                for &b in &bytes[start..end + 2] {
                    if b == b'\n' {
                        out.push('\n');
                    } else {
                        out.push(' ');
                    }
                }
                i = end + 2;
            } else {
                for &b in &bytes[start..] {
                    if b == b'\n' {
                        out.push('\n');
                    } else {
                        out.push(' ');
                    }
                }
                break;
            }
        } else {
            out.push_str(&input[i..]);
            break;
        }
    }
    out
}

/// `adapter:` values in a Rails YAML file, including the literals of an ERB
/// expression: `<%= ENV.fetch("DB_ADAPTER", "postgresql") %>`.
fn yaml_adapters(raw: &str) -> Vec<String> {
    static ADAPTER_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?m)^[ \t]*adapter:[ \t]*(\S+)").unwrap()
    });
    static ERB_ADAPTER_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?m)^[ \t]*adapter:[ \t]*["']?<%=(.*?)%>"#).unwrap()
    });
    let content = strip_erb_blocks(raw);
    let mut adapters: Vec<String> = ADAPTER_RE
        .captures_iter(&content)
        .map(|value| value[1].trim_matches(['\'', '"']).to_string())
        .collect();
    for expression in ERB_ADAPTER_RE.captures_iter(raw) {
        let literals = adapters::string_literals(expression.get(1).unwrap().as_str());
        // Not the name of an environment variable.
        let literals = literals
            .into_iter()
            .filter(|literal| !literal.bytes().any(|b| b.is_ascii_uppercase()));
        adapters.extend(literals.map(str::to_string));
    }
    adapters
}

/// Scan config/database.yml files for adapters and database URLs.
fn scan_database_adapters(
    scan: &types::ScanResults,
    overrides: &adapters::AdapterOverrides,
) -> Vec<ConfigEvidence> {
    // Keep ERB so that a literal default can supply the scheme
    // (`ENV.fetch("DATABASE_URL", "postgres://…")`).
    static URL_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?m)^[ \t]*url:[ \t]*(.+?)[ \t]*$").unwrap()
    });
    let mut found = Vec::new();
    for (source, raw) in yaml_configs(scan, "config/database.yml") {
        let urls = URL_RE.captures_iter(raw);
        let urls = urls.filter_map(|url| adapters::database_url_adapter(&url[1]));
        for adapter in yaml_adapters(raw).into_iter().chain(urls) {
            for gem in adapters::database_gems(&adapter, overrides) {
                found.push(ConfigEvidence {
                    gem,
                    adapter: adapter.clone(),
                    kind: "database",
                    source: source.to_string(),
                });
            }
        }
    }
    found
}

/// Scan config/cable.yml files for Action Cable adapters.
fn scan_cable_adapters(
    scan: &types::ScanResults,
    overrides: &adapters::AdapterOverrides,
) -> Vec<ConfigEvidence> {
    let mut found = Vec::new();
    for (source, raw) in yaml_configs(scan, "config/cable.yml") {
        for adapter in yaml_adapters(raw) {
            if let Some(gem) = adapters::cable_gem(&adapter, overrides) {
                found.push(ConfigEvidence {
                    gem,
                    adapter,
                    kind: "cable",
                    source: source.to_string(),
                });
            }
        }
    }
    found
}

/// Scan config/storage.yml files for the services that settings and attachment
/// declarations select, or all of them when the setting is only known at run
/// time. Mirror services credit their backing adapters.
fn scan_storage_adapters(
    scan: &types::ScanResults,
    overrides: &adapters::AdapterOverrides,
) -> Vec<ConfigEvidence> {
    let configs = yaml_configs(scan, "config/storage.yml");
    let app_dir = |source: &str| source.rfind("config/storage.yml").unwrap_or(0);
    // A selection applies to the app that contains it. Code outside of every
    // app, such as a shared engine, can select a service of any of them.
    let app_of = |file: &str| {
        let apps = configs.iter().map(|(source, _)| &source[..app_dir(source)]);
        let own = apps.filter(|app| file.starts_with(app));
        own.max_by_key(|app| app.len())
    };
    let mut selections: Vec<(Option<&str>, &types::RailsFact)> = Vec::new();
    for (file, fact) in &scan.rails {
        if matches!(
            fact,
            types::RailsFact::StorageService(_) | types::RailsFact::DynamicStorageService
        ) {
            selections.push((app_of(&file.replace('\\', "/")), fact));
        }
    }

    let mut found = Vec::new();
    for &(source, raw) in &configs {
        let content = strip_erb_blocks(raw);
        let mut services = match serde_yaml::from_str::<serde_yaml::Value>(&content) {
            Ok(services) => services,
            Err(error) => {
                eprintln!("Warning: could not parse {source}: {error}");
                continue;
            }
        };
        if let Err(error) = services.apply_merge() {
            eprintln!("Warning: could not merge {source}: {error}");
            continue;
        }

        let mut pending: Vec<&str> = Vec::new();
        for (app, fact) in &selections {
            if app.is_some_and(|app| app != &source[..app_dir(source)]) {
                continue;
            }
            match fact {
                types::RailsFact::StorageService(name) => pending.push(name),
                _ => pending.extend(
                    services
                        .as_mapping()
                        .into_iter()
                        .flat_map(|services| services.keys())
                        .filter_map(serde_yaml::Value::as_str),
                ),
            }
        }
        let mut visited = HashSet::new();
        while let Some(name) = pending.pop() {
            if !visited.insert(name) {
                continue;
            }
            let Some(config) = services.get(name) else {
                continue;
            };
            let Some(service) = config.get("service").and_then(serde_yaml::Value::as_str) else {
                continue;
            };
            if let Some(gem) = adapters::storage_gem(service, overrides) {
                found.push(ConfigEvidence {
                    gem,
                    adapter: service.to_string(),
                    kind: "storage",
                    source: source.to_string(),
                });
            }
            if service == "Mirror" {
                if let Some(primary) = config.get("primary").and_then(serde_yaml::Value::as_str) {
                    pending.push(primary);
                }
                if let Some(mirrors) = config
                    .get("mirrors")
                    .and_then(serde_yaml::Value::as_sequence)
                {
                    pending.extend(mirrors.iter().filter_map(serde_yaml::Value::as_str));
                }
            }
        }
    }
    found
}

/// Settings in config/application.rb, environments and initializers that name a
/// gem: cache stores, mail delivery methods, queue adapters and `config.<gem>`.
fn scan_rails_settings<'a>(
    scan: &types::ScanResults,
    gem_names: impl IntoIterator<Item = &'a String>,
    overrides: &adapters::AdapterOverrides,
) -> Vec<ConfigEvidence> {
    use types::RailsFact::*;
    let mut gems_by_setting: HashMap<String, Vec<String>> = HashMap::new();
    for gem in gem_names {
        for setting in adapters::gem_settings(gem) {
            gems_by_setting
                .entry(setting)
                .or_default()
                .push(gem.clone());
        }
    }
    let named = |setting: &str| gems_by_setting.get(setting).cloned().unwrap_or_default();
    let mut found = Vec::new();
    for (file, fact) in &scan.rails {
        let (kind, adapter, gems) = match fact {
            CacheStore(store) => {
                let gem = adapters::cache_gem(store, overrides);
                ("cache", store.clone(), gem.into_iter().collect())
            }
            DeliveryMethod(method) => ("mailer", method.clone(), named(method)),
            QueueAdapter(adapter) => ("queue", adapter.clone(), named(adapter)),
            Namespace(name) => ("setting", format!("config.{name}"), named(name)),
            _ => continue,
        };
        for gem in gems {
            found.push(ConfigEvidence {
                gem,
                adapter: adapter.clone(),
                kind,
                source: file.replace('\\', "/"),
            });
        }
    }
    found
}

/// Gems that Rails and Capybara load for a constant of their own or for a
/// driver symbol (`driven_by :selenium`), so that nothing requires them.
fn scan_implicit_drivers(scan: &types::ScanResults) -> Vec<ConfigEvidence> {
    let mut found = Vec::new();
    for (constant, gem, kind) in [
        ("ActionDispatch::SystemTestCase", "capybara", "system_test"),
        (
            "Capybara::Selenium::Driver",
            "selenium-webdriver",
            "system_test",
        ),
        (
            "ActiveSupport::EventedFileUpdateChecker",
            "listen",
            "file_watcher",
        ),
    ] {
        for file in scan.modules.get(constant).into_iter().flatten() {
            found.push(ConfigEvidence {
                gem: gem.to_string(),
                adapter: constant.to_string(),
                kind,
                source: file.to_string(),
            });
        }
    }
    for (file, fact) in &scan.rails {
        let (gem, adapter) = match fact {
            types::RailsFact::BrowserSpec(reason) => ("capybara", reason),
            types::RailsFact::Driver(driver) => {
                let gem = match driver.as_str() {
                    d if d.starts_with("selenium") => "selenium-webdriver",
                    "cuprite" => "cuprite",
                    "apparition" => "apparition",
                    "poltergeist" => "poltergeist",
                    "webkit" => "capybara-webkit",
                    "playwright" => "capybara-playwright-driver",
                    _ => continue,
                };
                (gem, driver)
            }
            _ => continue,
        };
        found.push(ConfigEvidence {
            gem: gem.to_string(),
            adapter: adapter.clone(),
            kind: "system_test",
            source: file.clone(),
        });
    }
    found
}

/// `Rails.groups` always includes `default`, but its environment-specific
/// groups cannot be inferred safely without executing the application.
fn synthesize_bundler_groups(
    _gems: &[types::GemEntry],
    rails_envs: &[String],
    target: &mut HashSet<String>,
) {
    const CONDITION_PREFIX: &str = "__rails_group_condition__:";
    let conditions: Vec<String> = target
        .iter()
        .filter(|group| group.starts_with(CONDITION_PREFIX))
        .cloned()
        .collect();
    for condition in &conditions {
        target.remove(condition);
    }
    target.insert("default".to_string());
    for env in rails_envs
        .iter()
        .map(|env| env.trim())
        .filter(|env| !env.is_empty())
    {
        target.insert(env.to_string());
        for condition in &conditions {
            let Some((group, environments)) = condition
                .trim_start_matches(CONDITION_PREFIX)
                .split_once(':')
            else {
                continue;
            };
            if environments.split(',').any(|candidate| candidate == env) {
                target.insert(group.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gem(name: &str, groups: &[&str]) -> types::GemEntry {
        types::GemEntry {
            name: name.to_string(),
            groups: groups.iter().map(|s| s.to_string()).collect(),
            platforms: vec![],
            require_paths: vec![],
            module_names: vec![],
            require_false: false,
            source: None,
            declarations: vec![],
        }
    }

    #[test]
    fn synthesize_bundler_groups_does_not_assume_environment_groups() {
        let gems = vec![
            gem("rails", &[]),
            gem("rspec-rails", &["test"]),
            gem("pry", &["development", "test"]),
            gem("newrelic", &["production", "staging"]),
        ];
        let mut groups = HashSet::new();
        synthesize_bundler_groups(&gems, &[], &mut groups);
        assert!(groups.contains("default"));
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn synthesize_bundler_groups_always_includes_default() {
        let gems = vec![gem("rails", &[])];
        let mut groups = HashSet::new();
        synthesize_bundler_groups(&gems, &[], &mut groups);
        assert!(groups.contains("default"));
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn synthesize_bundler_groups_ignores_declared_groups() {
        let gems = vec![
            gem("a", &["test"]),
            gem("b", &["test"]),
            gem("c", &["test", "development"]),
        ];
        let mut groups = HashSet::new();
        synthesize_bundler_groups(&gems, &[], &mut groups);
        assert_eq!(groups, HashSet::from(["default".to_string()]));
    }

    #[test]
    fn synthesize_bundler_groups_includes_explicit_rails_environment() {
        let gems = vec![gem("rails", &[])];
        let mut groups = HashSet::new();
        synthesize_bundler_groups(&gems, &["test".to_string()], &mut groups);
        assert_eq!(
            groups,
            HashSet::from(["default".to_string(), "test".to_string()])
        );
    }

    #[test]
    fn synthesize_bundler_groups_resolves_conditional_group() {
        let gems = vec![gem("rails", &[])];
        let mut groups = HashSet::from([String::from(
            "__rails_group_condition__:assets:development,test",
        )]);
        synthesize_bundler_groups(&gems, &["development".to_string()], &mut groups);
        assert_eq!(
            groups,
            HashSet::from([
                "default".to_string(),
                "development".to_string(),
                "assets".to_string()
            ])
        );
    }

    fn claims_for(
        g: &types::GemEntry,
        idx: &std::collections::HashMap<String, std::path::PathBuf>,
    ) -> introspect::NamespaceClaims {
        introspect::NamespaceClaims::build(std::slice::from_ref(&g.name), idx.keys())
    }

    #[test]
    fn synthesize_bundler_groups_accepts_multiple_environments() {
        let gems = vec![gem("rails", &[])];
        let mut groups = HashSet::from([String::from("__rails_group_condition__:assets:test")]);
        synthesize_bundler_groups(
            &gems,
            &["development".to_string(), "test".to_string()],
            &mut groups,
        );
        assert_eq!(
            groups,
            HashSet::from([
                "default".to_string(),
                "development".to_string(),
                "test".to_string(),
                "assets".to_string()
            ])
        );
    }

    #[test]
    fn rails_env_flag_is_comma_separated_and_repeatable() {
        let cli = Cli::try_parse_from([
            "unused-gems",
            "--rails-env",
            "development,test",
            "--rails-env",
            "staging",
        ])
        .unwrap();
        assert_eq!(cli.rails_env, ["development", "test", "staging"]);
    }

    #[test]
    fn resolve_require_paths_drops_bare_first_segment_for_hyphenated() {
        // aws-sdk-s3: must NOT include bare "aws" as a require path
        let g = gem("some-unknown-vendor-pkg", &[]);
        let idx = std::collections::HashMap::new();
        let paths = resolve_require_paths(&g, &idx, &claims_for(&g, &idx));
        assert!(
            !paths.iter().any(|p| p == "some"),
            "bare first segment 'some' should not be emitted; got {:?}",
            paths
        );
        // Should still emit the full slashed form and the original name
        assert!(paths.iter().any(|p| p == "some/unknown/vendor/pkg"));
        assert!(paths.iter().any(|p| p == "some-unknown-vendor-pkg"));
    }

    #[test]
    fn resolve_module_names_drops_bare_one_segment_prefix_for_hyphenated() {
        // For an unknown gem like "some-unknown-vendor-pkg", we should NOT emit
        // the bare 1-segment prefix "Some" alone; it over-attributes.
        let g = gem("some-unknown-vendor-pkg", &[]);
        let idx = std::collections::HashMap::new();
        let names = resolve_module_names(&g, &idx, &claims_for(&g, &idx));
        assert!(
            !names.iter().any(|n| n == "Some"),
            "bare 1-segment prefix 'Some' should not be emitted; got {:?}",
            names
        );
        // 2-segment prefix should still appear
        assert!(names.iter().any(|n| n == "Some::Unknown"));
        // Full namespace and full pascal should still appear
        assert!(names.iter().any(|n| n == "Some::Unknown::Vendor::Pkg"));
    }

    #[test]
    fn resolve_module_names_unions_known_with_pascal_heuristic() {
        // A gem present in KNOWN_MODULE_NAMES (e.g. "graphql" → "GraphQL") should
        // emit BOTH the curated name AND the heuristic PascalCase form.
        let g = gem("graphql", &[]);
        let idx = std::collections::HashMap::new();
        let names = resolve_module_names(&g, &idx, &claims_for(&g, &idx));
        assert!(names.iter().any(|n| n == "GraphQL"));
        assert!(names.iter().any(|n| n == "Graphql"));
    }

    #[test]
    fn resolve_module_names_avoids_shared_extension_root() {
        let g = gem("graphql-batch", &[]);
        let idx = std::collections::HashMap::new();
        let names = resolve_module_names(&g, &idx, &claims_for(&g, &idx));
        assert!(names.iter().any(|n| n == "GraphQL::Batch"));
        assert!(!names.iter().any(|n| n == "GraphQL"));
    }

    #[test]
    fn resolve_module_names_drops_compound_prefixes_owned_by_other_gems() {
        // `ActiveModel` belongs to activemodel, not active_model_serializers.
        let g = gem("active_model_serializers", &[]);
        let idx = std::collections::HashMap::new();
        let names = resolve_module_names(&g, &idx, &claims_for(&g, &idx));
        assert!(!names.iter().any(|n| n == "ActiveModel"));
        assert!(names.iter().any(|n| n == "ActiveModelSerializers"));
        assert!(names.iter().any(|n| n == "ActiveModel::Serializer"));
        assert!(!names.iter().any(|n| n == "Active"));

        // Unclaimed compound prefixes are still emitted.
        let g = gem("acme_widget_tools", &[]);
        let names = resolve_module_names(&g, &idx, &claims_for(&g, &idx));
        assert!(names.iter().any(|n| n == "AcmeWidget"));
    }

    fn module_names_with_gemfile(name: &str, gemfile: &[&str]) -> Vec<String> {
        let g = gem(name, &[]);
        let idx = std::collections::HashMap::new();
        let gemfile: Vec<String> = gemfile.iter().map(|s| s.to_string()).collect();
        let claims = introspect::NamespaceClaims::build(&gemfile, idx.keys());
        resolve_module_names(&g, &idx, &claims)
    }

    #[test]
    fn resolve_module_names_skips_shared_family_and_foreign_prefixes() {
        let has = |names: &[String], n: &str| names.iter().any(|x| x.eq_ignore_ascii_case(n));
        let names = module_names_with_gemfile(
            "google-cloud-storage",
            &["google-cloud-storage", "google-cloud-pubsub"],
        );
        assert!(!has(&names, "Google::Cloud"), "{names:?}");
        assert!(has(&names, "Google::Cloud::Storage"));

        let names = module_names_with_gemfile(
            "opentelemetry-instrumentation-pg",
            &[
                "opentelemetry-instrumentation-pg",
                "opentelemetry-instrumentation-redis",
            ],
        );
        assert!(!has(&names, "OpenTelemetry::Instrumentation"), "{names:?}");
        assert!(has(&names, "OpenTelemetry::Instrumentation::Pg"));

        let names = module_names_with_gemfile(
            "active_storage_validations",
            &["active_storage_validations"],
        );
        assert!(!has(&names, "ActiveStorage"), "{names:?}");
        let names = module_names_with_gemfile("action_policy_graphql", &["action_policy_graphql"]);
        assert!(!has(&names, "ActionPolicy"), "{names:?}");

        for (gem_name, foreign) in [
            ("sidekiq-cron", "Sidekiq"),
            ("tzinfo-data", "TZInfo"),
            ("pry-byebug", "Byebug"),
        ] {
            let names = module_names_with_gemfile(gem_name, &[gem_name]);
            assert!(!has(&names, foreign), "{gem_name}: {names:?}");
        }
    }

    #[test]
    fn resolve_require_paths_merges_known_paths_with_installed_discovery() {
        let tmp = tempfile::tempdir().unwrap();
        let gem_dir = tmp.path().join("gems").join("rubyzip-3.0.0");
        std::fs::create_dir_all(gem_dir.join("lib")).unwrap();
        std::fs::write(gem_dir.join("lib").join("rubyzip.rb"), "").unwrap();
        let idx = std::collections::HashMap::from([("rubyzip".to_string(), gem_dir)]);
        let g = gem("rubyzip", &[]);
        let paths = resolve_require_paths(&g, &idx, &claims_for(&g, &idx));
        assert!(paths.iter().any(|p| p == "zip"), "{paths:?}");
        assert!(paths.iter().any(|p| p == "rubyzip"));
    }

    #[test]
    fn resolve_require_paths_knows_rails_framework_gems() {
        let idx = std::collections::HashMap::new();
        for (name, expected) in [
            ("activesupport", "active_support"),
            ("activerecord", "active_record"),
            ("actionpack", "action_dispatch"),
            ("actionview", "action_view"),
            ("railties", "rails"),
            ("concurrent-ruby", "concurrent"),
        ] {
            let g = gem(name, &[]);
            let paths = resolve_require_paths(&g, &idx, &claims_for(&g, &idx));
            assert!(paths.iter().any(|p| p == expected), "{name}: {paths:?}");
        }
        let g = gem("ruby-progressbar", &[]);
        let paths = resolve_require_paths(&g, &idx, &claims_for(&g, &idx));
        assert!(!paths.iter().any(|p| p == "progressbar"), "{paths:?}");
    }

    #[test]
    fn scan_database_adapters_reads_yml_erb_when_yml_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let mut f = std::fs::File::create(cfg.join("database.yml.erb")).unwrap();
        writeln!(f, "default: &default").unwrap();
        writeln!(f, "  adapter: postgresql").unwrap();
        writeln!(f, "  host: <%= ENV['DB_HOST'] %>").unwrap();
        drop(f);

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert_eq!(adapters.get("pg").map(|s| s.as_str()), Some("postgresql"));
    }

    #[test]
    fn scan_database_adapters_strips_dynamic_erb_values() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("database.yml.erb"),
            "default:\n  adapter: <%= ENV['DB_ADAPTER'] %>\n  replica_adapter: postgresql\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert!(!adapters.contains_key("<%="));
        assert!(adapters.is_empty());
    }

    #[test]
    fn scan_database_adapters_maps_third_party_adapters_and_urls() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("database.yml"),
            "default:\n  adapter: postgis\nother:\n  adapter: sqlserver\ndev:\n  url: mysql2://localhost/app\nt:\n  adapter: \"trilogy\" # comment\nprod:\n  url: <%= ENV.fetch(\"DATABASE_URL\", \"sqlite3:db/prod.sqlite3\") %>\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        for (gem, adapter) in [
            ("activerecord-postgis-adapter", "postgis"),
            ("pg", "postgis"),
            ("activerecord-sqlserver-adapter", "sqlserver"),
            ("tiny_tds", "sqlserver"),
            ("mysql2", "mysql2"),
            ("trilogy", "trilogy"),
            ("sqlite3", "sqlite3"),
        ] {
            assert_eq!(
                adapters.get(gem).map(String::as_str),
                Some(adapter),
                "{gem}"
            );
        }
        assert!(!adapters.contains_key("postgis"));
        assert!(!adapters.contains_key("sqlserver"));
    }

    #[test]
    fn scan_cable_adapters_skips_builtin_adapters() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("cable.yml"),
            "development:\n  adapter: async\ntest:\n  adapter: test\nproduction:\n  adapter: redis\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert_eq!(adapters.len(), 1);
        assert_eq!(adapters.get("redis").map(String::as_str), Some("redis"));
    }

    #[test]
    fn strip_erb_blocks_preserves_static_yaml_lines() {
        let stripped =
            strip_erb_blocks("<% if ENV['DATABASE_URL'] %>\n  adapter: postgresql\n<% end %>\n");
        assert!(stripped.contains("  adapter: postgresql"));
        assert!(!stripped.contains("<%"));
        assert!(!stripped.contains("%>"));
    }

    #[test]
    fn scan_cable_adapters_reads_yml_erb() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("cable.yml.erb"),
            "production:\n  adapter: redis\n  url: <%= ENV['REDIS_URL'] %>\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert_eq!(adapters.get("redis").map(|s| s.as_str()), Some("redis"));
    }

    #[test]
    fn scan_storage_adapters_reads_yml_erb() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("storage.yml.erb"),
            "amazon:\n  service: S3\n  bucket: <%= ENV['BUCKET'] %>\n",
        )
        .unwrap();
        let envs = cfg.join("environments");
        std::fs::create_dir_all(&envs).unwrap();
        std::fs::write(
            envs.join("production.rb"),
            "config.active_storage.service = :amazon\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert_eq!(adapters.get("aws-sdk-s3").map(|s| s.as_str()), Some("S3"));
    }

    #[test]
    fn scan_storage_adapters_decodes_comments_aliases_and_merges() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("storage.yml"),
            r#"defaults: &defaults
  service: &s3 S3 # production
amazon:
  <<: *defaults
alias:
  service: *s3
direct:
  service: S3 # production
"quoted": {service: "GCS"} # inline mapping
unused: {service: AzureStorage}
"#,
        )
        .unwrap();
        for name in ["amazon", "alias", "direct", "quoted"] {
            std::fs::write(
                cfg.join("application.rb"),
                format!("config.active_storage.service = :{name}\n"),
            )
            .unwrap();
            let adapters = rails_config_gems(tmp.path(), &[]);
            let (gem, service) = if name == "quoted" {
                ("google-cloud-storage", "GCS")
            } else {
                ("aws-sdk-s3", "S3")
            };
            assert_eq!(adapters.len(), 1, "{adapters:?}");
            assert_eq!(adapters.get(gem).map(String::as_str), Some(service));
        }
    }

    #[test]
    fn scan_storage_adapters_resolves_nested_mirrors_and_cycles() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("storage.yml"),
            r#"mirror:
  service: Mirror
  primary: nested
  mirrors: [google, missing, mirror]
nested:
  service: Mirror
  primary: amazon
  mirrors: [mirror, local]
amazon: {service: S3}
google: {service: GCS}
local: {service: Disk}
unused: {service: AzureStorage}
"#,
        )
        .unwrap();
        std::fs::write(
            cfg.join("application.rb"),
            "config.active_storage.service = :mirror\n",
        )
        .unwrap();
        let adapters = rails_config_gems(tmp.path(), &[]);
        assert_eq!(adapters.len(), 2, "{adapters:?}");
        assert_eq!(adapters.get("aws-sdk-s3").map(String::as_str), Some("S3"));
        assert_eq!(
            adapters.get("google-cloud-storage").map(String::as_str),
            Some("GCS")
        );

        std::fs::remove_file(cfg.join("application.rb")).unwrap();
        let models = tmp.path().join("app/models");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(
            models.join("user.rb"),
            "has_one_attached :avatar, service: :mirror\n",
        )
        .unwrap();
        assert_eq!(rails_config_gems(tmp.path(), &[]), adapters);
    }

    #[test]
    fn scan_storage_adapters_ignores_inactive_ruby_selections() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config/environments");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            tmp.path().join("config/storage.yml"),
            "amazon: {service: S3}\nlocal: {service: Disk}\n",
        )
        .unwrap();
        std::fs::write(
            cfg.join("production.rb"),
            r##"# config.active_storage.service = :amazon
text = <<~DOC
config.active_storage.service = :amazon
DOC
text = "
config.active_storage.service = :amazon
"
text = %q{
config.active_storage.service = :amazon
}
pattern = /
config.active_storage.service = :amazon
/
=begin
config.active_storage.service = :amazon
=end
config.active_storage.service = :local # config.active_storage.service = :amazon
__END__
config.active_storage.service = :amazon
"##,
        )
        .unwrap();
        assert!(rails_config_gems(tmp.path(), &[]).is_empty());
    }

    #[test]
    fn scan_storage_adapters_skips_invalid_yaml() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("config")).unwrap();
        std::fs::write(tmp.path().join("config/storage.yml"), "amazon: [\n").unwrap();
        std::fs::write(
            tmp.path().join("config/application.rb"),
            "config.active_storage.service = :amazon\n",
        )
        .unwrap();
        assert!(rails_config_gems(tmp.path(), &[]).is_empty());
    }

    fn walk(dir: &Path) -> types::ScanResults {
        let cache = Arc::new(cache::FileCache::disabled());
        scanner::scan_source_tree(dir, &scanner::default_skip_dirs(), cache).0
    }

    /// Gem → adapter for everything Rails configuration loads, given a Gemfile.
    fn rails_config_gems(dir: &Path, gemfile: &[&str]) -> HashMap<String, String> {
        let gems: Vec<_> = gemfile.iter().map(|name| name.to_string()).collect();
        let found = scan_rails_config(&walk(dir), &gems, &adapters::AdapterOverrides::default());
        found.into_iter().map(|e| (e.gem, e.adapter)).collect()
    }

    #[test]
    fn scan_storage_adapters_includes_attachment_service() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        let models = tmp.path().join("app").join("models");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(
            cfg.join("storage.yml"),
            "local:\n  service: Disk\namazon:\n  service: S3\n",
        )
        .unwrap();
        std::fs::write(
            models.join("user.rb"),
            "class User\n  has_one_attached :avatar, service: :amazon\nend\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert_eq!(adapters.get("aws-sdk-s3").map(String::as_str), Some("S3"));
    }

    #[test]
    fn scan_storage_adapters_includes_dynamic_attachment_services() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        let models = tmp.path().join("app").join("models");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(
            cfg.join("storage.yml"),
            "europe:\n  service: S3\nusa:\n  service: GCS\n",
        )
        .unwrap();
        std::fs::write(
            models.join("user.rb"),
            "class User\n  has_one_attached :avatar,\n    service: ->(user) { user.eu? ? :europe : :usa }\nend\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert_eq!(adapters.get("aws-sdk-s3").map(String::as_str), Some("S3"));
        assert_eq!(
            adapters.get("google-cloud-storage").map(String::as_str),
            Some("GCS")
        );
    }

    #[test]
    fn scan_storage_adapters_ignores_commented_and_string_attachments() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        let models = tmp.path().join("app").join("models");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(
            cfg.join("storage.yml"),
            "amazon:\n  service: S3\ngoogle:\n  service: GCS\n",
        )
        .unwrap();
        std::fs::write(
            models.join("user.rb"),
            "class User\n  # has_one_attached :avatar, service: :amazon\n  DOC = \"has_many_attached :files, service: :google\"\nend\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert!(adapters.is_empty(), "{adapters:?}");
    }

    #[test]
    fn scan_cache_config_ignores_commented_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config").join("environments");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("production.rb"),
            "# config.cache_store = :mem_cache_store\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        assert!(!adapters.contains_key("dalli"));
    }

    /// Writes `files` and returns (gem, adapter, kind, source), sorted.
    fn rails_config_evidence(
        files: &[(&str, &str)],
        gemfile: &[&str],
    ) -> Vec<(String, String, String, String)> {
        let tmp = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let gems: Vec<_> = gemfile.iter().map(|name| name.to_string()).collect();
        let overrides = adapters::AdapterOverrides::default();
        let mut found: Vec<_> = scan_rails_config(&walk(tmp.path()), &gems, &overrides)
            .into_iter()
            .map(|e| {
                let source = e.source.replace('\\', "/");
                (e.gem, e.adapter, e.kind.to_string(), source)
            })
            .collect();
        found.sort();
        found.dedup();
        found
    }

    fn assert_evidence(
        files: &[(&str, &str)],
        gemfile: &[&str],
        expected: &[(&str, &str, &str, &str)],
    ) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(a, b, c, d)| (a.to_string(), b.to_string(), c.to_string(), d.to_string()))
            .collect();
        assert_eq!(rails_config_evidence(files, gemfile), expected);
    }

    #[test]
    fn scan_rails_config_records_every_source_file() {
        let production = "config/environments/production.rb";
        assert_evidence(
            &[
                (
                    production,
                    "config.cache_store = :redis_cache_store\nconfig.cache_store = :memory_store\n",
                ),
                (
                    "config/environments/staging.rb",
                    "config.cache_store = ENV['CACHE'] ? [:redis_cache_store, {}] : :null_store\n",
                ),
            ],
            &[],
            &[
                ("redis", "redis_cache_store", "cache", production),
                (
                    "redis",
                    "redis_cache_store",
                    "cache",
                    "config/environments/staging.rb",
                ),
            ],
        );
    }

    #[test]
    fn scan_rails_config_credits_implicitly_loaded_gems() {
        let test_case = "test/application_system_test_case.rb";
        let development = "config/environments/development.rb";
        assert_evidence(
            &[
                (
                    test_case,
                    "class ApplicationSystemTestCase < ActionDispatch::SystemTestCase\n  driven_by :selenium, using: :headless_chrome\nend\n",
                ),
                (
                    "spec/support/capybara.rb",
                    "Capybara.register_driver(:chrome) { |app| Capybara::Selenium::Driver.new(app) }\n",
                ),
                (
                    "spec/support/system.rb",
                    "RSpec.configure do |config|\n  config.before(:each, type: :system) do\n    driven_by :cuprite\n  end\nend\n",
                ),
                ("spec/features/login_spec.rb", "RSpec.describe('Login') {}\n"),
                ("app/message.rb", "Message.create(type: :system)\n"),
                (
                    development,
                    "Rails.application.configure do\n  config.file_watcher = ActiveSupport::EventedFileUpdateChecker\n  config.action_mailer.delivery_method = :letter_opener\n  config.active_job.queue_adapter = :async\n  config.web_console.permissions = '10.0.0.0/8'\nend\n",
                ),
            ],
            &["letter_opener", "async", "web-console", "lograge"],
            &[
                (
                    "capybara",
                    "ActionDispatch::SystemTestCase",
                    "system_test",
                    test_case,
                ),
                (
                    "capybara",
                    "spec/features",
                    "system_test",
                    "spec/features/login_spec.rb",
                ),
                (
                    "capybara",
                    "type: :system",
                    "system_test",
                    "spec/support/system.rb",
                ),
                (
                    "cuprite",
                    "cuprite",
                    "system_test",
                    "spec/support/system.rb",
                ),
                ("letter_opener", "letter_opener", "mailer", development),
                (
                    "listen",
                    "ActiveSupport::EventedFileUpdateChecker",
                    "file_watcher",
                    development,
                ),
                (
                    "selenium-webdriver",
                    "Capybara::Selenium::Driver",
                    "system_test",
                    "spec/support/capybara.rb",
                ),
                ("selenium-webdriver", "selenium", "system_test", test_case),
                ("web-console", "config.web_console", "setting", development),
            ],
        );
    }

    #[test]
    fn scan_rails_config_keeps_apps_apart() {
        let storage =
            "amazon: {service: S3}\nazure: {service: AzureStorage}\nlocal: {service: Disk}\n";
        let api = "apps/api/config/storage.yml";
        let web = "apps/web/config/storage.yml";
        assert_evidence(
            &[
                (api, storage),
                (web, storage),
                (
                    "apps/api/config/environments/production.rb",
                    "config.active_storage.service = ENV.fetch('STORAGE', 'local').to_sym\n",
                ),
                (
                    "apps/web/config/environments/production.rb",
                    "config.active_storage.service = :local\n",
                ),
                (
                    "apps/web/config/database.yml",
                    "production:\n  adapter: <%= ENV.fetch('DB_ADAPTER', 'postgresql') %>\n",
                ),
                (
                    "packages/media/photo.rb",
                    "has_one_attached :file, service: :amazon\n",
                ),
            ],
            &[],
            &[
                ("aws-sdk-s3", "S3", "storage", api),
                ("aws-sdk-s3", "S3", "storage", web),
                ("azure-storage-blob", "AzureStorage", "storage", api),
                (
                    "pg",
                    "postgresql",
                    "database",
                    "apps/web/config/database.yml",
                ),
            ],
        );
    }

    #[test]
    fn scan_database_adapters_prefers_yml_over_yml_erb() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("database.yml"), "default:\n  adapter: mysql2\n").unwrap();
        std::fs::write(
            cfg.join("database.yml.erb"),
            "default:\n  adapter: postgresql\n",
        )
        .unwrap();

        let adapters = rails_config_gems(tmp.path(), &[]);
        // .yml takes precedence
        assert_eq!(adapters.get("mysql2").map(|s| s.as_str()), Some("mysql2"));
        assert!(!adapters.contains_key("pg"));
    }

    #[test]
    fn derived_platform_set_does_not_include_invalid_os_tokens() {
        let platforms = platforms::derive_platform_tokens("ruby", "x86_64-linux", "3.4.0");
        assert!(!platforms.contains("darwin"));
        assert!(!platforms.contains("linux"));
        assert!(!platforms.contains("java"));
        assert!(
            platforms
                .iter()
                .filter(|platform| platform.starts_with("mri_"))
                .count()
                <= 1
        );
    }
}
