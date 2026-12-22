use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Upper bound on running `ruby`; a hung shim (rbenv/asdf/mise prompting, a
/// broken wrapper) must not stall the whole scan.
const RUBY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct RuntimePlatform {
    dsl_tokens: HashSet<String>,
    gem_platform: Option<String>,
}

impl RuntimePlatform {
    /// `arch` is `RbConfig::CONFIG["arch"]`, e.g. `arm64-darwin25`.
    fn new(engine: &str, ruby_platform: &str, version: &str, arch: &str) -> Self {
        // `Gem::Platform.new(arch).to_s`: `arm64-darwin-25`.
        let (cpu, os, os_version) = parse_gem_platform(arch);
        let gem_platform: Vec<&str> = [cpu, Some(os), os_version].into_iter().flatten().collect();
        RuntimePlatform {
            dsl_tokens: derive_platform_tokens(engine, ruby_platform, version),
            gem_platform: (!arch.is_empty()).then(|| gem_platform.join("-")),
        }
    }

    pub fn dsl_tokens(&self) -> &HashSet<String> {
        &self.dsl_tokens
    }

    pub fn gem_platform(&self) -> Option<&str> {
        self.gem_platform.as_deref()
    }
}

pub fn resolve_current_runtime(project_dir: &Path) -> RuntimePlatform {
    let runtime_override = std::env::var("UNUSED_GEMS_RUBY_RUNTIME").ok();
    let token_override = std::env::var("UNUSED_GEMS_PLATFORM_TOKENS").ok();
    resolve_current_runtime_with(
        project_dir,
        runtime_override.as_deref(),
        token_override.as_deref(),
        |project_dir| {
            let ruby = ruby_on_path();
            let behind_shim = || crate::introspect::ruby_behind_shim(ruby.as_deref()?, project_dir);
            ruby.as_deref()
                .and_then(installed_ruby_platform)
                .or_else(|| installed_ruby_platform(&behind_shim()?))
                .or_else(|| probe_ruby_platform(project_dir))
        },
    )
}

fn ruby_on_path() -> Option<PathBuf> {
    let name = format!("ruby{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&name))
        .find(|ruby| ruby.is_file())
}

/// Version and platform of an installed Ruby from the location of its
/// `rbconfig.rb`: `<prefix>/lib/ruby/3.4.0/x86_64-linux/`. Starting Ruby to ask
/// takes longer than scanning most apps. JRuby and TruffleRuby don't have that
/// file.
fn installed_ruby_platform(ruby: &Path) -> Option<RuntimePlatform> {
    let ruby = ruby.canonicalize().ok()?;
    if !ruby.file_name()?.to_str()?.starts_with("ruby") {
        return None;
    }
    let library = ruby.parent()?.parent()?.join("lib").join("ruby");
    let names = |dir: &Path| {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        entries.filter_map(|entry| entry.file_name().into_string().ok())
    };
    let mut installed = Vec::new();
    for version in names(&library).filter(|name| name.starts_with(|c: char| c.is_ascii_digit())) {
        let dir = library.join(&version);
        for arch in names(&dir).filter(|name| name.contains('-')) {
            if dir.join(&arch).join("rbconfig.rb").is_file() {
                installed.push((version.clone(), arch));
            }
        }
    }
    // Several versions can share a prefix such as /usr/local.
    let [(version, arch)] = &installed[..] else {
        return None;
    };
    Some(RuntimePlatform::new("ruby", arch, version, arch))
}

fn resolve_current_runtime_with<F>(
    project_dir: &Path,
    runtime_override: Option<&str>,
    token_override: Option<&str>,
    probe: F,
) -> RuntimePlatform
where
    F: FnOnce(&Path) -> Option<RuntimePlatform>,
{
    let mut runtime = runtime_override
        .and_then(parse_runtime_override)
        .or_else(|| probe(project_dir))
        .unwrap_or_else(fallback_runtime);

    if let Some(tokens) = token_override {
        let parsed: HashSet<String> = tokens
            .split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .collect();
        if !parsed.is_empty() {
            runtime.dsl_tokens = parsed;
        }
    }
    runtime
}

fn parse_runtime_override(value: &str) -> Option<RuntimePlatform> {
    let mut fields = value.split('|');
    let engine = fields.next()?;
    let ruby_platform = fields.next()?;
    let version = fields.next()?;
    let gem_platform = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    Some(RuntimePlatform::new(
        engine,
        ruby_platform,
        version,
        gem_platform,
    ))
}

/// Runs from the project so that shims and per-directory version files pick
/// the Ruby that the project itself would use.
fn ruby_command(project_dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("ruby");
    command
        .current_dir(project_dir)
        .env_remove("RUBYOPT")
        .args(args);
    command
}

/// Output of `ruby` with the given arguments, unless it fails or hangs.
pub(crate) fn run_ruby(project_dir: &Path, args: &[&str]) -> Option<String> {
    run_with_timeout(ruby_command(project_dir, args), RUBY_TIMEOUT)
}

fn probe_ruby_platform(project_dir: &Path) -> Option<RuntimePlatform> {
    let script = "puts RUBY_ENGINE, RUBY_PLATFORM, RUBY_VERSION, RbConfig::CONFIG['arch']";
    // RubyGems would take most of the startup time.
    let args = ["--disable-gems", "-rrbconfig", "-e", script];
    let stdout = run_ruby(project_dir, &args)?;
    let mut lines = stdout.lines();
    Some(RuntimePlatform::new(
        lines.next()?,
        lines.next()?,
        lines.next()?,
        lines.next()?,
    ))
}

/// Run `command`, returning its stdout when it exits successfully within
/// `timeout`. On timeout the child is killed and `None` is returned so callers
/// fall back gracefully.
fn run_with_timeout(mut command: Command, timeout: Duration) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Drain stdout concurrently so a chatty child can never block on a full pipe.
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut stdout, &mut buf).ok()?;
        Some(buf)
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(None) => {
                eprintln!(
                    "Warning: `ruby` did not respond within {}s; continuing without it",
                    timeout.as_secs_f32()
                );
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let output = reader.join().ok()??;
    status.success().then_some(output)
}

/// Whether a gem built for the platform `gem` runs on `local`, like RubyGems'
/// `Gem::Platform#===`: `java` gems run on `universal-java-21` and
/// `universal-darwin` gems on `arm64-darwin-25`.
pub fn gem_platform_matches(gem: &str, local: &str) -> bool {
    let (gem_cpu, gem_os, gem_version) = parse_gem_platform(gem);
    let (cpu, os, version) = parse_gem_platform(local);
    if gem_os.starts_with("mingw")
        && os.starts_with("mingw")
        && (gem_cpu == Some("universal") || cpu == Some("universal"))
    {
        return true;
    }
    let is_any = |cpu: Option<&str>| cpu.is_none_or(|cpu| cpu == "universal");
    let same_cpu = is_any(gem_cpu)
        || is_any(cpu)
        || gem_cpu == cpu
        || (gem_cpu == Some("arm") && cpu.is_some_and(|cpu| cpu.starts_with("armv")));
    let same_version = if os == "linux" {
        // An unmarked platform means glibc, but a gem without a libc in its
        // platform also runs on musl.
        let runs_on_musl = || {
            let abi = gem_version.unwrap_or_default();
            ["musl", "musleabi", "musleabihf"]
                .iter()
                .any(|libc| version.is_some_and(|v| v.strip_prefix(libc) == Some(abi)))
        };
        linux_libc(gem_version) == linux_libc(version) || runs_on_musl()
    } else {
        gem_version.is_none() || version.is_none() || gem_version == version
    };
    same_cpu && gem_os == os && same_version
}

/// CPU, OS and version of a gem platform such as `x86_64-linux-musl`.
fn parse_gem_platform(name: &str) -> (Option<&str>, &str, Option<&str>) {
    let name = name.trim_end_matches('-');
    let (cpu, os) = match name.split_once('-') {
        Some((cpu, os)) => (Some(cpu), os),
        None => (None, name),
    };
    let cpu = cpu.map(|cpu| match cpu.as_bytes() {
        [b'i', b'0'..=b'9', b'8', b'6'] => "x86",
        _ => cpu,
    });
    if os == "jruby" {
        return (cpu, "java", None);
    }
    for family in [
        "aix", "cygwin", "darwin", "freebsd", "java", "linux", "mingw32", "mingw", "mswin64",
        "mswin32", "openbsd", "solaris",
    ] {
        if let Some(at) = os.find(family) {
            let cpu = cpu.or((family == "mswin32").then_some("x86"));
            let version = os[at + family.len()..].trim_start_matches(['-', '_']);
            return (cpu, family, (!version.is_empty()).then_some(version));
        }
    }
    (cpu, os, None)
}

/// The libc in a Linux platform version, or `None` for glibc: `gnueabihf`
/// → `None`, `musleabihf` → `musl`.
fn linux_libc(version: Option<&str>) -> Option<&str> {
    let version = version?;
    let version = version.strip_prefix("gnu").unwrap_or(version);
    let version = version
        .strip_suffix("eabihf")
        .or_else(|| version.strip_suffix("eabi"))
        .unwrap_or(version);
    (!version.is_empty()).then_some(version)
}

pub fn derive_platform_tokens(engine: &str, ruby_platform: &str, version: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let windows = is_windows_platform(ruby_platform);
    let version_suffix = bundler_version_suffix(version);

    if windows {
        add_windows_tokens(&mut tokens, version_suffix.as_deref());
        return tokens;
    }

    match engine {
        "ruby" => {
            add_family_token(&mut tokens, "ruby", version_suffix.as_deref());
            add_family_token(&mut tokens, "mri", version_suffix.as_deref());
        }
        "rbx" => {
            add_family_token(&mut tokens, "ruby", version_suffix.as_deref());
            tokens.insert("rbx".to_string());
        }
        "truffleruby" => {
            add_family_token(&mut tokens, "ruby", version_suffix.as_deref());
            tokens.insert("truffleruby".to_string());
        }
        "jruby" => {
            tokens.insert("jruby".to_string());
            if matches!(version_suffix.as_deref(), Some("18" | "19")) {
                tokens.insert(format!("jruby_{}", version_suffix.unwrap()));
            }
        }
        _ => {}
    }

    tokens
}

fn add_family_token(tokens: &mut HashSet<String>, family: &str, version_suffix: Option<&str>) {
    tokens.insert(family.to_string());
    if let Some(version_suffix) = version_suffix {
        tokens.insert(format!("{family}_{version_suffix}"));
    }
}

fn add_windows_tokens(tokens: &mut HashSet<String>, version_suffix: Option<&str>) {
    const FAMILIES: &[&str] = &["windows", "mswin", "mswin64", "mingw", "x64_mingw"];
    for family in FAMILIES {
        tokens.insert((*family).to_string());
        let Some(version_suffix) = version_suffix else {
            continue;
        };
        let numeric = version_suffix.parse::<u8>().unwrap_or_default();
        if (*family == "mswin64" && numeric == 18)
            || (*family == "x64_mingw" && matches!(numeric, 18 | 19))
        {
            continue;
        }
        tokens.insert(format!("{family}_{version_suffix}"));
    }
}

fn bundler_version_suffix(version: &str) -> Option<String> {
    let mut parts = version.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let suffix = format!("{major}{minor}");
    const VALID: &[&str] = &[
        "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "30", "31", "32", "33", "34",
        "35", "40", "41",
    ];
    VALID.contains(&suffix.as_str()).then_some(suffix)
}

fn is_windows_platform(ruby_platform: &str) -> bool {
    let platform = ruby_platform.to_ascii_lowercase();
    platform.contains("mingw") || platform.contains("mswin")
}

fn fallback_runtime() -> RuntimePlatform {
    let mut dsl_tokens = HashSet::new();
    #[cfg(target_os = "windows")]
    add_windows_tokens(&mut dsl_tokens, None);
    #[cfg(not(target_os = "windows"))]
    {
        dsl_tokens.insert("ruby".to_string());
        dsl_tokens.insert("mri".to_string());
    }
    RuntimePlatform {
        dsl_tokens,
        gem_platform: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(tokens: &[&str]) -> HashSet<String> {
        tokens.iter().map(|token| (*token).to_string()).collect()
    }

    #[test]
    fn installed_ruby_platform_comes_from_the_rbconfig_location() {
        let prefix = tempfile::tempdir().unwrap();
        let add = |path: &str| {
            let path = prefix.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        };
        add("bin/ruby");
        add("lib/ruby/gems/3.4.0/gems/a-1.0.0/lib/a.rb");
        add("lib/ruby/3.4.0/net/http.rb");
        let platform = || installed_ruby_platform(&prefix.path().join("bin/ruby"));
        assert!(platform().is_none());

        add("lib/ruby/3.4.0/i686-linux-musl/rbconfig.rb");
        let found = platform().unwrap();
        assert_eq!(found.gem_platform(), Some("x86-linux-musl"));
        assert_eq!(
            *found.dsl_tokens(),
            set(&["ruby", "ruby_34", "mri", "mri_34"])
        );

        // Two versions in one prefix: only Ruby knows which one runs.
        add("lib/ruby/3.3.0/i686-linux-musl/rbconfig.rb");
        assert!(platform().is_none());
        add("bin/jruby");
        assert!(installed_ruby_platform(&prefix.path().join("bin/jruby")).is_none());
    }

    #[test]
    fn gem_platforms_match_like_rubygems() {
        for (gem, local, expected) in [
            ("java", "universal-java-21", true),
            ("universal-java-17", "universal-java-21", false),
            ("universal-darwin", "arm64-darwin-25", true),
            ("arm64-darwin", "arm64-darwin-25", true),
            ("arm64-darwin-24", "arm64-darwin-25", false),
            ("x86_64-darwin", "arm64-darwin-25", false),
            ("x86-linux", "i686-linux", true),
            ("x86_64-linux", "x86_64-linux-gnu", true),
            ("x86_64-linux-gnu", "x86_64-linux", true),
            ("x86_64-linux", "x86_64-linux-musl", true),
            ("x86_64-linux-musl", "x86_64-linux", false),
            ("arm-linux", "armv7l-linux-gnueabihf", true),
            ("arm-linux-musleabihf", "arm-linux-gnueabihf", false),
            ("x64-mingw32", "x64-mingw-ucrt", false),
            ("universal-mingw32", "x64-mingw-ucrt", true),
        ] {
            assert_eq!(
                gem_platform_matches(gem, local),
                expected,
                "{gem} on {local}"
            );
        }
    }

    #[test]
    fn maps_mri_34_to_only_bundler_dsl_tokens() {
        assert_eq!(
            derive_platform_tokens("ruby", "arm64-darwin23", "3.4.2"),
            set(&["ruby", "ruby_34", "mri", "mri_34"])
        );
    }

    #[test]
    fn maps_jruby_without_invalid_java_or_modern_version_token() {
        assert_eq!(
            derive_platform_tokens("jruby", "java", "3.1.4"),
            set(&["jruby"])
        );
        assert_eq!(
            derive_platform_tokens("jruby", "java", "1.9.3"),
            set(&["jruby", "jruby_19"])
        );
    }

    #[test]
    fn maps_windows_mri_to_all_bundler_windows_families() {
        assert_eq!(
            derive_platform_tokens("ruby", "x64-mingw-ucrt", "3.4.2"),
            set(&[
                "windows",
                "windows_34",
                "mswin",
                "mswin_34",
                "mswin64",
                "mswin64_34",
                "mingw",
                "mingw_34",
                "x64_mingw",
                "x64_mingw_34",
            ])
        );
    }

    #[test]
    fn does_not_generate_unknown_future_version_tokens() {
        assert_eq!(
            derive_platform_tokens("ruby", "x86_64-linux", "3.6.0"),
            set(&["ruby", "mri"])
        );
    }

    #[test]
    fn maps_ruby_35_tokens_known_to_bundler_2_7() {
        // Bundler 2.7's CurrentRuby::ALL_RUBY_VERSIONS covers 18..27 and 30..35;
        // Bundler 4 replaces 35 with 40..41. Accept the union.
        assert_eq!(
            derive_platform_tokens("ruby", "x86_64-linux", "3.5.0"),
            set(&["ruby", "ruby_35", "mri", "mri_35"])
        );
        assert_eq!(
            derive_platform_tokens("ruby", "x86_64-linux", "4.0.1"),
            set(&["ruby", "ruby_40", "mri", "mri_40"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_kills_hung_probe() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30"]);
        let start = Instant::now();
        assert_eq!(run_with_timeout(command, Duration::from_millis(200)), None);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_returns_stdout_of_fast_command() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo ruby; echo x86_64-linux"]);
        assert_eq!(
            run_with_timeout(command, Duration::from_secs(5)).as_deref(),
            Some("ruby\nx86_64-linux\n")
        );
        let mut failing = Command::new("sh");
        failing.args(["-c", "echo partial; exit 3"]);
        assert_eq!(run_with_timeout(failing, Duration::from_secs(5)), None);
    }

    #[test]
    fn parses_deterministic_runtime_override() {
        let runtime = parse_runtime_override("ruby|arm64-darwin25|3.4.2|arm64-darwin-25")
            .expect("valid override");
        assert_eq!(
            runtime.dsl_tokens,
            set(&["ruby", "ruby_34", "mri", "mri_34"])
        );
        assert_eq!(runtime.gem_platform.as_deref(), Some("arm64-darwin-25"));
    }

    #[test]
    fn runtime_probe_uses_project_directory_not_caller_directory() {
        let dir = tempfile::tempdir().unwrap();
        let caller_dir = dir.path().join("caller");
        let project_dir = dir.path().join("project");
        std::fs::create_dir_all(&caller_dir).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(caller_dir.join(".ruby-version"), "3.4.2\n").unwrap();
        std::fs::write(project_dir.join(".ruby-version"), "jruby-9.4.12.0\n").unwrap();

        let runtime = resolve_current_runtime_with(&project_dir, None, None, |probe_dir| {
            let selected = std::fs::read_to_string(probe_dir.join(".ruby-version")).ok()?;
            if selected.starts_with("jruby") {
                parse_runtime_override("jruby|java|3.1.4|java")
            } else {
                parse_runtime_override("ruby|arm64-darwin25|3.4.2|arm64-darwin-25")
            }
        });

        assert_eq!(runtime.dsl_tokens, set(&["jruby"]));
        assert_eq!(runtime.gem_platform.as_deref(), Some("java"));
        assert_eq!(
            ruby_command(&project_dir, &[]).get_current_dir(),
            Some(project_dir.as_path())
        );
    }
}
