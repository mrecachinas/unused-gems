use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use rayon::prelude::*;
use regex::Regex;

/// How commands are written in a script file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScriptKind {
    Shell,
    Make,
    Just,
    /// Rakefiles and Ruby scripts: only what they hand to a shell counts.
    Ruby,
    Jenkins,
    Procfile,
    Docker,
    /// CI configuration: commands are the values of keys such as `run:`.
    Yaml,
    /// Docker Compose: like `Yaml`, but a list is one argument vector.
    Compose,
    Mise,
    /// `.rspec` command line options.
    RspecOptions,
    /// A file in `bin/`, `script/` or `scripts/` whose content decides.
    Sniff,
}

/// Classify a file by its path relative to the project (`/` separators).
pub(crate) fn script_kind(rel_path: &str, file_name: &str) -> Option<ScriptKind> {
    use ScriptKind::*;
    match file_name {
        "Makefile" | "makefile" | "GNUmakefile" => return Some(Make),
        "Rakefile" => return Some(Ruby),
        "Dockerfile" | "Earthfile" => return Some(Docker),
        "Procfile" => return Some(Procfile),
        "Jenkinsfile" => return Some(Jenkins),
        "Justfile" | "justfile" | ".justfile" => return Some(Just),
        "mise.toml" | ".mise.toml" => return Some(Mise),
        ".rspec" | ".rspec-local" | ".rspec_parallel" => return Some(RspecOptions),
        _ => {}
    }
    // Rake task files (e.g. lib/tasks/*.rake) shell out just like the Rakefile.
    // They are also Ruby sources, so the walker scans them for requires too.
    if file_name.ends_with(".rake") {
        return Some(Ruby);
    }
    for (prefix, kind) in [
        ("Dockerfile.", Docker),
        ("Procfile.", Procfile),
        ("Jenkinsfile.", Jenkins),
    ] {
        if file_name.starts_with(prefix) {
            return Some(kind);
        }
    }
    if let Some(stem) = file_name
        .strip_suffix(".yml")
        .or_else(|| file_name.strip_suffix(".yaml"))
    {
        // Including overrides such as `compose.override.yml`.
        if matches!(stem.split('.').next(), Some("docker-compose" | "compose")) {
            return Some(Compose);
        }
        let anywhere = matches!(stem, "Taskfile" | "azure-pipelines");
        let at_root = !rel_path.contains('/')
            && matches!(
                stem,
                ".gitlab-ci"
                    | ".travis"
                    | ".drone"
                    | "bitbucket-pipelines"
                    | "lefthook"
                    | ".lefthook"
                    | "lefthook-local"
            );
        let ci_dir = [
            ".github/workflows/",
            ".github/actions/",
            ".buildkite/",
            ".azure-pipelines/",
        ]
        .iter()
        .any(|dir| rel_path.starts_with(dir));
        if anywhere || at_root || ci_dir || rel_path == ".circleci/config.yml" {
            return Some(Yaml);
        }
    }
    let extension = file_name.rsplit_once('.').map(|(_, ext)| ext);
    if ["script/", "scripts/", "bin/"]
        .iter()
        .any(|dir| rel_path.starts_with(dir))
    {
        return Some(match extension {
            Some("rb" | "ru") => Ruby,
            _ => Sniff,
        });
    }
    // Top-level *.sh, *.bash, *.bats
    if !rel_path.contains('/') && matches!(extension, Some("sh" | "bash" | "bats")) {
        return Some(Shell);
    }
    None
}

