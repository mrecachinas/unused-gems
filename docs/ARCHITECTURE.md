# Architecture

This document explains how `unused-gems` decides whether a gem is used. For installation and everyday usage, see the [README](../README.md).

- [Pipeline](#pipeline)
- [Module map](#module-map)
- [Data model](#data-model)
- [How a gem gets its status](#how-a-gem-gets-its-status)
- [Gemfile semantics](#gemfile-semantics)
- [Finding installed gems](#finding-installed-gems)
- [Require paths and module names](#require-paths-and-module-names)
- [Source scanning](#source-scanning)
- [Script and CI detection](#script-and-ci-detection)
- [Rails configuration evidence](#rails-configuration-evidence)
- [Output and diff mode](#output-and-diff-mode)
- [Performance](#performance)
- [Testing](#testing)

## Pipeline

`main.rs` orchestrates one linear pipeline, using `rayon::join` to run independent stages concurrently. Expensive module-name discovery runs lazily, only for gems that the cheaper evidence did not resolve.

```mermaid
flowchart TD
    GF["Parse Gemfile(s)<br/><i>gemfile.rs</i>"] --> LK["Parse lockfile(s)<br/><i>lockfile.rs</i>"]
    LK --> J1{{"rayon::join"}}
    J1 --> PF["Resolve platform, drop<br/>other declarations<br/><i>platforms.rs</i>"]
    PF --> IDX["Find gem paths +<br/>build gem index<br/><i>introspect.rs</i>"]
    PF --> VC["Index vendor/cache<br/>.gem files"]
    J1 --> SCAN["Walk & scan source tree<br/><i>scanner.rs</i>"]
    SCAN --> CFG["Resolve Rails config<br/>(YAML adapters, storage services,<br/>settings, test drivers)"]
    IDX --> J2{{"rayon::join"}}
    SCAN --> J2
    J2 --> SCR["Resolve command words<br/><i>scripts.rs</i>"]
    J2 --> RP["Resolve require paths<br/>(parallel per gem)"]

    RP --> M1["Match requires<br/><i>matcher.rs</i>"]
    M1 --> MERGE["Merge config + script evidence"]
    CFG --> MERGE
    SCR --> MERGE

    MERGE --> LAZY{"Unresolved<br/>gems?"}
    LAZY -- yes --> MOD["Discover module names<br/>+ vendor/cache file listing"] --> ROOTS{"New require roots?"}
    ROOTS -- yes --> M1
    ROOTS -- no --> M2["Re-match unresolved"] --> DEPS["Credit gems for dependencies<br/>only they bring in<br/><i>dependencies.rs</i>"]
    LAZY -- no --> FIN
    DEPS --> FIN["Apply platform filter<br/>+ .unused_gems.yml ignores<br/><i>ignore.rs</i>"]
    FIN --> OUT{"--diff?"}
    OUT -- yes --> DIFF["Compare to baseline<br/><i>diff.rs</i>"]
    OUT -- no --> PRINT["text / json / github / SARIF<br/><i>output.rs</i>"]
```

Set `BENCH=1` to print the duration of every `timed!` stage.

## Module map

All modules live flat under `src/` and are function-based (no traits). They are exposed by the `unused_gems` library in `src/lib.rs`; `main.rs`, integration tests and benchmarks import that library instead of recompiling the modules.

| Module | Responsibility |
|---|---|
| `lib.rs` | Library root exporting every module below |
| `main.rs` | CLI (clap), pipeline orchestration, Rails config scanners, exit codes |
| `types.rs` | Shared types: `GemEntry`, `GemDeclaration`, `ScanResults`, `GemResult`, `Evidence` |
| `gemfile.rs` | Gemfile / `gems.rb` / gemspec parsing via the ruby-prism AST |
| `lockfile.rs` | `Gemfile.lock` / `gems.locked` parsing, locked versions, transitive dependency counts |
| `platforms.rs` | Bundler platform tokens, current runtime platform resolution and RubyGems' platform matching |
| `introspect.rs` | Locating installed gems, require paths, module names, namespace ownership, vendor/cache |
| `known.rs` | Curated require paths and module names for gems that heuristics get wrong; gems that Ruby ships |
| `dependencies.rs` | Which undeclared dependencies prove that a declared gem is needed |
| `scanner.rs` | Parallel directory walk and hand-rolled byte scanners for Ruby, ERB, Haml, Slim, YAML |
| `file_index.rs` | `FileIndex`: which files use a required path or constant |
| `cache.rs` | Bincode per-file scan cache (`.unused_gems_cache`) |
| `scripts.rs` | Gem executables in Rake, shell, Make, Docker, Procfile, CI YAML, Lefthook and mise tasks |
| `rails_config.rs` | Settings in `config/application.rb`, environments and initializers that name a gem |
| `adapters.rs` | Built-in and user-provided Rails adapter → gem mappings |
| `matcher.rs` | Turns scan results into evidence-backed `GemResult`s |
| `ignore.rs` | `.unused_gems.yml` loading |
| `output.rs` | Text, JSON, GitHub annotations and SARIF output |
| `diff.rs` | Baseline comparison |

```mermaid
flowchart LR
    main --> gemfile & lockfile & platforms & introspect & scanner & matcher & dependencies & ignore & output & diff
    lockfile --> gemfile & platforms
    introspect --> known & lockfile
    dependencies --> introspect & known
    scanner --> cache & scripts & rails_config & file_index
    scripts --> introspect & lockfile
    ignore --> adapters
    diff --> output
    output --> lockfile
```

Most modules also share `types`. `rails_config.rs` reads Ruby settings during the walk; `scan_rails_config` in `main.rs` combines them with the Rails YAML files and turns both into evidence with the mappings from `adapters.rs`.

## Data model

```mermaid
classDiagram
    class GemEntry {
        name
        declarations: Vec~GemDeclaration~
        groups
        platforms
        require_false
        source: Option~GemSource~
        require_paths
        module_names
    }
    class GemDeclaration {
        source
        require_paths
        groups
        platforms
        autorequire
        install_if: InstallCondition
        file
        line
    }
    class ScanResults {
        requires: FileIndex
        modules: FileIndex
        bundler_groups
        bundler_require_all
        script_files
        config_files
        rails: Vec~RailsFact~
    }
    class GemResult {
        status: GemStatus
        files
        evidence: Vec~Evidence~
    }
    class Evidence {
        <<enum>>
        Require(path, file)
        Module(name, file)
        Script(file)
        BundlerRequire
        DatabaseAdapter(adapter, kind, source)
    }
    GemEntry "1" *-- "many" GemDeclaration
    GemEntry --> GemResult : matcher
    ScanResults --> GemResult : matcher
    GemResult *-- Evidence
```

`groups`, `platforms` and `require_false` on `GemEntry` are aggregates; Bundler-related decisions are always made per declaration.

## How a gem gets its status

Evidence sources are tried roughly from cheapest to most expensive. If a cached gem adds a more specific require root, the matcher reassigns requires and reapplies independent script and adapter evidence. A gem that loses its only match then gets its own lazy lookup.

```mermaid
flowchart TD
    S([gem]) --> R{"require path<br/>found?"}
    R -- yes --> U[used]
    R -- no --> A{"Rails config or<br/>system-test driver?"}
    A -- yes --> U
    A -- no --> X{"executable run in<br/>script / CI?"}
    X -- yes --> U
    X -- no --> MN{"module name<br/>referenced?<br/>(lazy)"}
    MN -- yes --> U
    MN -- no --> DEP{"dependency only it<br/>brings in is used?"}
    DEP -- yes --> U
    DEP -- no --> BR{"auto-required by<br/>Bundler.require?"}
    BR -- yes --> B[bundler_required]
    BR -- no --> N[unused]

    U & B & N --> P{"declared only for<br/>other platforms?"}
    P -- yes --> PE[platform_excluded]
    P -- no --> I{"in ignore list?"}
    PE --> I
    I -- yes --> IG[ignored]
    I -- no --> F([final status])
```

### Bundler.require

`Bundler.require` accepts explicit symbol or string group names, including literal array splats and multiline calls. Statement modifiers and enclosing blocks (`Bundler.require if defined?(Bundler)`) are not arguments. Group names are not file requires. Calls inside a local path gem do not activate groups for the host application. When `Bundler.require(*Rails.groups)` is detected, only `:default` gems are considered auto-required unless `--rails-env` activates more groups. Dev/test-only gems with no direct reference are therefore reported as `unused` by default.

A gem is auto-required when **any** of its declarations:

1. is in an active group,
2. applies to the current platform, and
3. has autorequire enabled (`require: false`, `require: nil` and `require: []` disable it), and
4. has an `install_if` that is not statically false.

## Gemfile semantics

### Discovery and lockfiles

```mermaid
flowchart LR
    D[project dir] --> G1{Gemfile exists?}
    G1 -- yes --> GF[Gemfile] --> L1[Gemfile.lock]
    G1 -- no --> G2{gems.rb exists?}
    G2 -- yes --> GR[gems.rb] --> L2[gems.locked]
    G2 -- no --> E["exit 2<br/>(or 0 with --allow-missing-gemfile)"]
    X["--gemfile path/x.gemfile"] --> LX[path/x.gemfile.lock]
```

- An existing `Gemfile` wins over `gems.rb`, even if it is invalid.
- Every analyzed Gemfile (including `eval_gemfile` targets) must be a readable regular file with valid Ruby syntax, otherwise the run exits `2`. `--allow-missing-gemfile` does not suppress this.
- Lockfiles of Gemfiles that are not analyzed are ignored.
- A platform-specific locked gem is found with RubyGems' own matching rules, so a `java` gem counts as installed on `universal-java-21` and a `universal-darwin` gem on `arm64-darwin-25`.
- With repeated `--gemfile`, each manifest selects its own installed and cached artifacts from a shared directory listing. Their require paths, constants and executables contribute to one result per gem name. The source tree is scanned once.
- The directory of each analyzed Gemfile is a project, like the scan root: its `.bundle/config`, `vendor/cache`, CI files and `bin/`, `script/` and `scripts/` are used, and its `tmp/`, `log/`, `vendor/` and similar directories are skipped. Scripts of nested apps whose Gemfile isn't analyzed don't count.

### Declarations

- Every `gem` declaration is kept separately, as Bundler does with duplicates.
- Group and platform names may be symbols or strings; the options hash may be braced (`gem "x", ">= 0", { require: false }`). `groups:` beats `group:`, `platform:` beats `platforms:`.
- `install_if` (option or block) is evaluated when its condition is a literal such as `-> { false }`, `true` or `nil`. Statically false conditions are never `Bundler.require`d; anything else is treated as possibly true.

### Sources

A gem's source comes from `path:`, `git:`, the `github:`/`gitlab:`/`gist:`/`bitbucket:` shorthands, any custom `git_source(:name)`, or an enclosing `path`/`git`/`github` block. `source` blocks reset it and `eval_gemfile` inherits it. Path gems resolve to the directory itself or an immediate subdirectory holding `<name>.gemspec` (Bundler's `{,*,*/*}.gemspec` glob); `~` is expanded.

For path gems inside the scanned tree, files under the gem's own directory do not count as usage evidence for that gem, but still count for other dependencies. The project itself (a root `gemspec` or `path: '.'`) is exempt.

### `eval_gemfile`

- Evaluated inline, so gems appear in source order and inherit the enclosing `group`/`platforms`.
- Relative paths resolve against the declaring Gemfile. `File.expand_path`, `File.join`, `File.dirname`, `__FILE__` and `__dir__` are evaluated with Ruby semantics (e.g. `File.expand_path(p, __FILE__)` uses the Gemfile path itself as base; `File.join('a', '/b')` is `a/b`).
- A file evaluated more than once contributes declarations under each context, including via symlink or `..` aliases. Cycles are broken by tracking the active evaluation stack.
- Unsupported or unresolvable expressions produce a warning.

### `gemspec`

- Root gemspecs are parsed only for a bare `gemspec` directive; `path:` gemspecs are parsed from that directory. `name:` and `development_group:` are honored.
- Only the immediate directory is searched (`*.gemspec` plus a bare `.gemspec`). `name:` matches the parsed `spec.name`, not the file name. Selection is deterministic; zero candidates or several distinct `[name, version]` pairs produce a warning.
- Following Bundler ≥ 2.6, the gem itself is a `:default`, all-platform path source, and **development** dependencies go only into the development group — even inside a `group`/`platforms` block. Runtime dependencies are left to transitive resolution.
- An explicit Gemfile declaration always wins over a duplicate gemspec development dependency.

## Finding installed gems

`introspect::find_gem_paths` stops at the first layer that yields results:

```mermaid
flowchart TD
    A["BUNDLE_PATH from .bundle/config or environment<br/>(ruby/API of active Ruby, else newest)"] --> B
    B["GEM_PATH + GEM_HOME"] --> C
    C["Version-manager probes:<br/>rbenv · rvm · mise · asdf · chruby · ruby on PATH<br/>→ PREFIX/lib/ruby/gems/API + ~/.gem/ruby/API"] --> D
    D["ruby -e 'puts Gem.path'<br/>(run in project dir, last resort)"]
```

Starting Ruby takes longer than scanning most apps, so it is avoided where possible. When the Gemfile or lockfile depends on the platform, `platforms.rs` first looks for the `rbconfig.rb` of the `ruby` on `PATH`: `<prefix>/lib/ruby/3.4.0/x86_64-linux/` names both the version and the platform. rbenv, asdf and mise shims are resolved from their version files. Only other installs, such as JRuby and TruffleRuby, are asked by running them without RubyGems. All of this happens while the source tree is scanned.

Installed versions are ordered with `Gem::Version` semantics (prereleases first). Lockfile versions and git revisions **constrain** which installation is introspected: if the locked version is missing, a warning is printed once and the gem falls back to curated metadata, heuristics and matching `vendor/cache` artifacts — never another installed version or a stale checkout. Without a lockfile, registry gems use the newest installed version.

## Require paths and module names

### Require paths

```mermaid
flowchart TD
    G([gem]) --> I["1. Introspect installed gem<br/>(gemspec require_paths)"]
    G --> K["2. known::REQUIRE_PATHS"]
    I & K --> U{"anything<br/>found?"}
    U -- yes --> UN["union of 1 + 2"]
    U -- no --> H["3. Name heuristics<br/>(foo-bar → foo/bar, foo_bar)"]
    UN & H --> M["match against requires"]
    M -. still unresolved & not installed .-> V["4. Lazy: list files inside<br/>vendor/cache/*.gem (bounded)"]
```

Inside a gem's `lib/`, only these become require roots:

- `lib/*.rb` stems,
- folders named after the gem (including hyphen → slash, e.g. `rubocop/performance`),
- folders with their own `<folder>.rb` that no other Gemfile gem claims.

Other folders are **namespace extensions** whose files are listed individually. This is why `solid_cache`'s `lib/active_support/` never claims `require "active_support"`. A trailing `.rb` is optional for Ruby and YAML require entries. Ruby calls may be bare or use `self` or `Kernel` as the receiver. `plugin :solid_queue` in `config/puma.rb` counts as a require of `puma/plugin/solid_queue`, which is what Puma does with it. The most specific declared root wins: `rack/attack/configuration` credits `rack-attack`, not `rack`, when both are declared. The same rule applies to constant paths.

### Module names

Module names are the union of:

1. top-level declarations in the gem's entry points (parsed with ruby-prism): files named after the gem, its other `lib/*.rb` files such as rubyzip's `lib/zip.rb`, and the Gemfile's `require:` paths. A module that only holds other modules and spells the start of the gem's name (`module Google; module Cloud; …`) is a namespace the gem extends, so it is left out;
2. `known::MODULE_NAMES`;
3. names derived from the gem's name (`rack-attack` → `Rack::Attack`, `aws-sdk-sns` → `Aws::SNS`) and from a `require:` path (`stripe_mock` → `StripeMock`).

`NamespaceClaims` then removes constants owned by another gem (Gemfile, lockfile or known table; longest prefix wins) or shared by a family (e.g. `Google::Cloud`). Without a lockfile, installed gems take its place. Ruby core constants are never discovered as evidence.

### Undeclared dependencies

With only `sentry-rails` in the Gemfile, `Sentry.init` refers to `sentry-ruby`, which is in the bundle because of it. For gems that have no evidence of their own, `dependencies.rs` looks at each direct dependency in the lockfile that isn't declared. It is matched like any other gem, and its evidence counts for the declared gem unless something else explains it:

- another gem that is used, or loaded by `Bundler.require`, brings in the same dependency or another gem with the same constants. `ActionController::Base` says nothing about `responders`, because `rails` provides actionpack anyway;
- Ruby ships the dependency (`json`, `logger`);
- the evidence is a constant and the two gems' names have no distinctive word in common. `Parser` is more likely the app's own class than a sign that `rubocop` is used. Requires, commands and settings count regardless.

## Source scanning

### Walking

- Parallel walk via the `ignore` crate, with up to six workers unless `--jobs` says otherwise. Listing directories dominates warm runs, and more workers mostly wait for each other in the kernel. Generated sources are scanned even when gitignored.
- Symlinks are followed; loops are skipped.
- `vendor`, `tmp`, `log`, `coverage`, `pkg` and `doc` are skipped at the top of the scan root and of each analyzed Gemfile's directory; `.git`, `.bundle`, `node_modules` and `vendor/bundle` anywhere.
- `--skip-dirs` entries match directory names, or root-relative paths when they contain a separator (`app/legacy`). This includes Rails configuration. Unreadable sources are reported on stderr.
- Installed gems aren't application code: the walker skips each project's configured bundle path and any gem home inside the project (`GEM_HOME=.gems`, direnv's `.direnv/ruby`), recognized by its `gems/` and `specifications/` directories.
- Active Storage's upload directories (`storage/ab/`) are skipped in apps with a `config/storage.yml`. Extensionless files are opened to look for a Ruby shebang, except for digests, UUIDs and other storage keys.

### Byte scanners

Scanners use `memchr::memmem::Finder` (SIMD) and per-file dedup over borrowed `&[u8]` before touching shared maps. Heredoc terminators are indexed once per file on demand, with separate lookups for plain and indentation-tolerant delimiters. Prism disambiguates potential plain heredocs from appends to local variables. `source_kind` classifies files by extension or name, including plain Ruby templates (`*.axlsx`, `*.prawn`, `*.arb`) and DSL files such as `Dangerfile`, `Fastfile` and `.simplecov`.

Most YAML is data: translations, recorded responses, API specs. One search for the few words the scanner acts on (`YAML_TOKENS_RE`) settles most files. Files over 256 KiB are searched in pieces first and only loaded on a match.

What is ignored:

| File type | Filtered out |
|---|---|
| All | `#` comment lines |
| Ruby (incl. extensionless Ruby-shebang scripts) | `=begin`/`=end`, heredoc bodies, string/regex/percent-literal interiors (except `#{}`), `__END__` data, inline comments |
| Haml / Slim | Everything but attributes, `=` output, script lines (with `,`/`\` continuations) and `#{}` |
| RuboCop / Standard YAML | Parsed with serde_yaml for `require`, `plugins`, `inherit_gem`; line-based fallback for ERB configs |
| Other YAML | Everything but the items of `require:` and `plugins:` lists (e.g. Jekyll's `_config.yml`) |

### File cache

```mermaid
flowchart LR
    F[file] --> K{"timestamp + size<br/>match cache?"}
    K -- yes --> HIT["reuse cached facts"]
    K -- no --> SC["scan bytes"] --> UP["store entry"]
    HIT & UP --> R[ScanResults]
    UP --> SAVE["save: prune unvisited entries,<br/>write temp file + rename"]
```

Cache entries hold requires, constants, Bundler groups and Rails facts (settings, attachment services and test drivers). Each required path and constant is stored once, and entries refer to it by position; names that no entry uses any more are dropped on save. Validation uses change time and size on Unix, modification time, size and a content fingerprint elsewhere. Workers borrow immutable entries and mark visits with an atomic flag. Bump `CACHE_VERSION` in `cache.rs` whenever entry contents change. Collect new per-file facts in `scan_file_bytes_with` and expose them through `FileResult`/`ScanResults`. The walker also collects Rails YAML and script command words on each run; raw configuration and script bodies are not persisted in the cache.

## Script and CI detection

`scripts.rs` first decides what kind of script a file is, then reads commands the way that format writes them:

| Files | Where commands come from |
|---|---|
| `Makefile`, `Justfile` | Recipe lines, without their `@`, `-` and `+` markers |
| `Dockerfile*`, `Earthfile` | `RUN` (including `RUN <<EOF`), `CMD` and `ENTRYPOINT`, in shell or exec form |
| Docker Compose (`compose*.yml`, `docker-compose*.yml`) | `command:` and `entrypoint:`; a list is one argument vector |
| GitHub Actions, GitLab, CircleCI, Buildkite, Azure, Bitbucket, Drone, Travis, Taskfile, Lefthook | Values of `run:`, `script:`, `before_script:`, `command:`, `bash:` and similar keys at any depth. Files that aren't valid YAML are read line by line |
| `Rakefile`, `*.rake`, Ruby in `bin/` or `script/` | Strings and heredocs passed to `sh`, `system`, `exec` or backticks, plus strings that are a `bundle exec` command |
| `Jenkinsfile*` | `sh '…'` steps, including multi-line strings |
| `Procfile*`, `mise.toml` | Process and task commands |
| `bin/`, `script/`, `scripts/`, top-level `*.sh` | Every line of a shell script |

Files in `bin/`, `script/` and `scripts/` are classified by their shebang or extension from the first 512 bytes, so binaries, Python or Node scripts and data dumps are never loaded. Scripts over 8 MiB are skipped with a warning.

Only words in **command position** count, so `apt-get install redis`, `echo rubocop` and a step named `Run bundle exec rubocop` credit nothing. The parser joins continued lines, skips heredoc bodies unless a shell runs them, and follows `bundle exec`, `rdbg --`, `thrust` and `sh -c` / `bash -c` scripts. `bundle exec` also counts behind a wrapper whose own grammar is unknown (`docker compose run web bundle exec rspec`, `timeout 60 bundle exec …`, `ssh host "bundle exec …"`). Executables map to gems via installed gemspecs, a curated table and `-`/`_` normalisation.

A formatter class (`--format RspecJunitFormatter`) counts as a reference to that constant, and `--require` in `.rspec` as a require.

## Rails configuration evidence

Rails loads many gems because of a setting, without any require or constant. Configuration counts at any depth, like requires do, so monorepo apps and an engine's `spec/dummy` are covered. **Settings** below means Ruby code in `config/application.rb`, `config/environments/` and `config/initializers/`.

| Kind | Source | Notes |
|---|---|---|
| `database` | `config/database.yml(.erb)` | Built-in adapters incl. `postgis`, `sqlserver`, `oracle_enhanced`, `cockroachdb` (credit adapter gem **and** driver); `url:` schemes; literal defaults in ERB such as `ENV.fetch("DB_ADAPTER", "postgresql")`; unknown adapters fall back to `<adapter>` or `activerecord-<adapter>-adapter` |
| `cable` | `config/cable.yml(.erb)` | `async`/`inline`/`test` credit nothing |
| `storage` | `config/storage.yml(.erb)` | Services selected by `config.active_storage.service` or an attachment's `service:` option. A setting only known at run time (`ENV.fetch("SERVICE", "local").to_sym`) can select any service of that app, so all of them count. YAML aliases/merge keys supported; `Mirror` recursively credits `primary` and `mirrors`; `Disk`/`Mirror` credit nothing |
| `cache` | `config.cache_store` in settings | `memory_store`/`file_store`/`null_store` credit nothing |
| `mailer` | `delivery_method` in settings | The declared gem with that name: `:letter_opener`, `:postmark` (postmark-rails) |
| `queue` | `queue_adapter` in settings | Likewise: `:good_job`, `:sidekiq` |
| `setting` | `config.<name>.…` in settings | Namespaces that a gem's railtie adds: `config.lograge`, `config.web_console`, `config.factory_bot` (factory_bot_rails) |
| `file_watcher` | `ActiveSupport::EventedFileUpdateChecker` | Credits `listen` |
| `system_test` | Files referencing `ActionDispatch::SystemTestCase` or `Capybara`, and RSpec's `type: :system` or `type: :feature` (given, or implied by `spec/system/` and `spec/features/`) | `ActionDispatch::SystemTestCase` and those specs credit `capybara`; `driven_by :selenium`, `Capybara.default_driver`/`javascript_driver = :selenium_*`, `Capybara::Selenium::Driver`, `:cuprite`, … credit the driver gem |

Settings are read from the Prism AST. Conditional values (`ENV["S3"] ? :amazon : :local`) count for every branch, and `config` must be Rails' own: a block parameter, as in `Devise.setup do |config|`, isn't.

Custom mappings come from the `adapters:` section of `.unused_gems.yml`. In JSON this evidence has `"type": "database_adapter"` (kept for compatibility) plus `kind` and `source`.

## Output and diff mode

```mermaid
flowchart LR
    R[GemResults] --> T[text]
    R --> J[json]
    R --> GH["github<br/>::warning annotations"]
    R --> SA[SARIF]
    R --> D{"--diff baseline.json"}
    D --> DT["newly_unused · no_longer_unused ·<br/>status_changed · added · removed"]
```

GitHub annotations and SARIF point at the line that declares the gem. Their paths are relative to the repository root (the nearest directory with a `.git`), so scanning `services/api` annotates `services/api/Gemfile`. Paths in JSON evidence stay relative to the scanned directory.

JSON diff output has this shape:

```json
{
  "schema_version": "1",
  "diff": {
    "newly_unused": [],
    "no_longer_unused": [],
    "status_changed": [],
    "added": [],
    "removed": []
  },
  "new_unused_count": 0
}
```

`--fail-on new` only has an effect together with `--diff`; without it a warning is printed and the exit code is `0`.

## Error handling

There are no custom error types. Missing gems, bad caches and malformed config are reported with `eprintln!` and skipped. Only fatal input errors (bad arguments, invalid directory, missing/invalid Gemfile, invalid `--diff` baseline) and failed writes exit `2`. A closed pipe (`unused-gems -v | head`) ends the report quietly.

## Performance

- **ruby-prism** for exact Gemfile/gemspec ASTs.
- **SIMD byte scanners** (`memchr`) instead of regex in hot paths; allocation-free extension and comment checks.
- **rayon** for concurrent stages (`rayon::join`) and per-gem work (`par_iter`).
- **Lazy introspection**: module discovery and vendor/cache listing run only for still-unresolved gems.
- **Shared names and paths**: large projects reference the same constants hundreds of thousands of times. `FileIndex` and the cache hold each name and each path once as `Arc<str>`. Each worker fills its own index with FxHash; paths are only appended to lists, never hashed.
- **Output-aware matching**: JSON and verbose text collect full evidence. Other modes can stop at the first matching external reference. Every format writes through one stdout buffer, and JSON records borrow the results. Diff baselines skip evidence while deserializing.

The benchmark suite in `benches/` covers cold and warm end-to-end runs, source-tree scaling, comment/heredoc-heavy Ruby and gitignored generated sources:

```bash
cargo build --release
cargo bench -- --save-baseline main
cargo bench -- --baseline main   # after a change
```

The end-to-end benchmark runs the binary from `UNUSED_GEMS_BIN` when set; otherwise it looks in `$CARGO_TARGET_DIR/release` or `<manifest>/target/release`, with the platform's executable suffix. Set `UNUSED_GEMS_BIN` for other profiles, cross-compilation, or target directories configured only through Cargo config files.

For a paired comparison on macOS or Linux, save the original release binary **before** changing the code. Use Python 3.8+ and `/usr/bin/time` (GNU time on Linux):

```bash
cargo build --locked --release
cp target/release/unused-gems target/unused-gems-before
# Make the changes, then rebuild.
cargo build --locked --release
python3 benches/compare.py --runs 7 target/unused-gems-before target/release/unused-gems
```

The CSV reports median elapsed milliseconds (including process startup), peak resident memory in MiB, Gemfile parsing time and one workload-specific stage. Both binaries use the same generated files, their own default number of workers (`--jobs` sets one for both) and one untimed warm-up per workload. `text-cold` bypasses the application cache, not the OS filesystem cache. `cache-fill` starts with no cache file on every run. Warm cases prime a separate cache for each binary. Fixtures include 80,000 constant references, distinct Ruby append operands, a large JSON baseline, script-heavy directories, a 64 MiB binary in `bin/`, 70 MiB of recorded YAML with 400 translation files, 4,000 uploads without an extension, a platform-specific lockfile, shared require prefixes and two Gemfiles locking different versions of 100 gems.

### Reference comparison

Release builds on Apple Silicon macOS, seven measured runs per case, before (`61730a5`) and after the scanner and matching changes. These synthetic workloads isolate specific costs, not expected times for an arbitrary Rails project.

| Workload | Before (ms) | After (ms) | Before (MiB) | After (MiB) |
|---|---:|---:|---:|---:|
| 2,000 appends | 31.29 | 10.66 | 6.02 | 5.44 |
| 8,000 appends | 335.99 | 19.33 | 10.70 | 9.88 |
| Text, cache disabled | 66.99 | 43.19 | 37.59 | 15.83 |
| Text, cache fill | 67.40 | 48.55 | 45.34 | 21.75 |
| Text, warm | 54.57 | 22.90 | 45.09 | 21.84 |
| JSON, warm | 89.26 | 54.98 | 122.86 | 38.52 |
| Baseline diff | 25.00 | 19.62 | 39.14 | 14.81 |
| No matches, warm | 28.51 | 24.21 | 27.31 | 21.62 |
| Local path gem, warm | 46.20 | 28.56 | 28.25 | 21.09 |
| 32 MiB of scripts | 17.44 | 12.67 | 36.33 | 11.03 |
| 8,000 shared-prefix requires | 88.92 | 32.51 | 39.45 | 37.86 |
| Two Gemfiles, 100 gems each | 13.91 | 14.21 | 5.16 | 5.06 |

For the shared-prefix case, Gemfile parsing fell from 42.73 to 9.43 ms and matching from 25.79 to 4.15 ms. The monorepo case now resolves both locked versions instead of choosing one; the measured wall-time difference was 0.30 ms.

## Testing

Rust 1.88 is the MSRV; CI builds and tests the locked dependencies on that toolchain.

```bash
cargo test                           # everything
cargo test --test byte_scanner_test  # production scanner vs. regex oracles
cargo test --test accuracy           # end-to-end fixtures
```

| Suite | Covers |
|---|---|
| `tests/byte_scanner_test.rs` | Production scanner compared with regex oracles; intentional differences (lexical filtering, Bundler semantics) asserted explicitly |
| `tests/accuracy.rs` | End-to-end fixtures in `tests/accuracy_fixtures/` (see its README) |
| `tests/gemfile_semantics.rs` | Bundler-compatible Gemfile behavior |
| `tests/script_formats.rs` | Script and CI format detection |
| `tests/cli.rs` | Whole runs: closed pipes, monorepos, installed Rubies and gem platforms, extreme nesting |
| `tests/benchmark_path.rs` | Benchmark binary path resolution |
| Unit tests | Edge cases per module: inline comments, heredocs, YAML comments, group handling, gemspec detection |
