//! Behavior of the command line itself, independent of how evidence is found.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

fn unused_gems(project: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_unused-gems"));
    command.args(["--quiet", "--no-cache"]).arg(project);
    command
}

fn write_files(project: &Path, files: &[(&str, &str)]) {
    for (path, content) in files {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}

fn statuses(command: &mut Command) -> BTreeMap<String, String> {
    let output = command.args(["--output", "json"]).output().unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let results = report["results"].as_array().unwrap().iter();
    results
        .map(|gem| {
            let field = |name: &str| gem[name].as_str().unwrap().to_string();
            (field("name"), field("status"))
        })
        .collect()
}

#[test]
fn nested_gemfile_brings_its_own_scripts_config_and_bundle() {
    let repo = tempfile::tempdir().unwrap();
    write_files(
        repo.path(),
        &[
            (
                "apps/shop/Gemfile",
                "gem 'rubocop'\ngem 'mysql2'\ngem 'oddly-named'\ngem 'stale'\ngem 'cached'\n",
            ),
            ("apps/shop/bin/ci", "#!/bin/sh\nbundle exec rubocop\n"),
            (
                "apps/shop/config/database.yml",
                "production:\n  adapter: mysql2\n",
            ),
            (
                "apps/shop/.bundle/config",
                "---\nBUNDLE_PATH: \"gems-dir\"\n",
            ),
            (
                "apps/shop/gems-dir/ruby/3.4.0/gems/oddly-named-1.0.0/lib/surprise.rb",
                "require 'stale'\nmodule Surprise; end\n",
            ),
            ("apps/shop/tmp/cache/generated.rb", "require 'cached'\n"),
            ("apps/shop/app.rb", "require 'surprise'\n"),
            // Another app's scripts say nothing about this Gemfile.
            ("apps/blog/bin/ci", "#!/bin/sh\nbundle exec stale\n"),
        ],
    );
    let expected = [
        ("cached", "unused"),
        ("mysql2", "used"),
        ("oddly-named", "used"),
        ("rubocop", "used"),
        ("stale", "unused"),
    ];
    for gemfile in ["apps/shop/Gemfile", "apps/blog/../shop/Gemfile"] {
        let found = statuses(unused_gems(repo.path()).args(["--gemfile", gemfile]));
        let expected = expected.map(|(name, status)| (name.to_string(), status.to_string()));
        assert_eq!(found, BTreeMap::from(expected), "{gemfile}");
    }
}

#[test]
fn locked_platform_and_default_gems_are_found() {
    let project = tempfile::tempdir().unwrap();
    let gem_home = tempfile::tempdir().unwrap();
    write_files(
        project.path(),
        &[
            ("Gemfile", "gem 'odd-db'\ngem 'json'\n"),
            (
                "Gemfile.lock",
                "GEM\n  specs:\n    json (2.9.1)\n    odd-db (1.0.0-java)\n",
            ),
            ("app.rb", "JSON.parse('1')\nDatabaseThing.connect\n"),
        ],
    );
    write_files(
        gem_home.path(),
        &[
            (
                "gems/odd-db-1.0.0-java/lib/odd-db.rb",
                "module DatabaseThing; end\n",
            ),
            ("specifications/odd-db-1.0.0-java.gemspec", ""),
            ("specifications/default/json-2.9.1.gemspec", ""),
        ],
    );
    let output = unused_gems(project.path())
        .args(["--output", "json"])
        .env("GEM_HOME", gem_home.path())
        .env("GEM_PATH", gem_home.path())
        .env(
            "UNUSED_GEMS_RUBY_RUNTIME",
            "jruby|java|3.4.2|universal-java-21",
        )
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(unix)]
#[test]
fn platform_of_an_installed_ruby_is_known_without_starting_it() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    // Neither `ruby` can run, so any answer comes from the install itself.
    write_files(
        home.path(),
        &[
            (".rbenv/shims/ruby", ""),
            (".rbenv/version", "3.4.1\n"),
            (".rbenv/versions/3.3.4/bin/ruby", ""),
            (
                ".rbenv/versions/3.3.4/lib/ruby/3.3.0/x86_64-linux/rbconfig.rb",
                "",
            ),
        ],
    );
    write_files(
        project.path(),
        &[
            (".ruby-version", "3.3.4\n"),
            (
                "Gemfile",
                "gem 'current', platforms: :ruby_33\ngem 'other', platforms: :ruby_34\n",
            ),
        ],
    );
    for bin in [".rbenv/shims", ".rbenv/versions/3.3.4/bin"] {
        let mut command = unused_gems(project.path());
        command.env_clear().env("HOME", home.path());
        command.env("PATH", home.path().join(bin));
        let expected = [("current", "unused"), ("other", "platform_excluded")];
        let expected = expected.map(|(name, status)| (name.to_string(), status.to_string()));
        assert_eq!(statuses(&mut command), BTreeMap::from(expected), "{bin}");
    }
}

#[test]
fn extremely_nested_code_does_not_overflow_the_stack() {
    let nested = |open: &str, close: &str| {
        let depth = 2_500;
        format!("{}1{}\n", open.repeat(depth), close.repeat(depth))
    };
    let setting = format!("config.cache_store = {}", nested("[", "]"));
    let heredoc_candidate = format!("list <<Item\nItem\nx = {}", nested("(", ")"));
    let project = tempfile::tempdir().unwrap();
    write_files(
        project.path(),
        &[
            ("Gemfile", "gem 'widget'\n"),
            ("config/application.rb", &setting),
            ("app.rb", &heredoc_candidate),
        ],
    );
    let output = unused_gems(project.path()).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
}

#[test]
fn closed_pipe_ends_the_report_quietly() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("Gemfile"), "gem 'widget'\n").unwrap();
    // More evidence than fits in a pipe, so the writer notices the closed end.
    let references: String = (0..5000)
        .map(|i| format!("Widget::Service{i}.call\n"))
        .collect();
    std::fs::write(project.path().join("app.rb"), references).unwrap();

    for format in ["text", "json"] {
        let mut child = unused_gems(project.path())
            .args(["--verbose", "--output", format])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut first_line = String::new();
        BufReader::with_capacity(64, child.stdout.take().unwrap())
            .read_line(&mut first_line)
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(!first_line.is_empty());
        assert_eq!(output.status.code(), Some(0), "{format}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "", "{format}");
    }
}