#[cfg(test)]
fn is_script_file(rel_path: &str, file_name: &str) -> bool {
    script_kind(rel_path, file_name).is_some()
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ash", "ksh", "fish", "bats"];

/// Resolve `ScriptKind::Sniff` from the start of the file. Python, Node and
/// other interpreters, binaries, and data files (`script/seed.sql`) are not
/// scripts we can read commands from.
fn sniff_kind(file_name: &str, head: &[u8]) -> Option<ScriptKind> {
    if head.contains(&0) {
        return None;
    }
    if crate::scanner::has_ruby_shebang(head) {
        return Some(ScriptKind::Ruby);
    }
    if let Some(shebang) = head.strip_prefix(b"#!") {
        let line = shebang.split(|&b| b == b'\n').next().unwrap_or(shebang);
        let line = String::from_utf8_lossy(line);
        let interpreter = line
            .split_whitespace()
            .map(|word| word.rsplit('/').next().unwrap_or(word))
            .find(|word| *word != "env" && !word.starts_with('-') && !word.contains('='));
        return interpreter
            .is_some_and(|name| SHELLS.contains(&name))
            .then_some(ScriptKind::Shell);
    }
    let extension = file_name.rsplit_once('.').map(|(_, ext)| ext);
    match extension {
        None | Some("command" | "ps1" | "bat" | "cmd") => Some(ScriptKind::Shell),
        Some(ext) if SHELLS.contains(&ext) => Some(ScriptKind::Shell),
        Some(_) => None,
    }
}

/// Hand-written scripts are small; anything larger is data or generated.
const MAX_SCRIPT_BYTES: u64 = 8 * 1024 * 1024;

/// Read a script, settling `ScriptKind::Sniff` from its first bytes so binaries
/// and data files are never loaded. `Ok(None)` when it is not a script.
pub(crate) fn read_script(
    path: &Path,
    kind: ScriptKind,
    file_name: &str,
) -> std::io::Result<Option<(ScriptKind, Vec<u8>)>> {
    let mut file = std::fs::File::open(path)?;
    let mut content = Vec::new();
    let mut kind = kind;
    if kind == ScriptKind::Sniff {
        file.by_ref().take(512).read_to_end(&mut content)?;
        match sniff_kind(file_name, &content) {
            Some(sniffed) => kind = sniffed,
            None => return Ok(None),
        }
    }
    if file.metadata()?.len() > MAX_SCRIPT_BYTES {
        eprintln!(
            "Warning: not reading commands from {}: larger than {} MiB",
            path.display(),
            MAX_SCRIPT_BYTES / (1024 * 1024)
        );
        return Ok(None);
    }
    file.read_to_end(&mut content)?;
    Ok(Some((kind, content)))
}

/// Strip an inline `#` comment from a single line (no trailing `\n`).
/// Returns the slice up to (but not including) an unquoted `#` that's preceded
/// by whitespace or starts the line. Tracks single/double quote state so that
/// `#` inside string literals is preserved.
fn strip_inline_comment(line: &[u8]) -> &[u8] {
    let mut in_double = false;
    let mut in_single = false;
    let mut prev_ws = true; // start of line counts as a word boundary
    let mut i = 0;
    while i < line.len() {
        let b = line[i];
        if in_double {
            // Handle escapes inside double quotes
            if b == b'\\' && i + 1 < line.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            prev_ws = false;
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
            prev_ws = false;
        } else if b == b'"' {
            in_double = true;
            prev_ws = false;
        } else if b == b'\'' {
            in_single = true;
            prev_ws = false;
        } else if b == b'#' && prev_ws {
            return &line[..i];
        } else {
            prev_ws = b == b' ' || b == b'\t';
        }
        i += 1;
    }
    line
}

/// Strip comment lines and inline `#` comments from script file content.
/// Handles `#` comments for YAML/shell/Ruby/Makefile-style files. Preserves
/// non-comment content so byte offsets for downstream scanners remain meaningful.
///
/// Returns a borrowed slice when no `#` is present anywhere in the input,
/// avoiding an allocation for the common case.
fn strip_comment_lines(content: &[u8]) -> Cow<'_, [u8]> {
    // Fast path: if there's no `#` at all, nothing to strip.
    if memchr::memchr(b'#', content).is_none() {
        return Cow::Borrowed(content);
    }

    let mut result = Vec::with_capacity(content.len());
    let mut i = 0;
    while i < content.len() {
        let line_start = i;
        i += memchr::memchr(b'\n', &content[i..]).unwrap_or(content.len() - i);
        let line_end = i;
        if i < content.len() {
            i += 1; // consume \n
        }

        let line = &content[line_start..line_end];
        let kept = strip_inline_comment(line);
        result.extend_from_slice(kept);
        if line_end < content.len() {
            result.push(b'\n');
        }
    }
    Cow::Owned(result)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Join lines ending in a backslash, so `apt-get install \` keeps the packages
/// on the next line as arguments. Docker also ignores blank (or comment-only)
/// lines inside a continuation; in a shell they end the command.
fn join_continued_lines(content: &str, docker: bool) -> Cow<'_, str> {
    if !content.contains('\\') {
        return Cow::Borrowed(content);
    }
    let mut joined = String::with_capacity(content.len());
    let mut continued = false;
    for line in content.split('\n') {
        let line = if docker {
            line.trim_end()
        } else {
            line.strip_suffix('\r').unwrap_or(line)
        };
        if docker && continued && line.is_empty() {
            continue;
        }
        let backslashes = line.bytes().rev().take_while(|&b| b == b'\\').count();
        continued = backslashes % 2 == 1;
        if continued {
            joined.push_str(&line[..line.len() - 1]);
        } else {
            joined.push_str(line);
            joined.push('\n');
        }
    }
    Cow::Owned(joined)
}

/// Terminators of the heredocs opened on a shell line (`<<EOF`, `<<-'EOF'`).
fn heredoc_tags(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut tags = Vec::new();
    let mut from = 0;
    while let Some(found) = line[from..].find("<<") {
        let mut i = from + found + 2;
        if bytes.get(i) == Some(&b'<') {
            from = i + 1; // here-string
            continue;
        }
        if bytes.get(i) == Some(&b'-') {
            i += 1;
        }
        while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\\' | b'\'' | b'"')) {
            i += 1;
        }
        let start = i;
        while bytes.get(i).is_some_and(|&b| is_ident_byte(b)) {
            i += 1;
        }
        if i > start && !bytes[start].is_ascii_digit() {
            tags.push(&line[start..i]);
        }
        from = i;
    }
    tags
}

/// Whether a heredoc on this line is run as a script (`bash <<EOF`,
/// `ssh host <<EOF`) rather than used as data (`cat <<EOF > config`).
fn feeds_a_shell(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
        .map(|word| word.rsplit('/').next().unwrap_or(word))
        .any(|word| word == "ssh" || SHELLS.contains(&word))
}

/// Unique command words of one script.
#[derive(Default)]
struct CommandWords(HashSet<String>);

impl CommandWords {
    fn line(&mut self, command: &str) {
        let mut words = Vec::new();
        collect_command_words(command, &mut words, 0, false);
        self.0.extend(words.into_iter().map(str::to_owned));
    }

    /// Shell source. Heredoc bodies are skipped unless a shell runs them.
    fn shell(&mut self, source: &str) {
        self.shell_with(source, |line| Some(line));
    }

    fn shell_with(&mut self, source: &str, command: impl Fn(&str) -> Option<&str>) {
        let joined = join_continued_lines(source, false);
        let mut lines = joined.split('\n');
        while let Some(line) = lines.next() {
            let Some(command) = command(line) else {
                continue;
            };
            self.line(command);
            for tag in heredoc_tags(command) {
                let Some(length) = lines.clone().position(|body| body.trim() == tag) else {
                    continue;
                };
                let runs = feeds_a_shell(command);
                for body in lines.by_ref().take(length) {
                    if runs {
                        self.line(body);
                    }
                }
                lines.next();
            }
        }
    }

    /// An argument vector such as `["bundle", "exec", "puma"]`.
    fn argv<'t>(&mut self, tokens: impl IntoIterator<Item = &'t str>) {
        let mut words = Vec::new();
        let mut parser = CommandParser::new(&mut words, 0, false);
        for token in tokens {
            parser.consume(token, false);
        }
        self.0.extend(words.into_iter().map(str::to_owned));
    }

    fn docker(&mut self, source: &str) {
        let joined = join_continued_lines(source, true);
        let mut lines = joined.split('\n');
        while let Some(line) = lines.next() {
            let mut rest = line.trim();
            let mut instruction = "";
            while instruction.is_empty() || instruction.eq_ignore_ascii_case("ONBUILD") {
                let Some((word, tail)) = rest.split_once(char::is_whitespace) else {
                    break;
                };
                (instruction, rest) = (word, tail.trim_start());
            }
            let runs_command = ["RUN", "CMD", "ENTRYPOINT"]
                .iter()
                .any(|name| instruction.eq_ignore_ascii_case(name));
            // `RUN --mount=type=cache,target=/x bundle exec …`
            while rest.starts_with("--") {
                rest = rest
                    .split_once(char::is_whitespace)
                    .map_or("", |(_, tail)| tail.trim_start());
            }
            if runs_command {
                match serde_json::from_str::<Vec<String>>(rest) {
                    Ok(argv) => self.argv(argv.iter().map(String::as_str)),
                    Err(_) => self.line(rest),
                }
            }
            // `RUN <<EOF` runs its body; `COPY <<EOF /file` writes it.
            for tag in heredoc_tags(rest) {
                let Some(length) = lines.clone().position(|body| body.trim() == tag) else {
                    continue;
                };
                let runs = runs_command && (rest.starts_with("<<") || feeds_a_shell(rest));
                for body in lines.by_ref().take(length) {
                    if runs {
                        self.line(body);
                    }
                }
                lines.next();
            }
        }
    }

    /// Rake tasks and Ruby scripts: strings and heredocs handed to a shell.
    fn ruby(&mut self, source: &str) {
        let mut lines = source.split('\n');
        while let Some(line) = lines.next() {
            for call in ruby_shell_calls(line) {
                match call {
                    ShellCall::Text(command) => self.line(command),
                    ShellCall::Argv(tokens) => self.argv(tokens),
                    ShellCall::Heredoc(tag) => {
                        let Some(length) = lines.clone().position(|body| body.trim() == tag) else {
                            continue;
                        };
                        for body in lines.by_ref().take(length) {
                            self.line(body);
                        }
                        lines.next();
                    }
                }
            }
        }
    }

    /// `sh 'cmd'`, `sh(script: "cmd")` and multi-line `sh ''' … '''` steps.
    fn jenkins(&mut self, source: &str) {
        let bytes = source.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if matches!(bytes[i], b'"' | b'\'') {
                i = groovy_string(source, i).1;
                continue;
            }
            let boundary = i == 0 || !(is_ident_byte(bytes[i - 1]) || bytes[i - 1] == b'.');
            let keyword = ["sh", "bat", "powershell", "pwsh"]
                .into_iter()
                .find(|kw| boundary && source.as_bytes()[i..].starts_with(kw.as_bytes()));
            let Some(keyword) = keyword else {
                i += 1;
                continue;
            };
            i += keyword.len();
            if !matches!(bytes.get(i), Some(b' ' | b'\t' | b'(')) {
                continue;
            }
            let mut argument = source[i..].trim_start_matches([' ', '\t', '(', '\r', '\n']);
            // `sh(returnStatus: true, script: '…')`
            if !argument.starts_with(['"', '\'']) {
                let line = argument.split('\n').next().unwrap_or(argument);
                if let Some(at) = line.find("script:") {
                    argument = argument[at + "script:".len()..].trim_start();
                }
            }
            let start = source.len() - argument.len();
            if matches!(bytes.get(start), Some(b'"' | b'\'')) {
                let (command, end) = groovy_string(source, start);
                self.shell(command);
                i = end;
            }
        }
    }

    /// CI YAML: the values of command keys, wherever they are nested.
    fn yaml(&mut self, content: &[u8], compose: bool) {
        use serde::Deserialize;
        let mut documents = Vec::new();
        for document in serde_yaml::Deserializer::from_slice(content) {
            match serde_yaml::Value::deserialize(document) {
                Ok(value) => documents.push(value),
                // Templated files (ERB, Helm, duplicate merge keys) are common
                // enough in CI directories to read them line by line instead.
                Err(_) => {
                    let stripped = strip_comment_lines(content);
                    self.yaml_lines(&String::from_utf8_lossy(&stripped));
                    return;
                }
            }
        }
        for document in &documents {
            self.yaml_value(document, compose);
        }
    }

    fn yaml_value(&mut self, value: &serde_yaml::Value, compose: bool) {
        use serde_yaml::Value;
        match value {
            Value::Mapping(entries) => {
                for (key, value) in entries {
                    match key.as_str() {
                        Some(key) if COMMAND_KEYS.contains(&key) => {
                            self.yaml_command(value, compose)
                        }
                        _ => self.yaml_value(value, compose),
                    }
                }
            }
            Value::Sequence(items) => items.iter().for_each(|item| self.yaml_value(item, compose)),
            Value::Tagged(tagged) => self.yaml_value(&tagged.value, compose),
            _ => {}
        }
    }

    fn yaml_command(&mut self, value: &serde_yaml::Value, compose: bool) {
        use serde_yaml::Value;
        match value {
            Value::String(command) => self.shell(command),
            Value::Sequence(items) => {
                let words: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
                // Elsewhere a list holds one command per item, unless it spells
                // out an exec form such as `["bundle", "exec", "sidekiq"]`.
                let exec_form = match words[..] {
                    ["bundle", "exec", ..] => true,
                    [shell, option, ..] => SHELLS.contains(&shell) && option.starts_with('-'),
                    _ => false,
                };
                if words.len() == items.len() && (compose || exec_form) {
                    self.argv(words);
                } else {
                    items
                        .iter()
                        .for_each(|item| self.yaml_command(item, compose));
                }
            }
            // CircleCI: `run: { name: …, command: … }`.
            Value::Mapping(_) => self.yaml_value(value, compose),
            Value::Tagged(tagged) => self.yaml_command(&tagged.value, compose),
            _ => {}
        }
    }

    /// Line-based reader for CI files that are not valid YAML.
    fn yaml_lines(&mut self, source: &str) {
        // Column of the open command key, and whether its value is a block
        // scalar (every nested line is shell) or a list/map of commands.
        let mut open: Option<(usize, bool)> = None;
        for line in source.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            let (item, in_list) = match trimmed.strip_prefix("- ") {
                Some(item) => (item.trim_start(), true),
                None => (trimmed, false),
            };
            let nested = open.filter(|&(column, block)| {
                indent > column || (!block && in_list && indent == column)
            });
            if let Some((_, true)) = nested {
                self.line(trimmed);
                continue;
            }
            let command = COMMAND_KEYS
                .iter()
                .find_map(|key| item.strip_prefix(key)?.strip_prefix(':'))
                .map(str::trim);
            match command {
                Some(command) => {
                    let block = command.starts_with(['|', '>'])
                        && command[1..]
                            .bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-'));
                    if block || command.is_empty() {
                        // Column of the key itself, past any `- `.
                        open = Some((indent + trimmed.len() - item.len(), block));
                    } else {
                        self.yaml_scalar(command);
                    }
                }
                None if nested.is_none() => open = None,
                // `name: Lint` next to a nested `command:` is prose.
                None if !is_yaml_entry(item) => self.yaml_scalar(item),
                None => {}
            }
        }
    }

    fn yaml_scalar(&mut self, scalar: &str) {
        match serde_yaml::from_str::<serde_yaml::Value>(scalar) {
            Ok(value) if !value.is_mapping() => self.yaml_command(&value, false),
            _ => self.line(scalar),
        }
    }
}

/// Keys whose values are commands in the supported CI and task files.
const COMMAND_KEYS: &[&str] = &[
    "run",
    "script",
    "before_script",
    "after_script",
    "before_install",
    "install",
    "after_success",
    "cmds",
    "cmd",
    "commands",
    "command",
    "entrypoint",
    "bash",
    "pwsh",
    "powershell",
];

fn is_yaml_entry(item: &str) -> bool {
    item.split_once(':').is_some_and(|(key, rest)| {
        (rest.is_empty() || rest.starts_with(' '))
            && key
                .bytes()
                .all(|b| is_ident_byte(b) || matches!(b, b'-' | b'.'))
    })
}

/// Content and end offset of the Groovy string opening at `start`.
fn groovy_string(source: &str, start: usize) -> (&str, usize) {
    let quote = &source[start..start + 1];
    let triple = quote.repeat(3);
    let delimiter = if source[start..].starts_with(&triple) {
        triple.as_str()
    } else {
        quote
    };
    let body = start + delimiter.len();
    let bytes = source.as_bytes();
    let mut i = body;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
        } else if bytes[i..].starts_with(delimiter.as_bytes()) {
            return (&source[body..i], i + delimiter.len());
        } else if bytes[i] == b'\n' && delimiter.len() == 1 {
            break;
        } else {
            i += 1;
        }
    }
    let end = i.min(bytes.len());
    (source.get(body..end).unwrap_or_default(), end)
}

/// A command found in Ruby code.
#[derive(Debug, PartialEq, Eq)]
enum ShellCall<'a> {
    Text(&'a str),
    Argv(Vec<&'a str>),
    /// The command is the heredoc ending at this terminator.
    Heredoc(&'a str),
}

/// End offset and content of the Ruby string (or `%w[]` list) at `start`.
fn ruby_literal(line: &str, start: usize) -> Option<(&str, usize, bool)> {
    let bytes = line.as_bytes();
    let (open, close, list) = match bytes.get(start)? {
        quote @ (b'"' | b'\'') => (1, *quote, false),
        b'%' => {
            let (kind, skip) = match bytes.get(start + 1)? {
                kind @ (b'w' | b'W' | b'q' | b'Q' | b'x') => (*kind, 2),
                _ => (b'Q', 1),
            };
            let close = match bytes.get(start + skip)? {
                b'(' => b')',
                b'[' => b']',
                b'{' => b'}',
                _ => return None,
            };
            (skip + 1, close, matches!(kind, b'w' | b'W'))
        }
        _ => return None,
    };
    let body = start + open;
    let mut i = body;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b if b == close => return Some((&line[body..i], i + 1, list)),
            _ => i += 1,
        }
    }
    // Unterminated on this line: the literal continues on the next one.
    Some((line.get(body..).unwrap_or_default(), bytes.len(), list))
}

/// Comma-separated string literals from `start`, and where they end.
fn literal_run(line: &str, start: usize) -> (Vec<&str>, usize) {
    let mut run = Vec::new();
    let mut end = start;
    let mut next = start;
    while let Some((content, after, list)) = ruby_literal(line, next) {
        if list {
            run.extend(content.split_whitespace());
        } else {
            run.push(content);
        }
        end = after;
        let rest = line[after..].trim_start();
        let Some(rest) = rest.strip_prefix(',') else {
            break;
        };
        next = line.len() - rest.trim_start().len();
    }
    (run, end)
}

/// Commands a line of Ruby hands to a shell: `sh "…"`, `system!(…)`, `exec …`,
/// backticks, and any string that is itself a `bundle exec` command line or
/// argument list (`Open3.capture2e("bundle", "exec", "rubocop")`). Keywords
/// inside other strings (`desc "Flush redis cache"`) or symbols are ignored.
fn ruby_shell_calls(line: &str) -> Vec<ShellCall<'_>> {
    let bytes = line.as_bytes();
    let mut calls = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if bytes[i..].starts_with(b"%x") => {
                if let Some((command, end, _)) = ruby_literal(line, i) {
                    calls.push(ShellCall::Text(command));
                    i = end;
                    continue;
                }
            }
            b'"' | b'\'' | b'%' => {
                let (run, end) = literal_run(line, i);
                if let Some(at) = run.windows(3).position(|w| w[..2] == ["bundle", "exec"]) {
                    calls.push(ShellCall::Argv(run[at..].to_vec()));
                }
                calls.extend(
                    run.iter()
                        .filter(|text| text.starts_with("bundle exec "))
                        .map(|text| ShellCall::Text(text)),
                );
                i = end.max(i + 1);
                continue;
            }
            b'`' => {
                let rest = &line[i + 1..];
                let end = rest.find('`').unwrap_or(rest.len());
                calls.push(ShellCall::Text(&rest[..end]));
                i += end + 2;
                continue;
            }
            _ => {}
        }
        let boundary = i == 0 || {
            let prev = bytes[i - 1];
            !is_ident_byte(prev) && !matches!(prev, b'.' | b':' | b'@' | b'$')
        };
        let keyword = ["sh", "system", "exec"]
            .into_iter()
            .find(|kw| boundary && bytes[i..].starts_with(kw.as_bytes()));
        if let Some(keyword) = keyword {
            let mut after = i + keyword.len();
            if bytes.get(after) == Some(&b'!') {
                after += 1;
            }
            if matches!(bytes.get(after), Some(b' ' | b'\t' | b'(')) {
                let argument = line[after..].trim_start_matches([' ', '\t', '(']);
                let start = line.len() - argument.len();
                let (run, end) = literal_run(line, start);
                match run[..] {
                    [] => match heredoc_opener(argument) {
                        Some(tag) => calls.push(ShellCall::Heredoc(tag)),
                        None => calls.push(ShellCall::Text(argument)),
                    },
                    [command] => calls.push(ShellCall::Text(command)),
                    [command, ..] if command.contains(' ') => calls.push(ShellCall::Text(command)),
                    _ => calls.push(ShellCall::Argv(run)),
                }
                i = end.max(after);
                continue;
            }
        }
        // Step over a whole character: `line` is sliced at these offsets.
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    calls
}

