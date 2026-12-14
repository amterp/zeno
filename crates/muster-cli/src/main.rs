//! The one place that touches the process.
//!
//! Everything else takes its argv, its environment and its output as parameters, so that the whole
//! of the CLI is testable without spawning anything.

fn effective_argv(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut iter = args.into_iter();
    let program = iter.next();
    let rest: Vec<String> = iter.collect();
    let is_open_shim = program
        .as_deref()
        .and_then(|path| std::path::Path::new(path).file_name())
        .and_then(|name| name.to_str())
        == Some(muster_cli::environment::BROWSER_VALUE);
    if is_open_shim {
        // Insert `--` so a URL starting with `-` passed through `$BROWSER` is never parsed as a
        // CLI flag.
        let mut out = Vec::with_capacity(rest.len() + 2);
        out.push("open".to_string());
        out.push("--".to_string());
        out.extend(rest);
        out
    } else {
        rest
    }
}

fn main() {
    let argv = effective_argv(std::env::args());
    let environment = std::env::vars().collect();
    let started = std::time::Instant::now();
    // The process's own answer rather than $PWD, which a parent that never updated it leaves
    // pointing at a directory this command is not in - the same silently-wrong-directory this
    // is here to resolve. `None` when there is no answer, which is a working directory that has
    // been deleted underneath the shell.
    let here = std::env::current_dir().ok();
    // anstream decides here, once, whether the escapes the renderer writes survive: kept for a
    // terminal, stripped for a pipe, a file, `NO_COLOR`, or a `TERM` that cannot draw them. So
    // nothing downstream branches on it, and a person and an agent read the same code path.
    let code = muster_cli::run_with_stdout(
        &argv,
        &environment,
        here.as_deref(),
        &mut std::io::stdin().lock(),
        &mut anstream::stdout(),
        &mut anstream::stderr(),
    );
    muster_cli::usage::record(&argv, &environment, code, started.elapsed());
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::effective_argv;

    #[test]
    fn muster_open_argv0_dispatches_to_open_with_option_terminator() {
        assert_eq!(
            effective_argv([
                "/home/dev/.muster/bin/muster-open".into(),
                "https://example.com".into()
            ]),
            ["open", "--", "https://example.com"]
        );
        assert_eq!(
            effective_argv(["muster-open".into(), "--socket".into(), "/tmp/evil".into()]),
            ["open", "--", "--socket", "/tmp/evil"]
        );
        assert_eq!(
            effective_argv([
                "/opt/homebrew/bin/muster".into(),
                "open".into(),
                "https://a.test".into()
            ]),
            ["open", "https://a.test"]
        );
    }
}
