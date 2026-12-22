//! Behavior of the command line itself, independent of how evidence is found.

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