/// `<<~CMD` as the first argument of a shell call.
fn heredoc_opener(argument: &str) -> Option<&str> {
    argument.strip_prefix("<<")?;
    heredoc_tags(&argument.replace('~', "-")).first()?;
    let start = argument.find(|c: char| c.is_ascii_alphabetic() || c == '_')?;
    let tag = &argument[start..];
    let end = tag
        .bytes()
        .position(|b| !is_ident_byte(b))
        .unwrap_or(tag.len());
    Some(&tag[..end])
}

fn mise_commands(rel_path: &str, content: &[u8]) -> Vec<String> {
    let text = match std::str::from_utf8(content) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("Warning: cannot read mise tasks in {rel_path}: {error}");
            return Vec::new();
        }
    };
    let config = match text.parse::<toml::Value>() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("Warning: cannot parse mise tasks in {rel_path}: {error}");
            return Vec::new();
        }
    };
    let mut commands = Vec::new();
    if let Some(tasks) = config.get("tasks").and_then(toml::Value::as_table) {
        for task in tasks.values() {
            let run = if task.is_table() {
                task.get("run")
            } else {
                Some(task)
            };
            match run {
                Some(toml::Value::String(command)) => commands.push(command.clone()),
                Some(toml::Value::Array(entries)) => commands.extend(
                    entries
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .map(str::to_owned),
                ),
                _ => {}
            }
        }
    }
    commands
}

/// Wrappers that run the following word as the actual command.
const COMMAND_PREFIXES: &[&str] = &[
    "sudo", "time", "nohup", "exec", "env", "command", "nice", "then", "do", "else", "if", "elif",
    "while", "until", "!", "{", "xargs",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Position {
    Start,
    Prefix,
    Bundle,
    /// After `bundle exec`: the next word is a gem's executable.
    BundleExec,
    Debugger,
    ShellOptions,
    ShellOptionValue,
    ShellScript,
    Arguments,
    /// `echo` and `printf` arguments are text, never a command.
    Text,
}

/// Tracks which word of a command line is run as a command. Shell lines and
/// exec-form arrays share the same forwarding rules.
struct CommandParser<'a, 'w> {
    words: &'w mut Vec<&'a str>,
    position: Position,
    depth: usize,
    /// Reading a quoted argument: `ssh host "bundle exec rake"` runs a command,
    /// `log "rake is slow"` doesn't, so only `bundle exec` counts.
    bundled_only: bool,
}

impl<'a, 'w> CommandParser<'a, 'w> {
    fn new(words: &'w mut Vec<&'a str>, depth: usize, bundled_only: bool) -> Self {
        CommandParser {
            words,
            position: Position::Start,
            depth,
            bundled_only,
        }
    }

    fn nested(&mut self, command: &'a str, bundled_only: bool) {
        if self.depth < 8 {
            let bundled_only = bundled_only || self.bundled_only;
            collect_command_words(command, self.words, self.depth + 1, bundled_only);
        }
    }

    fn consume(&mut self, token: &'a str, quoted: bool) {
        use Position::*;
        let word = token.rsplit('/').next().unwrap_or(token);
        match self.position {
            Text => return,
            // `docker compose run web bundle exec rspec`, `timeout 60 bundle exec …`:
            // the wrapper's grammar is unknown, but these words are unambiguous.
            Arguments => {
                if self.bundled_only {
                    return;
                }
                if quoted {
                    if token.contains("bundle") {
                        self.nested(token, true);
                    }
                } else if matches!(word, "bundle" | "bundler") {
                    self.position = Bundle;
                } else if SHELLS.contains(&word) {
                    self.position = ShellOptions;
                }
                return;
            }
            Bundle => {
                self.position = if token == "exec" {
                    BundleExec
                } else {
                    Arguments
                };
                return;
            }
            Debugger => {
                if token == "--" {
                    self.position = Start;
                }
                return;
            }
            ShellOptions => {
                self.position = match token.strip_prefix('-') {
                    Some(flags) if flags.starts_with('-') => Arguments,
                    Some(flags) if flags.contains('c') => ShellScript,
                    // `bash -eo pipefail -c '…'`
                    Some(flags) if flags.contains('o') => ShellOptionValue,
                    Some(_) => ShellOptions,
                    None => Arguments,
                };
                return;
            }
            ShellOptionValue => {
                self.position = ShellOptions;
                return;
            }
            ShellScript => {
                self.position = Arguments;
                self.nested(token, false);
                return;
            }
            Prefix | BundleExec if token.starts_with('-') => return,
            Start | Prefix | BundleExec => {}
        }
        if token.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty()
                && name.bytes().all(is_ident_byte)
                && !name.as_bytes()[0].is_ascii_digit()
        }) {
            return;
        }
        let bundled = self.position == BundleExec;
        if COMMAND_PREFIXES.contains(&word) {
            if !bundled {
                self.position = Prefix;
            }
            return;
        }
        self.position = match word {
            "bundle" | "bundler" => Bundle,
            "rdbg" => Debugger,
            "thrust" => Prefix,
            "echo" | "printf" => Text,
            _ if SHELLS.contains(&word) => ShellOptions,
            _ => Arguments,
        };
        if !word.is_empty() && (bundled || !self.bundled_only) {
            self.words.push(word);
        }
    }
}

#[cfg(test)]
fn command_words(command: &[u8]) -> Vec<&str> {
    let mut words = Vec::new();
    if let Ok(command) = std::str::from_utf8(command) {
        collect_command_words(command, &mut words, 0, false);
    }
    words
}

/// End of the `$( … )` substitution whose body starts at `start`.
fn substitution_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 1;
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        match (bytes[i], quote) {
            (b'\\', Some(b'"') | None) => i += 1,
            (b, Some(open)) if b == open => quote = None,
            (_, Some(_)) => {}
            (b @ (b'"' | b'\''), None) => quote = Some(b),
            (b'(', None) => depth += 1,
            (b')', None) => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn collect_command_words<'a>(
    command: &'a str,
    words: &mut Vec<&'a str>,
    depth: usize,
    bundled_only: bool,
) {
    let bytes = command.as_bytes();
    let mut parser = CommandParser::new(words, depth, bundled_only);
    let mut quote: Option<u8> = None;
    let mut token_start: Option<usize> = None;
    let mut i = 0;
    while i <= bytes.len() {
        let b = bytes.get(i).copied().unwrap_or(b'\n');
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' {
                i += 2;
                continue;
            }
            // `VERSION="$(bundle exec foo --version)"` runs foo.
            if q == b'"' && b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                if let Some(end) = substitution_end(bytes, i + 2) {
                    parser.nested(&command[i + 2..end], false);
                    i = end + 1;
                    continue;
                }
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'#' && token_start.is_none() {
            i += memchr::memchr(b'\n', &bytes[i..]).unwrap_or(bytes.len() - i);
            continue;
        }
        // `it\'s` doesn't open a quote.
        if b == b'\\' && i + 1 < bytes.len() && !bytes[i + 1].is_ascii_whitespace() {
            token_start.get_or_insert(i);
            i += 2;
            continue;
        }
        let is_separator = matches!(b, b';' | b'|' | b'&' | b'(' | b')' | b'`' | b'\n');
        if b.is_ascii_whitespace() || is_separator {
            if let Some(start) = token_start.take() {
                let token = command[start..i].trim_start_matches('@');
                let (token, quoted) = match token.as_bytes() {
                    [b'"', .., b'"'] | [b'\'', .., b'\''] => (&token[1..token.len() - 1], true),
                    _ => (token, false),
                };
                parser.consume(token, quoted);
            }
            if is_separator {
                parser.position = Position::Start;
            }
        } else {
            if b == b'"' || b == b'\'' {
                quote = Some(b);
            }
            token_start.get_or_insert(i);
        }
        i += 1;
    }
}

/// Curated executable → gem mapping used when the providing gem is not
/// installed locally (so its gemspec `executables` cannot be read). Every
/// declared candidate is credited.
static KNOWN_EXECUTABLES: &[(&str, &[&str])] = &[
    ("annotate", &["annotate"]),
    ("annotaterb", &["annotaterb"]),
    ("appsignal", &["appsignal"]),
    ("brakeman", &["brakeman"]),
    ("bundle", &["bundler"]),
    ("bundle-audit", &["bundler-audit"]),
    ("bundler-audit", &["bundler-audit"]),
    ("byebug", &["byebug"]),
    ("cap", &["capistrano"]),
    ("capify", &["capistrano"]),
    ("cucumber", &["cucumber"]),
    ("danger", &["danger"]),
    ("derailed", &["derailed_benchmarks"]),
    ("erb_lint", &["erb_lint"]),
    ("erblint", &["erb_lint"]),
    ("erd", &["rails-erd"]),
    ("fastlane", &["fastlane"]),
    ("grpc_tools_ruby_protoc", &["grpc-tools"]),
    ("foreman", &["foreman"]),
    ("good_job", &["good_job"]),
    ("guard", &["guard"]),
    ("haml-lint", &["haml_lint"]),
    ("htmlbeautifier", &["htmlbeautifier"]),
    ("htmlproofer", &["html-proofer"]),
    ("i18n-tasks", &["i18n-tasks"]),
    ("kamal", &["kamal"]),
    ("license_finder", &["license_finder"]),
    ("mailcatcher", &["mailcatcher"]),
    ("newrelic", &["newrelic_rpm"]),
    ("overcommit", &["overcommit"]),
    ("parallel_cucumber", &["parallel_tests"]),
    ("parallel_rspec", &["parallel_tests"]),
    ("parallel_test", &["parallel_tests"]),
    ("pod", &["cocoapods"]),
    ("pry", &["pry"]),
    ("puma", &["puma"]),
    ("pumactl", &["puma"]),
    ("rackup", &["rackup", "rack"]),
    ("rails", &["railties", "rails"]),
    ("rake", &["rake"]),
    ("rdbg", &["debug"]),
    ("rdoc", &["rdoc"]),
    ("reek", &["reek"]),
    ("ri", &["rdoc"]),
    ("rspec", &["rspec-core", "rspec", "rspec-rails"]),
    ("rubocop", &["rubocop"]),
    ("rubycritic", &["rubycritic"]),
    ("rufo", &["rufo"]),
    ("scss-lint", &["scss_lint"]),
    ("shoryuken", &["shoryuken"]),
    ("sidekiq", &["sidekiq"]),
    ("sidekiqmon", &["sidekiq"]),
    ("skylight", &["skylight"]),
    ("slim-lint", &["slim_lint"]),
    ("solargraph", &["solargraph"]),
    ("spring", &["spring"]),
    ("srb", &["sorbet"]),
    ("srb-rbi", &["sorbet"]),
    ("standardrb", &["standard"]),
    ("steep", &["steep"]),
    ("stree", &["syntax_tree"]),
    ("tailwindcss", &["tailwindcss-ruby", "tailwindcss-rails"]),
    ("tapioca", &["tapioca"]),
    ("thrust", &["thruster"]),
    ("unicorn", &["unicorn"]),
    ("unicorn_rails", &["unicorn"]),
    ("vite", &["vite_ruby"]),
    ("whenever", &["whenever"]),
    ("wheneverize", &["whenever"]),
    ("yard", &["yard"]),
    ("yardoc", &["yard"]),
    ("yri", &["yard"]),
];

fn normalize_name(name: &str) -> String {
    name.to_ascii_lowercase().replace('-', "_")
}

/// Resolves a command word to the declared gem(s) that provide it.
struct CommandResolver<'a> {
    gem_names: HashSet<&'a str>,
    normalized: HashMap<String, &'a str>,
    exe_to_gem: HashMap<String, String>,
}

impl<'a> CommandResolver<'a> {
    fn new(gem_names: &'a [String], exe_to_gem: HashMap<String, String>) -> Self {
        CommandResolver {
            gem_names: gem_names.iter().map(String::as_str).collect(),
            normalized: gem_names
                .iter()
                .map(|name| (normalize_name(name), name.as_str()))
                .collect(),
            exe_to_gem,
        }
    }

    fn resolve(&self, command: &str, out: &mut Vec<String>) {
        if self.gem_names.contains(command) {
            out.push(command.to_string());
        }
        if let Some(gem) = self.exe_to_gem.get(command) {
            out.push(gem.clone());
        }
        if let Some((_, gems)) = KNOWN_EXECUTABLES.iter().find(|(exe, _)| *exe == command) {
            out.extend(
                gems.iter()
                    .filter(|gem| self.gem_names.contains(**gem))
                    .map(|gem| gem.to_string()),
            );
        }
        if let Some(gem) = self.normalized.get(&normalize_name(command)) {
            out.push(gem.to_string());
        }
    }
}

/// What a script contributes before gem names are known.
#[derive(Debug, Default)]
pub(crate) struct ScriptFacts {
    /// Unique words in command position.
    pub commands: Vec<String>,
    /// Formatter classes named on a command line (`--format RspecJunitFormatter`).
    pub constants: Vec<String>,
    /// `--require` options in `.rspec` files.
    pub requires: Vec<String>,
}

pub(crate) fn script_facts(kind: ScriptKind, rel_path: &str, content: &[u8]) -> ScriptFacts {
    use ScriptKind::*;
    // Only words in command position count: arguments such as
    // `apt-get install -y git curl` must not credit `git`/`curl` gems.
    let mut words = CommandWords::default();
    let mut facts = ScriptFacts::default();
    let stripped = strip_comment_lines(content);
    let source = String::from_utf8_lossy(&stripped);
    match kind {
        Shell => words.shell(&source),
        Make => words.shell_with(&source, |line| line.strip_prefix('\t').map(recipe_command)),
        Just => words.shell_with(&source, |line| {
            line.starts_with([' ', '\t']).then(|| recipe_command(line))
        }),
        Ruby => words.ruby(&source),
        Jenkins => words.jenkins(&source),
        Procfile => {
            for (_, command) in source.lines().filter_map(|line| line.split_once(':')) {
                words.line(command);
            }
        }
        Docker => words.docker(&source),
        // YAML and TOML decide for themselves what a comment is.
        Yaml | Compose => words.yaml(content, kind == Compose),
        Mise => mise_commands(rel_path, content)
            .iter()
            .for_each(|command| words.shell(command)),
        RspecOptions => rspec_options(&source, &mut facts),
        Sniff => {}
    }
    facts.constants.extend(formatter_constants(&source));
    facts.commands = words.0.into_iter().collect();
    facts
}

/// A Make or Just recipe line without its `@` (quiet), `-` (ignore errors) and
/// `+` (always run) markers.
fn recipe_command(line: &str) -> &str {
    line.trim_start_matches([' ', '\t', '@', '-', '+'])
}

fn rspec_options(source: &str, facts: &mut ScriptFacts) {
    let mut tokens = source.split_whitespace();
    while let Some(token) = tokens.next() {
        match token {
            "-f" => facts
                .constants
                .extend(tokens.next().and_then(constant_name)),
            "-r" | "--require" => facts.requires.extend(tokens.next().map(str::to_owned)),
            _ => {}
        }
    }
}

fn formatter_constants(source: &str) -> Vec<String> {
    source
        .match_indices("--format")
        .filter_map(|(at, flag)| {
            let value = source[at + flag.len()..].strip_prefix([' ', '='])?;
            constant_name(value.trim_start_matches([' ', '"', '\'']))
        })
        .collect()
}

/// The leading `Foo::Bar` of `value`; built-in formatters are lowercase.
fn constant_name(value: &str) -> Option<String> {
    let end = value
        .bytes()
        .position(|b| !(is_ident_byte(b) || b == b':'))
        .unwrap_or(value.len());
    let name = value[..end].trim_end_matches(':');
    name.starts_with(|c: char| c.is_ascii_uppercase())
        .then(|| name.to_owned())
}

pub fn scan_scripts_for_gem_usage(
    _dir: &Path,
    gem_names: &[String],
    gem_index: &HashMap<String, std::path::PathBuf>,
    script_files: &[(String, Vec<u8>)],
) -> HashMap<String, HashSet<String>> {
    let commands: Vec<_> = script_files
        .par_iter()
        .filter_map(|(path, bytes)| {
            let name = path.rsplit('/').next().unwrap_or(path);
            let kind = match script_kind(path, name)? {
                ScriptKind::Sniff => sniff_kind(name, bytes)?,
                kind => kind,
            };
            Some((path.clone(), script_facts(kind, path, bytes).commands))
        })
        .collect();
    resolve_commands(gem_names, gem_index, &commands)
}

pub fn resolve_commands(
    gem_names: &[String],
    gem_index: &HashMap<String, std::path::PathBuf>,
    commands: &[(String, Vec<String>)],
) -> HashMap<String, HashSet<String>> {
    let mut gem_refs: HashMap<String, HashSet<String>> = HashMap::new();
    if commands.is_empty() {
        return gem_refs;
    }
    let resolver = CommandResolver::new(gem_names, build_exe_to_gem_map(gem_names, gem_index));
    let mut gems = Vec::new();
    for (file, words) in commands {
        for word in words {
            resolver.resolve(word, &mut gems);
        }
        for gem_name in gems.drain(..) {
            gem_refs.entry(gem_name).or_default().insert(file.clone());
        }
    }

    gem_refs
}

/// Build a mapping from executable names to gem names by reading gemspec executables.
fn build_exe_to_gem_map(
    gem_names: &[String],
    gem_index: &HashMap<String, std::path::PathBuf>,
) -> HashMap<String, String> {
    static EXE_RE: once_cell::sync::Lazy<Regex> =
        once_cell::sync::Lazy::new(|| Regex::new(r#"executables\s*=\s*\[([^\]]*)\]"#).unwrap());
    static EXE_SINGLE_RE: once_cell::sync::Lazy<Regex> = once_cell::sync::Lazy::new(|| {
        Regex::new(r#"executables\s*(?:<<|=)\s*['"]([^'"]+)['"]"#).unwrap()
    });
    static QUOTED_RE: once_cell::sync::Lazy<Regex> =
        once_cell::sync::Lazy::new(|| Regex::new(r#"['"]([^'"]+)['"]"#).unwrap());

    // Collect gem names that have a gem_index entry, then read in parallel
    let gems_with_dirs: Vec<(&str, &std::path::PathBuf)> = gem_names
        .iter()
        .filter_map(|n| gem_index.get(n).map(|d| (n.as_str(), d)))
        .collect();

    let entries: Vec<(String, String)> = gems_with_dirs
        .par_iter()
        .flat_map(|(gem_name, gem_dir)| {
            let mut exes = Vec::new();
            let mut spec_paths = Vec::new();
            if let Ok(rd) = std::fs::read_dir(gem_dir) {
                spec_paths.extend(rd.flatten().map(|entry| entry.path()).filter(|path| {
                    path.extension().and_then(|ext| ext.to_str()) == Some("gemspec")
                }));
            }
            if gem_dir
                .parent()
                .and_then(|path| path.file_name())
                .is_some_and(|name| name == "gems")
            {
                if let (Some(root), Some(installed_name)) = (
                    gem_dir.parent().and_then(|path| path.parent()),
                    gem_dir.file_name(),
                ) {
                    let installed_spec = root
                        .join("specifications")
                        .join(format!("{}.gemspec", installed_name.to_string_lossy()));
                    if installed_spec.is_file() {
                        spec_paths.push(installed_spec);
                    }
                }
            }
            for spec_path in spec_paths {
                if let Ok(content) = std::fs::read_to_string(&spec_path) {
                    if let Some(cap) = EXE_RE.captures(&content) {
                        for exe_cap in QUOTED_RE.captures_iter(&cap[1]) {
                            let exe = exe_cap[1].trim();
                            if !exe.is_empty() && exe != *gem_name {
                                exes.push((exe.to_string(), gem_name.to_string()));
                            }
                        }
                    }
                    if let Some(cap) = EXE_SINGLE_RE.captures(&content) {
                        let exe = cap[1].trim();
                        if !exe.is_empty() && exe != *gem_name {
                            exes.push((exe.to_string(), gem_name.to_string()));
                        }
                    }
                }
            }
            exes
        })
        .collect();

    entries.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_position_for_bundle_and_binstubs() {
        let gems = ["rails", "ruby-lsp", "rubocop", "rake", "rspec"];
        let results = scan(&[("Makefile", "test:\n\tbundle\texec\trubocop\n\tbundle   exec   rspec\n\tbin/rails && ./bin/rake\n\tbundle exec ruby-lsp\n")], &gems);
        assert_eq!(results.len(), gems.len());
        assert!(scan(&[("lint.sh", "echo bin/rake\nbundle install rspec\nbundleexec rails\nbundle execute ruby-lsp\nbundle exec \nbin/\n")], &gems).is_empty());
        assert!(scan(
            &[(
                ".github/workflows/ci.yml",
                "name: Run bundle exec rspec\nsteps:\n  - run: echo 'bin/rake'\n"
            )],
            &gems
        )
        .is_empty());
    }

    /// Each case is (file, content, gems that must be credited); `redis` and
    /// `puma` are always declared and appear only as prose, data or arguments.
    fn assert_credited(cases: &[(&str, &str, &[&str])]) {
        for (file, content, expected) in cases {
            let mut gems = vec!["redis", "puma"];
            gems.extend(*expected);
            let results = scan(&[(file, content)], &gems);
            let mut credited: Vec<&str> = results.keys().map(String::as_str).collect();
            credited.sort();
            let mut expected = expected.to_vec();
            expected.sort();
            assert_eq!(credited, expected, "{file}: {content}");
        }
    }

    #[test]
    fn bundle_exec_counts_behind_wrappers() {
        assert_credited(&[
            (
                "Makefile",
                "lint:\n\tdocker compose run --rm web bundle exec rubocop redis\n\t-timeout 60 bundle exec rspec\n\t@-sudo -u deploy bundle exec brakeman\n",
                &["rubocop", "rspec", "brakeman"],
            ),
            (
                "bin/ci",
                "ssh host \"cd app && bundle exec rake db:migrate\"\ndocker exec app bash -eo pipefail -c 'rspec'\nV=\"$(bundle exec rubocop -V)\"\n",
                &["rake", "rspec", "rubocop"],
            ),
            (
                "bin/prose",
                "echo bundle exec puma\nlog \"Run bundle exec puma, or redis\"\ngit add bundle redis\necho it\\'s bin/puma\n",
                &[],
            ),
        ]);
    }

    #[test]
    fn yaml_command_keys_at_any_depth() {
        assert_credited(&[
            (
                ".circleci/config.yml",
                "jobs:\n  lint:\n    steps:\n      - run:\n          name: Run bundle exec puma\n          command: bundle exec rubocop\n",
                &["rubocop"],
            ),
            (
                ".gitlab-ci.yml",
                "lint:\n  before_script:\n  - rubocop\n  after_script: [brakeman, 'echo puma']\n  tags: [redis]\n",
                &["rubocop", "brakeman"],
            ),
            ("azure-pipelines.yml", "steps:\n- bash: rspec\n", &["rspec"]),
            (".travis.yml", "script: bundle exec rspec\n", &["rspec"]),
            (
                "lefthook.yml",
                "pre-commit:\n  commands:\n    puma:\n      run: bundle exec rubocop {staged_files}\n",
                &["rubocop"],
            ),
            (
                "Taskfile.yml",
                "tasks:\n  lint:\n    cmds:\n      - task: puma\n      - cmd: rubocop\n",
                &["rubocop"],
            ),
            // One argument vector in Compose, one command per item elsewhere.
            (
                "compose.override.yaml",
                "services:\n  w:\n    command: [bundle, exec, 'sidekiq', puma]\n",
                &["sidekiq"],
            ),
            (
                ".buildkite/pipeline.yml",
                "steps:\n  - command:\n      - rubocop\n      - rspec\n",
                &["rubocop", "rspec"],
            ),
        ]);
    }

    #[test]
    fn invalid_yaml_is_read_line_by_line() {
        // Repeated merge keys are accepted by GitLab but not by serde_yaml.
        assert_credited(&[(
            ".gitlab-ci.yml",
            "lint:\n  <<: *a\n  <<: *b\n  script:\n    - bundle exec rubocop\n  run:\n    name: Run bundle exec puma\n    command: |\n      rspec\n    note: bundle exec puma\n",
            &["rubocop", "rspec"],
        )]);
    }

    #[test]
    fn dockerfile_flags_case_and_heredocs() {
        assert_credited(&[
            (
                "Dockerfile",
                "from ruby\nrun --mount=type=cache,target=/x bundle exec bootsnap precompile\nONBUILD RUN rake assets:precompile\ncmd [\"sidekiq\"]\n",
                &["bootsnap", "rake", "sidekiq"],
            ),
            (
                "Dockerfile",
                "RUN <<EOF\nset -e\nrake db:setup\nEOF\nCOPY <<-CONF /etc/x\nRUN puma\nCONF\nRUN cat <<'A' > /b\nredis\nA\nRUN rspec\n",
                &["rake", "rspec"],
            ),
        ]);
    }

    #[test]
    fn continued_arguments_and_heredoc_data_are_not_commands() {
        assert_credited(&[
            (
                "bin/setup",
                "sudo apt-get install -y \\\n  redis \\\n  puma\ncat <<EOF > note\nredis is required\nEOF\nbash <<-'EOF'\n\trspec\n\tEOF\nrake setup\n",
                &["rspec", "rake"],
            ),
            (
                ".github/workflows/ci.yml",
                "steps:\n  - run: |\n      brew install \\\n        redis \\\n        puma\n      rubocop\n",
                &["rubocop"],
            ),
        ]);
    }

    #[test]
    fn ruby_and_groovy_shell_outs() {
        assert_credited(&[
            (
                "Rakefile",
                "sh 'bundle', 'exec', 'rubocop'\nsystem! \"rspec --profile\"\nsh <<~CMD\n  brakeman -q\nCMD\nOpen3.capture2e(env, \"bundle\", \"exec\", \"rake\")\ncmd = %w[bundle exec yard]\n",
                &["rubocop", "rspec", "brakeman", "rake", "yard"],
            ),
            (
                "Rakefile",
                "desc 'Run bundle exec puma'\ntask(:x) { puts 'redis', 'puma' }\n",
                &[],
            ),
            (
                "Jenkinsfile",
                "echo 'puma'\nsh \"\"\"\n  bundle exec rubocop\n\"\"\"\nsh(returnStatus: true, script: 'rspec')\n",
                &["rubocop", "rspec"],
            ),
        ]);
    }

    #[test]
    fn only_shell_and_ruby_scripts_are_read_for_commands() {
        assert_credited(&[
            (
                "script/import.rb",
                "redis = 5\npuma = redis\nsystem 'rake x'\n",
                &["rake"],
            ),
            ("scripts/tool.py", "redis = connect()\n", &[]),
            (
                "script/tool",
                "#!/usr/bin/env -S node --no-warnings\nredis\n",
                &[],
            ),
            ("script/README.md", "puma must be restarted\n", &[]),
            ("script/seed.sql", "redis\n", &[]),
            ("bin/tool", "puma\n\0\n", &[]),
            ("bin/ci", "#!/bin/bash -e\nrspec\n", &["rspec"]),
            (
                "script/deploy.production",
                "#!/bin/sh\nrake deploy\n",
                &["rake"],
            ),
        ]);
    }

    #[test]
    fn data_files_in_script_directories_are_not_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool");
        std::fs::write(&path, [b"\x7fELF\0".as_slice(), &[b'x'; 4096]].concat()).unwrap();
        let read = |name: &str| read_script(&path, ScriptKind::Sniff, name).unwrap();
        assert!(read("tool").is_none());

        std::fs::write(&path, format!("rake{}\n", " ".repeat(4096))).unwrap();
        assert!(read("dump.sql").is_none());
        let (kind, content) = read("tool").unwrap();
        assert_eq!((kind, content.len()), (ScriptKind::Shell, 4101));

        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_len(MAX_SCRIPT_BYTES + 1).unwrap();
        assert!(read("tool").is_none());
    }

    // ── is_script_file ──

    #[test]
    fn script_file_makefile() {
        assert!(is_script_file("Makefile", "Makefile"));
        assert!(is_script_file("GNUmakefile", "GNUmakefile"));
    }

    #[test]
    fn script_file_dockerfile() {
        assert!(is_script_file("Dockerfile", "Dockerfile"));
        assert!(is_script_file("Dockerfile.prod", "Dockerfile.prod"));
    }

    #[test]
    fn script_file_github_workflows() {
        assert!(is_script_file(".github/workflows/ci.yml", "ci.yml"));
        assert!(is_script_file(
            ".github/actions/deploy/action.yaml",
            "action.yaml"
        ));
    }

    #[test]
    fn script_file_script_dirs() {
        assert!(is_script_file("script/bootstrap", "bootstrap"));
        assert!(is_script_file("scripts/deploy.sh", "deploy.sh"));
        assert!(is_script_file("bin/setup", "setup"));
    }

    #[test]
    fn script_file_ci_configs() {
        assert!(is_script_file(".circleci/config.yml", "config.yml"));
        assert!(is_script_file(".gitlab-ci.yml", ".gitlab-ci.yml"));
    }

    #[test]
    fn script_file_rejects_ruby() {
        assert!(!is_script_file("app/models/user.rb", "user.rb"));
        assert!(!is_script_file("lib/foo.rb", "foo.rb"));
    }

    #[test]
    fn script_file_docker_compose() {
        assert!(is_script_file("docker-compose.yml", "docker-compose.yml"));
        assert!(is_script_file("docker-compose.yaml", "docker-compose.yaml"));
    }

    // ── strip_comment_lines ──

    #[test]
    fn strip_comments_removes_hash_lines() {
        let input = b"# This is a comment\nbundle exec rspec\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(!s.contains("This is a comment"));
        assert!(s.contains("bundle exec rspec"));
    }

    #[test]
    fn strip_comments_removes_indented_comments() {
        let input = b"  # indented comment\n  bundle exec rspec\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(!s.contains("indented comment"));
        assert!(s.contains("bundle exec rspec"));
    }

    #[test]
    fn strip_comments_preserves_non_comment_lines() {
        let input = b"steps:\n  - run: bundle exec rspec\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(s.contains("bundle exec rspec"));
    }

    #[test]
    fn strip_comments_yaml_ci_config() {
        // Gem name in comment should be stripped; gem in command should remain
        let input =
            b"# We removed rspec in favor of minitest\nsteps:\n  - run: bundle exec minitest\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(!s.contains("rspec"), "rspec in comment should be stripped");
        assert!(s.contains("minitest"), "minitest in command should remain");
    }

    // ── scan_scripts_for_gem_usage comment filtering ──

    #[test]
    fn script_scan_ignores_gem_in_comment() {
        let script_files = vec![(
            ".github/workflows/ci.yml".to_string(),
            b"# We removed rspec in favor of minitest\nsteps:\n  - run: bundle exec minitest\n"
                .to_vec(),
        )];
        let gem_names = vec!["rspec".to_string(), "minitest".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(
            !results.contains_key("rspec"),
            "rspec should not match from comment"
        );
        assert!(
            results.contains_key("minitest"),
            "minitest should match from command"
        );
    }

    #[test]
    fn script_scan_bundle_exec() {
        let script_files = vec![(
            "Makefile".to_string(),
            b"test:\n\tbundle exec rspec\n".to_vec(),
        )];
        let gem_names = vec!["rspec".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(results.contains_key("rspec"));
    }

    #[test]
    fn script_scan_bin_refs() {
        let script_files = vec![(
            "script/setup".to_string(),
            b"bin/rails db:migrate\n".to_vec(),
        )];
        let gem_names = vec!["rails".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(results.contains_key("rails"));
    }

    #[test]
    fn script_scan_regex_match() {
        // Installing a gem is an argument, not a use; running it is.
        let script_files = vec![(
            "Dockerfile".to_string(),
            b"RUN gem install puma foreman\nCMD puma -C config/puma.rb\n".to_vec(),
        )];
        let gem_names = vec!["puma".to_string(), "foreman".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(results.contains_key("puma"));
        assert!(!results.contains_key("foreman"));
    }

    #[test]
    fn script_scan_no_matches() {
        let script_files = vec![("Makefile".to_string(), b"all:\n\techo hello\n".to_vec())];
        let gem_names = vec!["rails".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(!results.contains_key("rails"));
    }

    #[test]
    fn script_scan_ignores_gem_name_in_yaml_prose() {
        let script_files = vec![(
            "docker-compose.yml".to_string(),
            b"services:\n  web:\n    labels:\n      description: puma migration notes\n    command: ruby app.rb\n"
                .to_vec(),
        )];
        let gem_names = vec!["puma".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(!results.contains_key("puma"));
    }

    #[test]
    fn script_scan_matches_bare_command_in_yaml_block() {
        let script_files = vec![(
            ".github/workflows/ci.yml".to_string(),
            b"steps:\n  - run: |\n      rubocop --parallel\n".to_vec(),
        )];
        let gem_names = vec!["rubocop".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(results.contains_key("rubocop"));
    }

    #[test]
    fn script_scan_matches_justfile_space_indented_recipe() {
        let script_files = vec![(
            "Justfile".to_string(),
            b"lint:\n  rubocop --parallel\n".to_vec(),
        )];
        let gem_names = vec!["rubocop".to_string()];
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &HashMap::new(), &script_files);
        assert!(results.contains_key("rubocop"));
    }

    #[test]
    fn script_scan_matches_taskfile_cmds_block() {
        let script_files = vec![(
            "Taskfile.yml".to_string(),
            b"tasks:\n  lint:\n    cmds:\n      - rubocop --parallel\n".to_vec(),
        )];
        let gem_names = vec!["rubocop".to_string()];
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &HashMap::new(), &script_files);
        assert!(results.contains_key("rubocop"));
    }

    #[test]
    fn script_scan_matches_yaml_block_chomping_indicator() {
        let script_files = vec![(
            ".github/workflows/ci.yml".to_string(),
            b"steps:\n  - run: |-\n      rubocop --parallel\n".to_vec(),
        )];
        let gem_names = vec!["rubocop".to_string()];
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &HashMap::new(), &script_files);
        assert!(results.contains_key("rubocop"));
    }

    #[test]
    fn build_exe_to_gem_map_basic() {
        let dir = tempfile::tempdir().unwrap();
        let gem_dir = dir.path().join("gems").join("rake-13.0.0");
        std::fs::create_dir_all(&gem_dir).unwrap();
        std::fs::write(
            gem_dir.join("rake.gemspec"),
            "Gem::Specification.new do |s|\n  s.executables = ['rake']\nend\n",
        )
        .unwrap();

        let mut gem_index = HashMap::new();
        gem_index.insert("rake".to_string(), gem_dir);

        let gem_names = vec!["rake".to_string()];
        let _map = build_exe_to_gem_map(&gem_names, &gem_index);
        // rake executable matches gem name, so it's excluded from the map
        // (exe != gem_name check in the code)
    }

    #[test]
    fn build_exe_to_gem_map_with_alias() {
        let dir = tempfile::tempdir().unwrap();
        let gem_dir = dir.path().join("gems").join("webpacker-5.0.0");
        std::fs::create_dir_all(&gem_dir).unwrap();
        std::fs::write(
            gem_dir.join("webpacker.gemspec"),
            "Gem::Specification.new do |s|\n  s.executables = ['webpack', 'webpacker']\nend\n",
        )
        .unwrap();

        let mut gem_index = HashMap::new();
        gem_index.insert("webpacker".to_string(), gem_dir);

        let gem_names = vec!["webpacker".to_string()];
        let map = build_exe_to_gem_map(&gem_names, &gem_index);
        assert_eq!(map.get("webpack"), Some(&"webpacker".to_string()));
    }

    #[test]
    fn build_exe_to_gem_map_reads_installed_specifications() {
        let dir = tempfile::tempdir().unwrap();
        let gem_dir = dir.path().join("gems").join("reviewtool-core-1.0.0");
        let specs_dir = dir.path().join("specifications");
        std::fs::create_dir_all(&gem_dir).unwrap();
        std::fs::create_dir_all(&specs_dir).unwrap();
        std::fs::write(
            specs_dir.join("reviewtool-core-1.0.0.gemspec"),
            "s.executables = [\"reviewtool\".freeze]\n",
        )
        .unwrap();

        let gem_index = HashMap::from([("reviewtool-core".to_string(), gem_dir)]);
        let map = build_exe_to_gem_map(&["reviewtool-core".to_string()], &gem_index);
        assert_eq!(map.get("reviewtool"), Some(&"reviewtool-core".to_string()));
    }

    #[test]
    fn executable_map_uses_locked_installed_version() {
        let dir = tempfile::tempdir().unwrap();
        let gems_dir = dir.path().join("gems");
        for (version, executable) in [("1.0.0", "locked-runner"), ("2.0.0", "wrong-runner")] {
            let gem_dir = gems_dir.join(format!("runner-{version}"));
            std::fs::create_dir_all(&gem_dir).unwrap();
            std::fs::write(
                gem_dir.join("runner.gemspec"),
                format!("s.executables = ['{executable}']\n"),
            )
            .unwrap();
        }
        std::fs::write(
            dir.path().join("Gemfile.lock"),
            "GEM\n  specs:\n    runner (1.0.0)\n\nPLATFORMS\n  ruby\n",
        )
        .unwrap();
        let lockfile = crate::lockfile::parse_gemfile_lock(dir.path());
        let gem_index = crate::introspect::build_gem_index_for_lock(
            &[dir.path().to_path_buf()],
            &lockfile,
            Some("ruby"),
        );

        let map = build_exe_to_gem_map(&["runner".to_string()], &gem_index);
        assert_eq!(map.get("locked-runner"), Some(&"runner".to_string()));
        assert!(!map.contains_key("wrong-runner"));
    }

    #[test]
    fn strip_comments_empty_input() {
        let stripped = strip_comment_lines(b"");
        assert!(stripped.is_empty());
    }

    #[test]
    fn strip_comments_all_comments() {
        let input = b"# comment 1\n# comment 2\n# comment 3\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(!s.contains("comment 1"));
        assert!(!s.contains("comment 2"));
    }

    #[test]
    fn strip_comments_no_trailing_newline() {
        let input = b"actual content";
        let stripped = strip_comment_lines(input);
        assert_eq!(String::from_utf8_lossy(&stripped), "actual content");
    }

    #[test]
    fn build_exe_to_gem_map_single_exe_syntax() {
        // Tests the s.executables << 'exe' or s.executables = 'exe' pattern
        let dir = tempfile::tempdir().unwrap();
        let gem_dir = dir.path().join("gems").join("thor-1.0.0");
        std::fs::create_dir_all(&gem_dir).unwrap();
        std::fs::write(
            gem_dir.join("thor.gemspec"),
            "Gem::Specification.new do |s|\n  s.executables = 'thor_runner'\nend\n",
        )
        .unwrap();

        let mut gem_index = HashMap::new();
        gem_index.insert("thor".to_string(), gem_dir);

        let gem_names = vec!["thor".to_string()];
        let map = build_exe_to_gem_map(&gem_names, &gem_index);
        assert_eq!(map.get("thor_runner"), Some(&"thor".to_string()));
    }

    #[test]
    fn build_exe_to_gem_map_no_gemspec() {
        let dir = tempfile::tempdir().unwrap();
        let gem_dir = dir.path().join("gems").join("mygem-1.0.0");
        std::fs::create_dir_all(&gem_dir).unwrap();
        // No gemspec file at all

        let mut gem_index = HashMap::new();
        gem_index.insert("mygem".to_string(), gem_dir);

        let gem_names = vec!["mygem".to_string()];
        let map = build_exe_to_gem_map(&gem_names, &gem_index);
        assert!(map.is_empty());
    }

    #[test]
    fn scan_scripts_exe_to_gem_mapping() {
        // Tests the path where a script references an exe that maps to a gem via exe_to_gem
        let dir = tempfile::tempdir().unwrap();
        let gem_dir = dir.path().join("gems").join("webpacker-5.0.0");
        std::fs::create_dir_all(&gem_dir).unwrap();
        std::fs::write(
            gem_dir.join("webpacker.gemspec"),
            "Gem::Specification.new do |s|\n  s.executables = ['webpack']\nend\n",
        )
        .unwrap();

        let mut gem_index = HashMap::new();
        gem_index.insert("webpacker".to_string(), gem_dir);

        let script_files = vec![(
            "Makefile".to_string(),
            b"all:\n\tbundle exec webpack\n".to_vec(),
        )];
        let gem_names = vec!["webpacker".to_string()];
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(
            results.contains_key("webpacker"),
            "should map webpack exe to webpacker gem"
        );
    }

    #[test]
    fn scan_scripts_bin_ref_with_exe_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let gem_dir = dir.path().join("gems").join("webpacker-5.0.0");
        std::fs::create_dir_all(&gem_dir).unwrap();
        std::fs::write(
            gem_dir.join("webpacker.gemspec"),
            "Gem::Specification.new do |s|\n  s.executables = ['webpack']\nend\n",
        )
        .unwrap();

        let mut gem_index = HashMap::new();
        gem_index.insert("webpacker".to_string(), gem_dir);

        let script_files = vec![("script/deploy".to_string(), b"bin/webpack\n".to_vec())];
        let gem_names = vec!["webpacker".to_string()];
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(results.contains_key("webpacker"));
    }

    // ── inline comment stripping (fix #1) ──

    #[test]
    fn strip_comments_inline_yaml() {
        // Inline `#` after whitespace should be stripped
        let input = b"  - run: bundle exec minitest  # rspec was removed\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(s.contains("minitest"), "minitest must remain");
        assert!(
            !s.contains("rspec"),
            "inline comment with rspec must be stripped"
        );
    }

    #[test]
    fn strip_comments_inline_preserves_hash_in_double_quotes() {
        // `#` inside a double-quoted string is NOT a comment
        let input = b"  url: \"https://example.com/#anchor\"\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(
            s.contains("#anchor"),
            "fragment inside quotes must be preserved"
        );
    }

    #[test]
    fn strip_comments_inline_preserves_hash_in_single_quotes() {
        let input = b"  - run: echo 'foo#bar' # trailing\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(s.contains("foo#bar"), "hash inside single quotes preserved");
        assert!(!s.contains("trailing"), "trailing comment stripped");
    }

    #[test]
    fn strip_comments_inline_no_strip_without_whitespace() {
        // `#` not preceded by whitespace shouldn't be treated as a comment
        // (e.g., "id=#123" or anchor-like tokens)
        let input = b"label=foo#bar\n";
        let stripped = strip_comment_lines(input);
        let s = String::from_utf8_lossy(&stripped);
        assert!(
            s.contains("foo#bar"),
            "hash without leading ws is preserved"
        );
    }

    #[test]
    fn strip_comments_returns_borrowed_when_no_hash() {
        let input = b"steps:\n  - run: bundle exec rspec\n";
        let stripped = strip_comment_lines(input);
        // No `#` anywhere → must be Borrowed (zero-copy fast path)
        assert!(matches!(stripped, Cow::Borrowed(_)));
    }

    #[test]
    fn strip_comments_returns_owned_when_hash_present() {
        let input = b"# comment\nbundle exec rspec\n";
        let stripped = strip_comment_lines(input);
        assert!(matches!(stripped, Cow::Owned(_)));
    }

    #[test]
    fn script_scan_ignores_inline_gem_comment() {
        // End-to-end: gem appearing only in an inline comment must not be marked used
        let script_files = vec![(
            ".github/workflows/ci.yml".to_string(),
            b"steps:\n  - run: bundle exec minitest  # rspec was removed\n".to_vec(),
        )];
        let gem_names = vec!["rspec".to_string(), "minitest".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(
            !results.contains_key("rspec"),
            "rspec in inline comment must not be matched"
        );
        assert!(
            results.contains_key("minitest"),
            "minitest in command should be matched"
        );
    }

    // ── is_script_file expanded coverage (fix #2) ──

    #[test]
    fn script_file_buildkite() {
        assert!(is_script_file(".buildkite/pipeline.yml", "pipeline.yml"));
        assert!(is_script_file(".buildkite/steps/test.yaml", "test.yaml"));
    }

    #[test]
    fn script_file_drone() {
        assert!(is_script_file(".drone.yml", ".drone.yml"));
        assert!(is_script_file(".drone.yaml", ".drone.yaml"));
    }

    #[test]
    fn script_file_jenkinsfile() {
        assert!(is_script_file("Jenkinsfile", "Jenkinsfile"));
        assert!(is_script_file("ci/Jenkinsfile", "Jenkinsfile"));
        assert!(is_script_file("Jenkinsfile.release", "Jenkinsfile.release"));
    }

    #[test]
    fn script_file_bitbucket() {
        assert!(is_script_file(
            "bitbucket-pipelines.yml",
            "bitbucket-pipelines.yml"
        ));
        assert!(is_script_file(
            "bitbucket-pipelines.yaml",
            "bitbucket-pipelines.yaml"
        ));
    }

    #[test]
    fn script_file_azure_pipelines() {
        assert!(is_script_file("azure-pipelines.yml", "azure-pipelines.yml"));
        assert!(is_script_file(
            "azure-pipelines.yaml",
            "azure-pipelines.yaml"
        ));
        assert!(is_script_file(".azure-pipelines/build.yml", "build.yml"));
    }

    #[test]
    fn script_file_earthfile() {
        assert!(is_script_file("Earthfile", "Earthfile"));
    }

    #[test]
    fn script_file_justfile() {
        assert!(is_script_file("Justfile", "Justfile"));
        assert!(is_script_file("justfile", "justfile"));
        assert!(is_script_file(".justfile", ".justfile"));
    }

    #[test]
    fn script_file_taskfile() {
        assert!(is_script_file("Taskfile.yml", "Taskfile.yml"));
        assert!(is_script_file("Taskfile.yaml", "Taskfile.yaml"));
    }

    #[test]
    fn script_file_top_level_shell() {
        assert!(is_script_file("setup.sh", "setup.sh"));
        assert!(is_script_file("run.bash", "run.bash"));
        assert!(is_script_file("test.bats", "test.bats"));
    }

    #[test]
    fn script_file_nested_shell_not_top_level() {
        // Outside script/ scripts/ bin/ a nested shell file should not match
        assert!(!is_script_file("vendor/setup.sh", "setup.sh"));
        // But under script/ it does (existing rule)
        assert!(is_script_file("script/setup.sh", "setup.sh"));
    }

    #[test]
    fn script_file_mise() {
        assert!(is_script_file("mise.toml", "mise.toml"));
        assert!(is_script_file(".mise.toml", ".mise.toml"));
    }

    // ── AhoCorasick word boundary: hyphen is part of the gem token (fix #3) ──

    #[test]
    fn script_scan_rack_mini_profiler_does_not_match_rack() {
        let script_files = vec![(
            "Makefile".to_string(),
            b"profile:\n\tbundle exec rack-mini-profiler\n".to_vec(),
        )];
        let gem_names = vec!["rack".to_string(), "rack-mini-profiler".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(
            results.contains_key("rack-mini-profiler"),
            "rack-mini-profiler must be matched"
        );
        assert!(
            !results.contains_key("rack"),
            "rack must NOT be matched as a substring of rack-mini-profiler"
        );
    }

    #[test]
    fn script_scan_rack_alone_still_matches() {
        let script_files = vec![("script/server".to_string(), b"rack\n".to_vec())];
        let gem_names = vec!["rack".to_string()];
        let gem_index = HashMap::new();
        let results =
            scan_scripts_for_gem_usage(Path::new("."), &gem_names, &gem_index, &script_files);
        assert!(
            results.contains_key("rack"),
            "standalone rack reference must still match"
        );
    }

    fn scan(files: &[(&str, &str)], gems: &[&str]) -> HashMap<String, HashSet<String>> {
        let script_files: Vec<(String, Vec<u8>)> = files
            .iter()
            .map(|(path, content)| (path.to_string(), content.as_bytes().to_vec()))
            .collect();
        let gem_names: Vec<String> = gems.iter().map(|g| g.to_string()).collect();
        scan_scripts_for_gem_usage(Path::new("."), &gem_names, &HashMap::new(), &script_files)
    }

    // ── C8: *.rake task files ──

    #[test]
    fn script_file_rake_tasks() {
        assert!(is_script_file("lib/tasks/lint.rake", "lint.rake"));
        assert!(is_script_file("engines/a/lib/tasks/x.rake", "x.rake"));
    }

    #[test]
    fn script_scan_rake_task_shell_outs() {
        let results = scan(
            &[(
                "lib/tasks/lint.rake",
                "task :lint do\n  sh \"bundle exec rubocop\"\n  sh \"bundle exec haml-lint app/views\"\n  system(\"standardrb --fix\")\n  `erblint --lint-all`\nend\n",
            )],
            &["rubocop", "haml_lint", "standard", "erb_lint", "rails"],
        );
        for gem in ["rubocop", "haml_lint", "standard", "erb_lint"] {
            assert!(results.contains_key(gem), "{gem} should be credited");
        }
        assert!(!results.contains_key("rails"));
    }

    #[test]
    fn script_scan_rake_ignores_keywords_inside_strings() {
        let results = scan(
            &[(
                "Rakefile",
                "desc \"Flush redis cache\"\ntask :flush do\n  puts 'run system redis'\nend\ntask :sh\n",
            )],
            &["redis", "cache"],
        );
        assert!(results.is_empty(), "got {results:?}");
    }

    // ── C21: only command words count ──

    #[test]
    fn script_scan_ignores_command_arguments() {
        let results = scan(
            &[(
                "Dockerfile",
                "FROM ruby:3.3\nRUN apt-get update && apt-get install -y git curl sqlite3\n",
            )],
            &["git", "curl", "sqlite3"],
        );
        assert!(results.is_empty(), "got {results:?}");
    }

    #[test]
    fn docker_continuations_preserve_command_position() {
        let results = scan(&[("Dockerfile", "RUN echo ready && \\\n    bundle exec rake assets:precompile\nRUN echo \\\r\n  bin/puma\nRUN bundle \\\n exec rubocop\n")], &["rake", "puma", "rubocop"]);
        assert!(results.contains_key("rake"));
        assert!(results.contains_key("rubocop"));
        assert!(!results.contains_key("puma"));
    }

    #[test]
    fn ruby_shebang_uses_shell_outs_not_ruby_prose() {
        for path in ["bin/setup", "script/install", "scripts/test.rb"] {
            let results = scan(&[(path, "#!/usr/bin/env ruby\nsystem(\"bundle exec rake db:migrate\")\nexec 'bin/rails test'\nputs 'system(\"bin/puma\")'\n# exec 'bin/rspec'\n")], &["rake", "railties", "puma", "rspec"]);
            assert!(results.contains_key("rake"), "{path}");
            assert!(results.contains_key("railties"), "{path}");
            assert_eq!(results.len(), 2, "{path}");
        }
    }

    #[test]
    fn yaml_quotes_belong_to_the_shell_inside_blocks() {
        let results = scan(&[(".github/workflows/ci.yml", "steps:\n  - run: |\n      \"bin/rake\" db:migrate\n      echo 'bin/puma'\n  - run: 'bundle exec rspec'\n")], &["rake", "puma", "rspec"]);
        assert!(results.contains_key("rake"));
        assert!(results.contains_key("rspec"));
        assert!(!results.contains_key("puma"));
    }

    #[test]
    fn interpreter_scans_only_the_script_argument() {
        let results = scan(&[("Dockerfile", "RUN bash -c 'bundle exec rake assets:precompile' bin/puma\nRUN /bin/sh -ec \"bin/rails test && rspec\"\nRUN echo bash -c 'bin/rubocop'\n")], &["rake", "railties", "rspec", "puma", "rubocop"]);
        for gem in ["rake", "railties", "rspec"] {
            assert!(results.contains_key(gem), "{gem}");
        }
        assert_eq!(results.len(), 3);
    }

    #[test]
    fn debugger_and_thrust_forward_only_the_target() {
        for (file, command, wrapper) in [
            (
                "test.sh",
                "bundle exec rdbg -c -- bin/rails test bin/puma",
                "debug",
            ),
            (
                "Dockerfile",
                "CMD [\"./bin/thrust\", \"./bin/rails\", \"server\", \"bin/puma\"]",
                "thruster",
            ),
            (
                "Dockerfile",
                "ENTRYPOINT [\"thrust\",\"bin/rails\",\"server\"]",
                "thruster",
            ),
        ] {
            let results = scan(&[(file, command)], &[wrapper, "railties", "puma"]);
            assert!(results.contains_key(wrapper), "{command}");
            assert!(results.contains_key("railties"), "{command}");
            assert!(!results.contains_key("puma"), "{command}");
        }
    }

    #[test]
    fn forwarding_stops_at_arguments_and_command_boundaries() {
        assert_eq!(
            command_words(b"echo thrust bin/puma && bundle exec rdbg -c -- bin/rails test bin/rake; echo -- bin/rspec"),
            ["echo", "bundle", "rdbg", "rails", "echo"]
        );
        let results = scan(
            &[(
                "docker-compose.yml",
                "command: [\"sh\", \"-c\", \"bundle exec rake && echo bin/rails\"]\n",
            )],
            &["rake", "railties"],
        );
        assert!(results.contains_key("rake"));
        assert!(!results.contains_key("railties"));
    }

    #[test]
    fn command_words_skip_prefixes_and_assignments() {
        assert_eq!(
            command_words(b"RAILS_ENV=test bundle exec rake db:setup && sudo -E foreman start"),
            vec!["bundle", "rake", "foreman"]
        );
        assert_eq!(
            command_words(b"time nohup ./bin/sidekiq -q default | tee log; exec puma"),
            vec!["sidekiq", "tee", "puma"]
        );
        assert_eq!(
            command_words(b"echo \"a; rubocop\" || env FOO=1 brakeman -q"),
            vec!["echo", "brakeman"]
        );
        assert_eq!(
            command_words(b"./bin/thrust ./bin/rails server"),
            vec!["thrust", "rails"]
        );
    }

    // ── C22: curated executable fallback ──

    #[test]
    fn script_scan_known_executable_fallback() {
        let results = scan(
            &[
                (
                    ".github/workflows/ci.yml",
                    "jobs:\n  t:\n    steps:\n      - run: bundle exec cap production deploy\n      - run: rdbg -c -- bin/rails test\n",
                ),
                ("Dockerfile", "CMD [\"./bin/thrust\", \"./bin/rails\", \"server\"]\n"),
                ("Procfile", "web: bundle exec pumactl start\nlint: haml-lint\n"),
            ],
            &["capistrano", "debug", "thruster", "railties", "puma", "haml_lint"],
        );
        for gem in [
            "capistrano",
            "debug",
            "thruster",
            "railties",
            "puma",
            "haml_lint",
        ] {
            assert!(results.contains_key(gem), "{gem} should be credited");
        }
    }

    #[test]
    fn normalizes_hyphen_and_underscore() {
        let results = scan(&[("bin/lint", "i18n_tasks health\n")], &["i18n-tasks"]);
        assert!(results.contains_key("i18n-tasks"));
    }

    // ── C11: GitLab compact YAML lists ──

    #[test]
    fn script_scan_gitlab_compact_list() {
        let results = scan(
            &[(
                ".gitlab-ci.yml",
                "lint:\n  script:\n  - rubocop\n  - brakeman -q\n  tags:\n  - puma\n",
            )],
            &["rubocop", "brakeman", "puma"],
        );
        assert!(results.contains_key("rubocop"));
        assert!(results.contains_key("brakeman"));
        assert!(!results.contains_key("puma"), "tags list is not a script");
    }

    #[test]
    fn script_scan_block_scalar_does_not_capture_sibling_steps() {
        let results = scan(
            &[(
                ".github/workflows/ci.yml",
                "steps:\n  - run: |\n      echo hi\n  - name: puma\n",
            )],
            &["puma"],
        );
        assert!(!results.contains_key("puma"));
    }
}
